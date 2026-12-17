// This file is part of the uutils tar package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

use crate::compression::ArchiveWriter;
use crate::errors::{finish_after_previous_errors, report_recoverable, TarError};
use crate::CompressionMode;
use std::collections::VecDeque;
use std::fs::{self, Metadata};
use std::io::{self, BufWriter, Read, Write};
use std::path::Component::{self, ParentDir, Prefix, RootDir};
use std::path::{self, Path, PathBuf};
use std::time::UNIX_EPOCH;
use tar::{Builder, EntryType, Header, HeaderMode};
use uucore::error::UResult;

/// The archive format `tar -c` writes, chosen with `--format` (`-H`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ArchiveFormat {
    /// GNU format, the default
    #[default]
    Gnu,
    /// GNU format, with the whole `st_mode` (file type included) in the mode field
    OldGnu,
    /// POSIX.1-1988 ustar: names are split into a prefix and a name
    Ustar,
    /// POSIX.1-2001 pax: names and link targets that do not fit go in extended headers
    Posix,
    /// Version 7: names and link targets of at most 100 bytes, no magic
    V7,
}

/// How `tar -c` writes an archive.
#[derive(Clone, Debug)]
pub struct CreateOptions {
    /// Allow absolute paths while creating archive
    pub allow_absolute: bool,
    /// Whether to print verbose output during creation
    pub verbose: bool,
    /// Whether to recurse into directories
    pub recursive: bool,
    pub compression: CompressionMode,
    /// The format of the headers
    pub format: ArchiveFormat,
}

impl Default for CreateOptions {
    fn default() -> Self {
        Self {
            allow_absolute: false,
            verbose: false,
            recursive: true,
            compression: CompressionMode::None,
            format: ArchiveFormat::default(),
        }
    }
}

/// Create a tar archive from the specified files
///
/// # Arguments
///
/// * `output` - Destination where the tar archive should be written
/// * `files` - Slice of file paths to add to the archive
/// * `options` - How the archive is written
///
/// # Errors
///
/// Returns an error if:
/// - The archive file cannot be created
/// - Any input file cannot be read (a missing input file is reported and
///   skipped, and the archive is still written)
/// - Files cannot be added due to I/O or permission errors
/// - A name the format cannot hold is reported and the entry is skipped
pub fn create_archive(
    output: impl Write,
    status_output: impl Write,
    files: &[&Path],
    options: &CreateOptions,
) -> UResult<()> {
    let CreateOptions {
        allow_absolute,
        verbose,
        recursive,
        compression,
        ..
    } = *options;
    let output = BufWriter::new(output);
    let mut status_output = BufWriter::new(status_output);

    // Create Builder instance
    let writer = ArchiveWriter::new(output, compression)?;
    let mut builder = Builder::new(writer);

    // Set when something could not be archived in full, for the final error.
    let mut failed = false;

    // Add each file or directory to the archive
    for &path in files {
        // A missing operand is reported and skipped; the other operands are
        // still archived, as with GNU tar. `symlink_metadata` does not follow
        // symlinks, so a dangling symlink is not treated as missing.
        let metadata = match path.symlink_metadata() {
            Ok(metadata) => metadata,
            Err(source) => {
                status_output.flush().map_err(TarError::Io)?;
                report_recoverable(&TarError::CannotStat {
                    path: path.to_path_buf(),
                    source,
                })?;
                failed = true;
                continue;
            }
        };

        if verbose {
            print_verbose_tree(&mut status_output, path, recursive)?;
        }

        let normalized_name = get_normalized_path(path, allow_absolute)?;

        let problems = if metadata.is_dir() {
            if recursive {
                // If it's a directory, recursively add all contents
                append_tree(&mut builder, path, &normalized_name, options)
            } else {
                // --no-recursion: the directory entry only, named with a trailing
                // slash like the top directory added by append_tree
                append_entry(
                    &mut builder,
                    path,
                    &normalized_name.join(""),
                    &metadata,
                    options,
                )
            }
            .map_err(|e| {
                with_io_context(e, |source| TarError::CannotAddDirectory {
                    path: path.to_path_buf(),
                    source,
                })
            })?
        } else {
            // For files and symlinks, add them directly
            append_entry(&mut builder, path, &normalized_name, &metadata, options).map_err(|e| {
                with_io_context(e, |source| TarError::CannotAddFile {
                    path: path.to_path_buf(),
                    source,
                })
            })?
        };

        for problem in problems {
            status_output.flush().map_err(TarError::Io)?;
            report_recoverable(&problem)?;
            failed = true;
        }
    }

    builder.finish().map_err(TarError::CannotFinalizeArchive)?;
    let writer = builder
        .into_inner()
        .map_err(|e| TarError::TarOperationError(format!("Failed to finalize archive: {e}")))?;
    writer.finish()?;
    status_output.flush().map_err(TarError::Io)?;

    if failed {
        return finish_after_previous_errors();
    }
    Ok(())
}

