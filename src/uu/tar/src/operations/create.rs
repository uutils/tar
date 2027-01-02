// This file is part of the uutils tar package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

use crate::compression::ArchiveWriter;
use crate::errors::{
    finish_after_previous_errors, report_file_change, report_recoverable, TarError,
};
use crate::CompressionMode;
use std::fs::{self, Metadata};
use std::io::{self, BufWriter, Read, Write};
use std::path::Component::{self, ParentDir, Prefix, RootDir};
use std::path::{self, Path, PathBuf};
use tar::{Builder, Header, HeaderMode};
use uucore::error::UResult;

#[derive(Clone, Debug)]
pub struct CreateOptions {
    pub allow_absolute: bool,
    pub verbose: bool,
    pub recursive: bool,
    pub ignore_failed_read: bool,
    pub compression: CompressionMode,
}

impl Default for CreateOptions {
    fn default() -> Self {
        Self {
            allow_absolute: false,
            verbose: false,
            recursive: true,
            ignore_failed_read: false,
            compression: CompressionMode::None,
        }
    }
}

struct CreateState<'a, W: Write> {
    status_output: &'a mut W,
    verbose: bool,
    ignore_failed_read: bool,
    failed_read: bool,
}

impl<W: Write> CreateState<'_, W> {
    fn report_stat_error(&mut self, path: &Path, source: io::Error) -> Result<(), TarError> {
        self.status_output.flush().map_err(TarError::Io)?;
        if self.ignore_failed_read {
            report_recoverable(&TarError::WarningCannotStat {
                path: path.to_path_buf(),
                source,
            })
        } else {
            self.failed_read = true;
            report_recoverable(&TarError::CannotStat {
                path: path.to_path_buf(),
                source,
            })
        }
    }

    fn report_open_error(&mut self, path: &Path, source: io::Error) -> Result<(), TarError> {
        self.status_output.flush().map_err(TarError::Io)?;
        if self.ignore_failed_read {
            report_recoverable(&TarError::WarningCannotOpen {
                path: path.to_path_buf(),
                source,
            })
        } else {
            self.failed_read = true;
            report_recoverable(&TarError::CannotOpen {
                path: path.to_path_buf(),
                source,
            })
        }
    }

    fn write_verbose(&mut self, path: &Path, is_dir: bool) -> Result<(), TarError> {
        if !self.verbose {
            return Ok(());
        }
        if is_dir {
            writeln!(
                self.status_output,
                "{}{}",
                path.display(),
                path::MAIN_SEPARATOR
            )
        } else {
            writeln!(self.status_output, "{}", path.display())
        }
        .map_err(TarError::Io)?;
        // Flush before any stderr diagnostic about this entry.
        self.status_output.flush().map_err(TarError::Io)?;
        Ok(())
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
        ignore_failed_read,
        compression,
    } = *options;
    let output = BufWriter::new(output);
    let mut status_output = BufWriter::new(status_output);

    // Create Builder instance
    let writer = ArchiveWriter::new(output, compression)?;
    let mut builder = Builder::new(writer);
    builder.preserve_absolute(allow_absolute);

    let mut state = CreateState {
        status_output: &mut status_output,
        verbose,
        ignore_failed_read,
        failed_read: false,
    };

    // Add each file or directory to the archive
    for &path in files {
        // A missing operand is reported and skipped; the other operands are
        // still archived, as with GNU tar. `symlink_metadata` does not follow
        // symlinks, so a dangling symlink is not treated as missing.
        let metadata = match path.symlink_metadata() {
            Ok(metadata) => metadata,
            Err(source) => {
                state.report_stat_error(path, source)?;
                continue;
            }
        };

        let normalized_name = get_normalized_path(path, allow_absolute)?;

        if metadata.is_dir() {
            if recursive {
                // If it's a directory, recursively add all contents
                append_tree(&mut builder, &mut state, path, &normalized_name)
            } else if let Err(source) = fs::read_dir(path) {
                state.report_open_error(path, source)?;
                continue;
            } else {
                // --no-recursion: the directory entry only, named with a trailing
                // slash like the top directory added by append_tree
                append_entry(
                    &mut builder,
                    &mut state,
                    path,
                    &normalized_name.join(""),
                    &metadata,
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
            append_entry(&mut builder, &mut state, path, &normalized_name, &metadata).map_err(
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

    if state.failed_read {
        return finish_after_previous_errors();
    }
    Ok(())
}

/// Adds `src` and everything below it, `src` itself named `name/`, without
/// following symlinks.
fn append_tree<W: Write, S: Write>(
    builder: &mut Builder<W>,
    state: &mut CreateState<'_, S>,
    src: &Path,
    name: &Path,
) -> Result<(), TarError> {
    let mut stack = vec![src.to_path_buf()];
    while let Some(entry) = stack.pop() {
        let entry_name = name.join(entry.strip_prefix(src).unwrap_or(&entry));
        let metadata = match entry.symlink_metadata() {
            Ok(metadata) => metadata,
            Err(source) => {
                state.report_stat_error(&entry, source)?;
                continue;
            }
        };
        if metadata.is_dir() {
            let children = match fs::read_dir(&entry) {
                Ok(children) => children,
                Err(source) => {
                    state.report_open_error(&entry, source)?;
                    continue;
                }
            };
            for child in children {
                stack.push(child?.path());
            }
            // `/` with the leading slash stripped has no name of its own.
            if entry_name != Path::new("") {
                append_entry(builder, state, &entry, &entry_name, &metadata)?;
            }
        } else {
            append_entry(builder, state, &entry, &entry_name, &metadata)?;
        }
    }
    Ok(())
}

/// Adds one entry under `name`. `metadata` is the entry's own, not its target's.
fn append_entry<W: Write, S: Write>(
    builder: &mut Builder<W>,
    state: &mut CreateState<'_, S>,
    src: &Path,
    name: &Path,
    metadata: &Metadata,
) -> Result<(), TarError> {
    let file_type = metadata.file_type();
    if file_type.is_file() {
        return append_file(builder, state, src, name);
    }
    let mut header = entry_header(metadata)?;
    if file_type.is_dir() {
        state.write_verbose(src, true)?;
        builder.append_data(&mut header, name, io::empty())?;
    } else if file_type.is_symlink() {
        let target = fs::read_link(src)?;
        state.write_verbose(src, false)?;
        builder.append_link(&mut header, name, target)?;
    } else {
        append_special(builder, header, src, name, metadata)?;
        state.write_verbose(src, false)?;
    }
    Ok(())
}

/// Adds a regular file, cut or padded to the size in its header if it changes.
fn append_file<W: Write, S: Write>(
    builder: &mut Builder<W>,
    state: &mut CreateState<'_, S>,
    src: &Path,
    name: &Path,
) -> Result<(), TarError> {
    let file = match fs::File::open(src) {
        Ok(file) => file,
        Err(source) => {
            state.report_open_error(src, source)?;
            return Ok(());
        }
    };
    let metadata = file.metadata()?;
    state.write_verbose(src, false)?;
    let size = metadata.len();
    let mut contents = (&file).take(size);
    let padded = contents.by_ref().chain(io::repeat(0)).take(size);
    builder.append_data(&mut entry_header(&metadata)?, name, padded)?;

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

fn entry_header(metadata: &Metadata) -> io::Result<Header> {
    let mut header = Header::new_gnu();
    header.set_metadata_in_mode(metadata, HeaderMode::Complete);
    // The type is in the typeflag; GNU tar keeps it out of the mode field.
    header.set_mode(header.mode()? & 0o7777);
    Ok(header)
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
