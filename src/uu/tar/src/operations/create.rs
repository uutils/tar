// This file is part of the uutils tar package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

use crate::compression::ArchiveWriter;
use crate::errors::{
    finish_after_previous_errors, report_file_change, report_recoverable, TarError,
};
use crate::CompressionMode;
use std::collections::VecDeque;
use std::fs::{self, Metadata};
use std::io::{self, BufWriter, Read, Write};
use std::path::Component::{self, ParentDir, Prefix, RootDir};
use std::path::{self, Path, PathBuf};
use std::time::UNIX_EPOCH;
use tar::{Builder, EntryType, Header, HeaderMode};
use uucore::error::UResult;

/// The archive format `--format` selects.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ArchiveFormat {
    #[default]
    Gnu,
    /// GNU, with the file type in the mode field too
    OldGnu,
    Ustar,
    Posix,
    V7,
}

/// The size of the name and link name fields of a header.
const NAME_LEN: usize = 100;

#[derive(Clone, Debug)]
pub struct CreateOptions {
    pub allow_absolute: bool,
    pub verbose: bool,
    pub recursive: bool,
    pub compression: CompressionMode,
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
/// - A name does not fit in the archive format (reported the same way)
/// - Files cannot be added due to I/O or permission errors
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
    builder.preserve_absolute(allow_absolute);

    // Set when an operand could not be archived but the rest were, so that tar
    // ends with "Exiting with failure status due to previous errors" like GNU tar.
    let mut incomplete = false;

    // Add each file or directory to the archive
    for &path in files {
        // A missing operand is reported and skipped; the other operands are
        // still archived, as with GNU tar. `symlink_metadata` does not follow
        // symlinks, so a dangling symlink is not treated as missing.
        let metadata = match path.symlink_metadata() {
            Ok(metadata) => metadata,
            Err(source) => {
                report_recoverable(&TarError::CannotStat {
                    path: path.to_path_buf(),
                    source,
                })?;
                incomplete = true;
                continue;
            }
        };

        if verbose {
            print_verbose_tree(&mut status_output, path, recursive)?;
            // Before any message about this operand on stderr.
            status_output.flush().map_err(TarError::Io)?;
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
                .map(Vec::from_iter)
            }
            .map_err(|e| {
                with_io_context(e, |source| TarError::CannotAddDirectory {
                    path: path.to_path_buf(),
                    source,
                })
            })?
        } else {
            // For files and symlinks, add them directly
            append_entry(&mut builder, path, &normalized_name, &metadata, options)
                .map(Vec::from_iter)
                .map_err(|e| {
                    with_io_context(e, |source| TarError::CannotAddFile {
                        path: path.to_path_buf(),
                        source,
                    })
                })?
        };
        for problem in problems {
            status_output.flush().map_err(TarError::Io)?;
            report_recoverable(&problem)?;
            incomplete = true;
        }
    }

    builder.finish().map_err(TarError::CannotFinalizeArchive)?;
    let writer = builder
        .into_inner()
        .map_err(|e| TarError::TarOperationError(format!("Failed to finalize archive: {e}")))?;
    writer.finish()?;

    if incomplete {
        return finish_after_previous_errors();
    }
    Ok(())
}