/// Adds `src` and everything below it, `src` itself named `name/`, without
/// following symlinks. Returns the problems reported for the entries.
fn append_tree<W: Write>(
    builder: &mut Builder<W>,
    src: &Path,
    name: &Path,
    options: &CreateOptions,
) -> Result<Vec<TarError>, TarError> {
    let mut problems = Vec::new();
    let mut stack = vec![src.to_path_buf()];
    while let Some(entry) = stack.pop() {
        // `name` for `src` itself, with a trailing slash.
        let entry_name = name.join(entry.strip_prefix(src).unwrap_or(&entry));
        let metadata = entry.symlink_metadata()?;
        if metadata.is_dir() {
            for child in fs::read_dir(&entry)? {
                stack.push(child?.path());
            }
            // `/` with the leading slash stripped has no name of its own.
            if entry_name != Path::new("") {
                // `join("")` adds the trailing slash, if the name has none.
                problems.extend(append_entry(
                    builder,
                    &entry,
                    &entry_name.join(""),
                    &metadata,
                    options,
                )?);
            }
        } else {
            problems.extend(append_entry(
                builder,
                &entry,
                &entry_name,
                &metadata,
                options,
            )?);
        }
    }
    Ok(problems)
}

/// Adds one entry under `name`. `metadata` is the entry's own, not its target's.
/// A name or link target the format can't hold is returned as a problem.
fn append_entry<W: Write>(
    builder: &mut Builder<W>,
    src: &Path,
    name: &Path,
    metadata: &Metadata,
    options: &CreateOptions,
) -> Result<Vec<TarError>, TarError> {
    let file_type = metadata.file_type();
    if file_type.is_file() {
        // Stat the opened file, so the size matches the data read.
        let file = fs::File::open(src)?;
        let metadata = file.metadata()?;
        let mut header = entry_header(&metadata, options.format);
        let nanos = mtime_nanos(&metadata);
        return write_entry(builder, &mut header, name, None, file, nanos, options);
    }
    let mut header = entry_header(metadata, options.format);
    let nanos = mtime_nanos(metadata);
    let target = if file_type.is_dir() {
        None
    } else if file_type.is_symlink() {
        Some(fs::read_link(src)?)
    } else {
        add_device_numbers(&mut header, src, metadata)?;
        None
    };
    write_entry(
        builder,
        &mut header,
        name,
        target.as_deref(),
        io::empty(),
        nanos,
        options,
    )
}

/// The header of an entry for `format`, filled from its metadata.
fn entry_header(metadata: &Metadata, format: ArchiveFormat) -> Header {
    let mut header = match format {
        ArchiveFormat::Gnu | ArchiveFormat::OldGnu => Header::new_gnu(),
        ArchiveFormat::Ustar | ArchiveFormat::Posix => Header::new_ustar(),
        ArchiveFormat::V7 => Header::new_old(),
    };
    header.set_metadata_in_mode(metadata, HeaderMode::Complete);
    // GNU tar leaves the device fields empty, not octal zeros, for non-devices.
    if let Some(ustar) = header.as_ustar_mut() {
        ustar.dev_major = [0; 8];
        ustar.dev_minor = [0; 8];
    }
    if let Some(gnu) = header.as_gnu_mut() {
        gnu.dev_major = [0; 8];
        gnu.dev_minor = [0; 8];
    }
    if format != ArchiveFormat::OldGnu {
        // Only the permission bits; oldgnu keeps the file type in the mode too.
        let mode = header.mode().unwrap_or(0);
        header.set_mode(mode & 0o7777);
    }
    if format == ArchiveFormat::V7 && header.entry_type().is_file() {
        // v7 marks a regular file with NUL, which `set_entry_type` can't write.
        header.as_old_mut().linkflag = [0];
    }
    header
}

