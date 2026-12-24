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
use tar::{Builder, Header, HeaderMode};
#[cfg(unix)]
use uucore::entries::{gid2grp, grp2gid, uid2usr, usr2uid};
use uucore::error::UResult;

#[cfg(not(unix))]
use self::{uid2usr as gid2grp, usr2uid as grp2gid};

#[derive(Clone, Debug)]
pub struct CreateOptions {
    pub allow_absolute: bool,
    pub verbose: bool,
    pub recursive: bool,
    pub compression: CompressionMode,
    pub owner: Identity,
    pub group: Identity,
}

impl Default for CreateOptions {
    fn default() -> Self {
        Self {
            allow_absolute: false,
            verbose: false,
            recursive: true,
            compression: CompressionMode::None,
            owner: Identity::default(),
            group: Identity::default(),
        }
    }
}

/// What `--owner` or `--group` sets; `None` keeps the file's own.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Identity {
    /// Empty for an ID without a name.
    pub name: Option<String>,
    pub id: Option<u32>,
}

/// The longest user or group name GNU tar writes.
const MAX_NAME_LEN: usize = 31;

pub fn parse_owner<'a>(values: impl Iterator<Item = &'a String>) -> Result<Identity, TarError> {
    parse_identity(values, usr2uid, uid2usr)
}

pub fn parse_group<'a>(values: impl Iterator<Item = &'a String>) -> Result<Identity, TarError> {
    parse_identity(values, grp2gid, gid2grp)
}

/// Applies the values in order; an ID alone keeps the name of an earlier one.
fn parse_identity<'a>(
    values: impl Iterator<Item = &'a String>,
    id_of: impl Fn(&str) -> io::Result<u32>,
    name_of: impl Fn(u32) -> io::Result<String>,
) -> Result<Identity, TarError> {
    let parse_id = |text: &str| {
        text.trim_start()
            .parse()
            .map_err(|_| TarError::InvalidOwnerOrGroupId {
                value: text.to_string(),
            })
    };
    let mut identity = Identity::default();
    for value in values {
        let (name, id) = match value.split_once(':') {
            Some(("", id)) => (None, Some(parse_id(id)?)),
            Some((name, id)) => (Some(name), Some(parse_id(id)?)),
            None if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) => {
                (None, Some(parse_id(value)?))
            }
            // uucore would take "+5" for an ID.
            None if value.starts_with('+') => (Some(value.as_str()), None),
            None => (Some(value.as_str()), id_of(value).ok()),
        };
        // GNU tar reads this ID as "keep the file's own".
        identity.id = id.filter(|&id| id != u32::MAX);
        if let Some(name) = name {
            identity.name = Some(name.to_string());
        }
    }
    if identity.name.is_none() {
        identity.name = identity.id.map(|id| name_of(id).unwrap_or_default());
    }
    Ok(identity)
}

#[cfg(not(unix))]
fn usr2uid(_name: &str) -> io::Result<u32> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(not(unix))]
fn uid2usr(_id: u32) -> io::Result<String> {
    Err(io::ErrorKind::Unsupported.into())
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
    let mut missing_operand = false;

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
                missing_operand = true;
                continue;
            }
        };

        if verbose {
            print_verbose_tree(&mut status_output, path, recursive)?;
            // Before any message about this operand on stderr.
            status_output.flush().map_err(TarError::Io)?;
        }

        let normalized_name = get_normalized_path(path, allow_absolute)?;

        if metadata.is_dir() {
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
            })?;
        } else {
            // For files and symlinks, add them directly
            append_entry(&mut builder, path, &normalized_name, &metadata, options).map_err(
                |e| {
                    with_io_context(e, |source| TarError::CannotAddFile {
                        path: path.to_path_buf(),
                        source,
                    })
                },
            )?;
        }
    }

    builder.finish().map_err(TarError::CannotFinalizeArchive)?;
    let writer = builder
        .into_inner()
        .map_err(|e| TarError::TarOperationError(format!("Failed to finalize archive: {e}")))?;
    writer.finish()?;

    if missing_operand {
        return finish_after_previous_errors();
    }
    Ok(())
}

/// Adds `src` and everything below it, `src` itself named `name/`, without
/// following symlinks.
fn append_tree<W: Write>(
    builder: &mut Builder<W>,
    src: &Path,
    name: &Path,
    options: &CreateOptions,
) -> Result<(), TarError> {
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
                append_entry(builder, &entry, &entry_name, &metadata, options)?;
            }
        } else {
            append_entry(builder, &entry, &entry_name, &metadata, options)?;
        }
    }
    Ok(())
}

/// Adds one entry under `name`. `metadata` is the entry's own, not its target's.
fn append_entry<W: Write>(
    builder: &mut Builder<W>,
    src: &Path,
    name: &Path,
    metadata: &Metadata,
    options: &CreateOptions,
) -> Result<(), TarError> {
    let file_type = metadata.file_type();
    if file_type.is_file() {
        return append_file(builder, src, name, options);
    }
    let mut header = entry_header(metadata, options)?;
    if file_type.is_dir() {
        builder.append_data(&mut header, name, io::empty())?;
    } else if file_type.is_symlink() {
        builder.append_link(&mut header, name, fs::read_link(src)?)?;
    } else {
        append_special(builder, header, src, name, metadata)?;
    }
    Ok(())
}

/// Adds a regular file, cut or padded to the size in its header if it changes.
fn append_file<W: Write>(
    builder: &mut Builder<W>,
    src: &Path,
    name: &Path,
    options: &CreateOptions,
) -> Result<(), TarError> {
    let file = fs::File::open(src)?;
    let metadata = file.metadata()?;
    let size = metadata.len();
    let mut contents = (&file).take(size);
    let padded = contents.by_ref().chain(io::repeat(0)).take(size);
    builder.append_data(&mut entry_header(&metadata, options)?, name, padded)?;

    let missing = contents.limit();
    if missing > 0 {
        return report_file_change(&TarError::FileShrank {
            path: src.to_path_buf(),
            missing,
        });
    }
    let after = file.metadata()?;
    if after.len() != size || after.modified().ok() != metadata.modified().ok() {
        return report_file_change(&TarError::FileChanged {
            path: src.to_path_buf(),
        });
    }
    Ok(())
}

fn entry_header(metadata: &Metadata, options: &CreateOptions) -> io::Result<Header> {
    let mut header = Header::new_gnu();
    header.set_metadata_in_mode(metadata, HeaderMode::Complete);
    // The type is in the typeflag; GNU tar keeps it out of the mode field.
    header.set_mode(header.mode()? & 0o7777);
    if let Some(id) = options.owner.id {
        header.set_uid(u64::from(id));
    }
    if let Some(name) = &options.owner.name {
        header.set_username(fit_name(name))?;
    }
    if let Some(id) = options.group.id {
        header.set_gid(u64::from(id));
    }
    if let Some(name) = &options.group.name {
        header.set_groupname(fit_name(name))?;
    }
    Ok(header)
}

/// `name` cut to the length of a header name field, at a character boundary.
fn fit_name(name: &str) -> &str {
    let mut end = name.len().min(MAX_NAME_LEN);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    &name[..end]
}

#[cfg(unix)]
fn append_special<W: Write>(
    builder: &mut Builder<W>,
    mut header: Header,
    src: &Path,
    name: &Path,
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
    Ok(builder.append_data(&mut header, name, io::empty())?)
}

#[cfg(not(unix))]
fn append_special<W: Write>(
    _builder: &mut Builder<W>,
    _header: Header,
    src: &Path,
    _name: &Path,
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