/// Adds `src` and everything below it, `src` itself named `name/`, without
/// following symlinks. Returns the names that did not fit in the format.
fn append_tree<W: Write>(
    builder: &mut Builder<W>,
    src: &Path,
    name: &Path,
    options: &CreateOptions,
) -> Result<Vec<TarError>, TarError> {
    let mut problems = Vec::new();
    let mut stack = vec![src.to_path_buf()];
    while let Some(entry) = stack.pop() {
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
/// Returns the name that did not fit in the format, if any.
fn append_entry<W: Write>(
    builder: &mut Builder<W>,
    src: &Path,
    name: &Path,
    metadata: &Metadata,
    options: &CreateOptions,
) -> Result<Option<TarError>, TarError> {
    let file_type = metadata.file_type();
    if file_type.is_file() {
        return append_file(builder, src, name, options);
    }
    let mut header = entry_header(metadata, options.format)?;
    let mut target = None;
    if file_type.is_symlink() {
        target = Some(fs::read_link(src)?);
    } else if !file_type.is_dir() {
        prepare_special(&mut header, src, metadata, options.format)?;
    }
    write_entry(
        builder,
        header,
        name,
        target.as_deref(),
        metadata,
        io::empty(),
        options,
    )
}

/// Adds a regular file, cut or padded to the size in its header if it changes.
fn append_file<W: Write>(
    builder: &mut Builder<W>,
    src: &Path,
    name: &Path,
    options: &CreateOptions,
) -> Result<Option<TarError>, TarError> {
    let file = fs::File::open(src)?;
    let metadata = file.metadata()?;
    let size = metadata.len();
    let mut contents = (&file).take(size);
    let padded = contents.by_ref().chain(io::repeat(0)).take(size);
    let header = entry_header(&metadata, options.format)?;
    let problem = write_entry(builder, header, name, None, &metadata, padded, options)?;
    if problem.is_some() {
        // The entry was skipped, so its data was not read.
        return Ok(problem);
    }

    let missing = contents.limit();
    if missing > 0 {
        report_file_change(&TarError::FileShrank {
            path: src.to_path_buf(),
            missing,
        })?;
        return Ok(None);
    }
    let after = file.metadata()?;
    if after.len() != size || after.modified().ok() != metadata.modified().ok() {
        report_file_change(&TarError::FileChanged {
            path: src.to_path_buf(),
        })?;
    }
    Ok(None)
}

fn entry_header(metadata: &Metadata, format: ArchiveFormat) -> io::Result<Header> {
    let mut header = match format {
        ArchiveFormat::Gnu | ArchiveFormat::OldGnu => Header::new_gnu(),
        ArchiveFormat::Ustar | ArchiveFormat::Posix => Header::new_ustar(),
        ArchiveFormat::V7 => Header::new_old(),
    };
    header.set_metadata_in_mode(metadata, HeaderMode::Complete);
    // GNU tar leaves the device fields empty, not octal zeros, for non-devices.
    if let Some(gnu) = header.as_gnu_mut() {
        gnu.dev_major = [0; 8];
        gnu.dev_minor = [0; 8];
    } else if let Some(ustar) = header.as_ustar_mut() {
        ustar.dev_major = [0; 8];
        ustar.dev_minor = [0; 8];
    } else if metadata.is_file() {
        // v7 marks a regular file with NUL.
        header.as_old_mut().linkflag = [0];
    }
    if format != ArchiveFormat::OldGnu {
        // The type is in the typeflag; GNU tar keeps it out of the mode field.
        header.set_mode(header.mode()? & 0o7777);
    }
    Ok(header)
}

/// Writes an entry, after any extra entries that its long names need.
fn write_entry<W: Write>(
    builder: &mut Builder<W>,
    mut header: Header,
    name: &Path,
    target: Option<&Path>,
    metadata: &Metadata,
    data: impl Read,
    options: &CreateOptions,
) -> Result<Option<TarError>, TarError> {
    let format = options.format;
    if matches!(format, ArchiveFormat::Gnu | ArchiveFormat::OldGnu) {
        match target {
            Some(target) => builder.append_link(&mut header, name, target)?,
            None => builder.append_data(&mut header, name, data)?,
        }
        return Ok(None);
    }

    // `append_data` and `append_link` would add GNU entries for long names.
    let mut pax_records = Vec::new();
    let mut problem = None;
    let result = if options.allow_absolute {
        header.set_path_absolute(name)
    } else {
        header.set_path(name)
    };
    if let Err(err) = result {
        let bytes = archive_bytes(name);
        if bytes.len() <= NAME_LEN || name.components().any(|part| part == ParentDir) {
            return Err(err.into());
        }
        let path = name.to_path_buf();
        match format {
            ArchiveFormat::V7 => return Ok(Some(TarError::FileNameTooLong { path, max: 99 })),
            ArchiveFormat::Ustar if bytes.len() > 256 => {
                return Ok(Some(TarError::FileNameTooLong { path, max: 256 }))
            }
            ArchiveFormat::Ustar => return Ok(Some(TarError::FileNameCannotBeSplit { path })),
            _ => {}
        }
        header.as_old_mut().name.copy_from_slice(&bytes[..NAME_LEN]);
        // `set_path` may have filled the prefix before it failed.
        if let Some(ustar) = header.as_ustar_mut() {
            ustar.prefix.fill(0);
        }
        pax_records.push(("path", bytes));
    }
    if let Some(target) = target {
        let bytes = archive_bytes(target);
        header.set_link_name_literal(&bytes[..bytes.len().min(NAME_LEN)])?;
        if bytes.len() > NAME_LEN {
            if format == ArchiveFormat::Posix {
                pax_records.push(("linkpath", bytes));
            } else {
                problem = Some(TarError::LinkNameTooLong {
                    target: target.to_path_buf(),
                });
            }
        }
    }
    if format == ArchiveFormat::Posix {
        // The header holds whole seconds only.
        if let Ok(mtime) = metadata.modified()?.duration_since(UNIX_EPOCH) {
            if mtime.subsec_nanos() != 0 {
                let value = format!("{}.{:09}", mtime.as_secs(), mtime.subsec_nanos());
                pax_records.push(("mtime", value.into_bytes()));
            }
        }
    }
    if !pax_records.is_empty() {
        append_pax_header(builder, &pax_records)?;
    }
    header.set_cksum();
    builder.append(&header, data)?;
    Ok(problem)
}

/// `Builder::append_pax_extensions` with a header name, which BusyBox tar needs.
fn append_pax_header<W: Write>(
    builder: &mut Builder<W>,
    records: &[(&str, Vec<u8>)],
) -> io::Result<()> {
    let mut data = Vec::new();
    for (key, value) in records {
        // "LEN KEY=VALUE\n", where LEN counts its own digits too.
        let rest = key.len() + value.len() + 3;
        let mut len = rest;
        while len != rest + len.to_string().len() {
            len = rest + len.to_string().len();
        }
        write!(data, "{len} {key}=")?;
        data.extend_from_slice(value);
        data.push(b'\n');
    }

    let name = b"././@PaxHeader";
    let mut header = Header::new_ustar();
    header.as_old_mut().name[..name.len()].copy_from_slice(name);
    header.set_entry_type(EntryType::XHeader);
    header.set_mode(0o644);
    header.set_uid(0);
    header.set_gid(0);
    header.set_size(data.len() as u64);
    header.set_cksum();
    builder.append(&header, data.as_slice())
}

/// The bytes of `path` with `/` separators.
fn archive_bytes(path: &Path) -> Vec<u8> {
    let mut bytes = path.as_os_str().as_encoded_bytes().to_vec();
    if cfg!(windows) {
        for byte in &mut bytes {
            if *byte == b'\\' {
                *byte = b'/';
            }
        }
    }
    bytes
}

/// Sets the device numbers of `src`, or fails if the format cannot hold it.
#[cfg(unix)]
fn prepare_special(
    header: &mut Header,
    src: &Path,
    metadata: &Metadata,
    format: ArchiveFormat,
) -> Result<(), TarError> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    use uucore::fs::{major, minor};

    let file_type = metadata.file_type();
    if file_type.is_socket() {
        return Err(TarError::CannotArchiveSocket {
            path: src.to_path_buf(),
        });
    }
    if format == ArchiveFormat::V7
        || !(file_type.is_fifo() || file_type.is_char_device() || file_type.is_block_device())
    {
        return Err(TarError::UnknownFileType {
            path: src.to_path_buf(),
        });
    }
    if !file_type.is_fifo() {
        let rdev = metadata.rdev() as _;
        header.set_device_major(major(rdev) as u32)?;
        header.set_device_minor(minor(rdev) as u32)?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn prepare_special(
    _header: &mut Header,
    src: &Path,
    _metadata: &Metadata,
    _format: ArchiveFormat,
) -> Result<(), TarError> {
    Err(TarError::UnknownFileType {
        path: src.to_path_buf(),
    })
}

fn with_io_context(err: TarError, context: impl FnOnce(io::Error) -> TarError) -> TarError {
    match err {
        TarError::Io(source) => context(source),
        err => err,
    }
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