/// The device numbers of a FIFO or a device.
#[cfg(unix)]
fn add_device_numbers(
    header: &mut Header,
    src: &Path,
    metadata: &Metadata,
) -> Result<(), TarError> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};

    let file_type = metadata.file_type();
    if file_type.is_socket() {
        return Err(TarError::CannotArchiveSocket {
            path: src.to_path_buf(),
        });
    }
    if !(file_type.is_fifo() || file_type.is_char_device() || file_type.is_block_device()) {
        return Err(TarError::UnknownFileType {
            path: src.to_path_buf(),
        });
    }
    // The same major/minor split as the tar crate.
    let rdev = metadata.rdev();
    let major = ((rdev >> 32) & 0xffff_f000) | ((rdev >> 8) & 0x0000_0fff);
    let minor = ((rdev >> 12) & 0xffff_ff00) | (rdev & 0x0000_00ff);
    header.set_device_major(major as u32)?;
    header.set_device_minor(minor as u32)?;
    Ok(())
}

#[cfg(not(unix))]
fn add_device_numbers(
    _header: &mut Header,
    src: &Path,
    _metadata: &Metadata,
) -> Result<(), TarError> {
    Err(TarError::UnknownFileType {
        path: src.to_path_buf(),
    })
}

/// Wraps an I/O error with `context`. tar's own errors already name the file.
fn with_io_context(err: TarError, context: impl FnOnce(io::Error) -> TarError) -> TarError {
    match err {
        TarError::Io(source) => context(source),
        err => err,
    }
}

/// The size of the name and linkname fields.
const NAME_LEN: usize = 100;
/// The size of the ustar prefix field.
const PREFIX_LEN: usize = 155;
/// The longest name of a ustar archive: a prefix, a '/' and a name.
const USTAR_NAME_LEN: usize = PREFIX_LEN + 1 + NAME_LEN;
/// The longest v7 name GNU tar reports; it still writes a 100-byte name.
const V7_NAME_MAX: usize = 99;

/// Writes one entry, with the long-name or pax entries its name and link target
/// need. `nanos` is the sub-second part of the mtime.
fn write_entry<W: Write>(
    builder: &mut Builder<W>,
    header: &mut Header,
    name: &Path,
    target: Option<&Path>,
    data: impl Read,
    nanos: u32,
    options: &CreateOptions,
) -> Result<Vec<TarError>, TarError> {
    let format = options.format;
    // oldgnu keeps a NUL after the name, so it fits one byte less.
    let gnu_field_len = if format == ArchiveFormat::OldGnu {
        NAME_LEN - 1
    } else {
        NAME_LEN
    };
    let is_dir = header.entry_type().is_dir();
    let name_bytes = archive_name(name, is_dir, options.allow_absolute)?;
    let mut problems = Vec::new();
    // The 'L'/'K' long-name entries, and the pax records, the entry needs.
    let mut long_entries: Vec<(u8, Vec<u8>)> = Vec::new();
    let mut records: Vec<u8> = Vec::new();

    match format {
        ArchiveFormat::Ustar => match split_ustar_name(&name_bytes) {
            Some((prefix, name_field)) => {
                set_field(&mut header.as_old_mut().name, name_field);
                if let Some(ustar) = header.as_ustar_mut() {
                    set_field(&mut ustar.prefix, prefix);
                }
            }
            None => {
                problems.push(TarError::FileNameTooLong {
                    path: name.to_path_buf(),
                    max: USTAR_NAME_LEN,
                });
                return Ok(problems);
            }
        },
        ArchiveFormat::V7 => {
            if name_bytes.len() > NAME_LEN {
                problems.push(TarError::FileNameTooLong {
                    path: name.to_path_buf(),
                    max: V7_NAME_MAX,
                });
                return Ok(problems);
            }
            set_field(&mut header.as_old_mut().name, &name_bytes);
        }
        ArchiveFormat::Gnu | ArchiveFormat::OldGnu => {
            if name_bytes.len() > gnu_field_len {
                long_entries.push((b'L', nul_terminated(&name_bytes)));
            }
            set_field(
                &mut header.as_old_mut().name,
                &name_bytes[..name_bytes.len().min(gnu_field_len)],
            );
        }
        ArchiveFormat::Posix => {
            if name_bytes.len() > NAME_LEN {
                records.extend(pax_record("path", &name_bytes));
            }
            set_field(
                &mut header.as_old_mut().name,
                &name_bytes[..name_bytes.len().min(NAME_LEN)],
            );
        }
    }

    if let Some(target) = target {
        let target_bytes = path_bytes(target)?;
        let stored = &target_bytes[..target_bytes.len().min(NAME_LEN)];
        match format {
            ArchiveFormat::Gnu | ArchiveFormat::OldGnu => {
                if target_bytes.len() > gnu_field_len {
                    long_entries.push((b'K', nul_terminated(&target_bytes)));
                }
            }
            ArchiveFormat::Ustar | ArchiveFormat::V7 => {
                if target_bytes.len() > NAME_LEN {
                    problems.push(TarError::LinkNameTooLong {
                        target: target.to_path_buf(),
                    });
                }
            }
            ArchiveFormat::Posix => {
                if target_bytes.len() > NAME_LEN {
                    records.extend(pax_record("linkpath", &target_bytes));
                }
            }
        }
        set_field(&mut header.as_old_mut().linkname, stored);
    }

    if format == ArchiveFormat::Posix && nanos != 0 {
        let seconds = header.mtime().unwrap_or(0);
        let frac = format!("{nanos:09}");
        let value = format!("{seconds}.{}", frac.trim_end_matches('0'));
        records.extend(pax_record("mtime", value.as_bytes()));
    }

    for (flag, data) in long_entries {
        let mode = if format == ArchiveFormat::OldGnu {
            0o100_644
        } else {
            0o644
        };
        write_long_entry(builder, flag, mode, &data)?;
    }
    if !records.is_empty() {
        write_extended_header(builder, &name_bytes, &records, header.mtime().unwrap_or(0))?;
    }

    header.set_cksum();
    builder.append(header, data)?;
    Ok(problems)
}

/// The name of `path` in the archive, without `.` components and with a
/// trailing slash for a directory.
fn archive_name(path: &Path, is_dir: bool, allow_absolute: bool) -> Result<Vec<u8>, TarError> {
    // At most the path plus a trailing slash, so it never reallocates.
    let mut name = Vec::with_capacity(path.as_os_str().len() + 1);
    for component in path.components() {
        match component {
            Component::CurDir => {
                // `.` comes only first; keep it only if nothing follows.
                if path.components().nth(1).is_none() {
                    name.push(b'.');
                }
            }
            Component::Normal(part) => {
                if !name.is_empty() && !name.ends_with(b"/") {
                    name.push(b'/');
                }
                let bytes =
                    uucore::os_str_as_bytes(part).map_err(|_| TarError::NameNotUnicode {
                        path: PathBuf::from(part),
                    })?;
                name.extend_from_slice(bytes);
            }
            RootDir => {
                if allow_absolute {
                    name.push(b'/');
                }
            }
            // A drive-relative name such as `C:file` is not absolute, so it
            // keeps no prefix even with `allow_absolute`.
            Prefix(prefix) if allow_absolute && path.is_absolute() => {
                let bytes = path_bytes(Path::new(prefix.as_os_str()))?;
                name.extend(bytes.iter().map(|&b| if b == b'\\' { b'/' } else { b }));
            }
            ParentDir => {
                return Err(TarError::NameHasParentDir {
                    path: path.to_path_buf(),
                })
            }
            Prefix(_) => {
                return Err(TarError::NameNotRelative {
                    path: path.to_path_buf(),
                })
            }
        }
    }
    if is_dir && !name.ends_with(b"/") {
        name.push(b'/');
    }
    Ok(name)
}

/// Splits a long name at a `/` into a ustar prefix and name, with the longest
/// prefix that fits, as GNU tar does.
fn split_ustar_name(name: &[u8]) -> Option<(&[u8], &[u8])> {
    if name.len() <= NAME_LEN {
        return Some((&[], name));
    }
    name.iter()
        .enumerate()
        .rev()
        .filter(|&(_, &byte)| byte == b'/')
        .find_map(|(index, _)| {
            let (prefix, rest) = (&name[..index], &name[index + 1..]);
            (prefix.len() <= PREFIX_LEN && !rest.is_empty() && rest.len() <= NAME_LEN)
                .then_some((prefix, rest))
        })
}

/// Stores `value`, which the caller has cut to fit, in a header field.
fn set_field(field: &mut [u8], value: &[u8]) {
    field.fill(0);
    field[..value.len()].copy_from_slice(value);
}

/// The sub-second part of the modification time of an entry.
fn mtime_nanos(metadata: &Metadata) -> u32 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |since_epoch| since_epoch.subsec_nanos())
}

/// A GNU "././@LongLink" entry holding `data`.
fn write_long_entry<W: Write>(
    builder: &mut Builder<W>,
    flag: u8,
    mode: u32,
    data: &[u8],
) -> io::Result<()> {
    let mut header = Header::new_gnu();
    set_field(&mut header.as_old_mut().name, b"././@LongLink");
    header.set_mode(mode);
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(0);
    header.set_size(data.len() as u64);
    header.set_entry_type(EntryType::new(flag));
    header.set_cksum();
    builder.append(&header, data)
}

/// A pax extended header holding `records`, named `DIR/PaxHeaders/NAME`.
fn write_extended_header<W: Write>(
    builder: &mut Builder<W>,
    name: &[u8],
    records: &[u8],
    mtime: u64,
) -> io::Result<()> {
    let trimmed = name.strip_suffix(b"/").unwrap_or(name);
    let (dir, base): (&[u8], &[u8]) = match trimmed.iter().rposition(|&byte| byte == b'/') {
        Some(index) => (&trimmed[..index], &trimmed[index + 1..]),
        None => (b".", trimmed),
    };
    let mut extended_name = [dir, b"/PaxHeaders/", base].concat();
    extended_name.truncate(NAME_LEN);

    let mut header = Header::new_ustar();
    set_field(&mut header.as_old_mut().name, &extended_name);
    header.set_mode(0o644);
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(mtime);
    header.set_size(records.len() as u64);
    header.set_entry_type(EntryType::new(b'x'));
    header.set_cksum();
    builder.append(&header, records)
}

/// A pax record, "LEN KEY=VALUE\n", where LEN counts the whole record.
fn pax_record(key: &str, value: &[u8]) -> Vec<u8> {
    // The space, the key, the '=', the value and the newline.
    let body_len = 1 + key.len() + 1 + value.len() + 1;
    let mut len = body_len;
    loop {
        let total = len.to_string().len() + body_len;
        if total == len {
            break;
        }
        len = total;
    }
    let mut record = format!("{len} {key}=").into_bytes();
    record.extend_from_slice(value);
    record.push(b'\n');
    record
}

fn nul_terminated(bytes: &[u8]) -> Vec<u8> {
    let mut data = bytes.to_vec();
    data.push(0);
    data
}

/// The bytes of a path in an archive; none on Windows for invalid Unicode.
fn path_bytes(path: &Path) -> Result<Vec<u8>, TarError> {
    uucore::os_str_as_bytes(path.as_os_str())
        .map(<[u8]>::to_vec)
        .map_err(|_| TarError::NameNotUnicode {
            path: path.to_path_buf(),
        })
}

fn print_verbose_tree(status_output: &mut impl Write, path: &Path, recursive: bool) -> UResult<()> {
    let tree = if recursive {
        get_tree(path)?
    } else {
        vec![path.to_path_buf()]
    };
    let to_print = tree
        .iter()
        .map(|p| (is_real_dir(p), p.display().to_string()))
        .map(|(is_dir, path)| {
            if is_dir {
                format!("{}{}", path, path::MAIN_SEPARATOR)
            } else {
                path
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    writeln!(status_output, "{to_print}").map_err(TarError::Io)?;
    Ok(())
}

fn get_normalized_path(path: &Path, allow_absolute: bool) -> Result<PathBuf, TarError> {
    if let Some(normalized) = normalize_path(path, allow_absolute) {
        let original_components: Vec<Component> = path.components().collect();
        let normalized_components: Vec<Component> = normalized.components().collect();
        if original_components.len() > normalized_components.len() {
            let removed: PathBuf = original_components
                [..original_components.len() - normalized_components.len()]
                .iter()
                .collect();
            super::warn_removed_prefix(removed.display())?;
        }
        Ok(normalized)
    } else {
        Ok(path.to_path_buf())
    }
}

/// Returns true for a directory, but not for a symlink to a directory, which
/// is archived as a symlink.
fn is_real_dir(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|m| m.is_dir())
}

fn get_tree(path: &Path) -> Result<Vec<PathBuf>, std::io::Error> {
    let mut paths = Vec::new();
    let mut stack = VecDeque::new();
    stack.push_back(path.to_path_buf());

    while let Some(current) = stack.pop_back() {
        paths.push(current.clone());
        if is_real_dir(&current) {
            for entry in fs::read_dir(current)? {
                let child = entry?.path();
                stack.push_back(child);
            }
        }
    }

    Ok(paths)
}

fn normalize_path(path: &Path, allow_absolute: bool) -> Option<PathBuf> {
    if path.is_absolute() && !allow_absolute {
        Some(
            path.components()
                .filter(|c| !matches!(c, RootDir | ParentDir | Prefix(_)))
                .collect::<PathBuf>(),
        )
    } else {
        None
    }
}

#[cfg(test)]
#[path = "create_tests.rs"]
mod tests;
