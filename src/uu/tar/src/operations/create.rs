// This file is part of the uutils tar package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

use crate::compression::ArchiveWriter;
use crate::errors::{
    finish_after_previous_errors, report_file_change, report_recoverable, TarError,
};
use crate::CompressionMode;
use std::collections::HashMap;
use std::fs::{self, Metadata};
use std::io::{self, BufWriter, Read, Write};
use std::path::Component::{self, ParentDir, Prefix, RootDir};
use std::path::{self, Path, PathBuf};
use tar::{Builder, EntryType, Header, HeaderMode};
use uucore::error::UResult;

#[derive(Clone, Debug)]
pub struct CreateOptions {
    pub allow_absolute: bool,
    pub verbose: bool,
    pub recursive: bool,
    pub dereference: bool,
    pub compression: CompressionMode,
}

impl Default for CreateOptions {
    fn default() -> Self {
        Self {
            allow_absolute: false,
            verbose: false,
            recursive: true,
            dereference: false,
            compression: CompressionMode::None,
        }
    }
}

struct ArchiveState<W: Write, S: Write> {
    builder: Builder<W>,
    status_output: BufWriter<S>,
    verbose: bool,
    dereference: bool,
    /// Records the first archived path for each `(dev, ino)` regular file when
    /// dereferencing symlinks, so subsequent references become hard links.
    seen_inodes: HashMap<(u64, u64), PathBuf>,
    /// Active ancestor directories while traversing with `--dereference`,
    /// preventing infinite recursion on symlink cycles.
    ancestors: Vec<DirId>,
    had_recoverable_error: bool,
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
        dereference,
        compression,
    } = *options;
    let output = BufWriter::new(output);
    let writer = ArchiveWriter::new(output, compression)?;
    let mut builder = Builder::new(writer);
    builder.preserve_absolute(allow_absolute);

    let mut state = ArchiveState {
        builder,
        status_output: BufWriter::new(status_output),
        verbose,
        dereference,
        seen_inodes: HashMap::new(),
        ancestors: Vec::new(),
        had_recoverable_error: false,
    };

    // Add each file or directory to the archive
    for &path in files {
        // A missing operand (or dangling symlink with -h) is reported and
        // skipped; the other operands are still archived, as with GNU tar.
        let metadata = match read_metadata(path, dereference) {
            Ok(metadata) => metadata,
            Err(source) => {
                state.report_recoverable_error(&TarError::CannotStat {
                    path: path.to_path_buf(),
                    source,
                })?;
                continue;
            }
        };

        let normalized_name = get_normalized_path(path, allow_absolute)?;

        if metadata.is_dir() {
            if recursive {
                append_dir_recursive(&mut state, path, path, &normalized_name, &metadata)
            } else {
                // --no-recursion: the directory entry only, named with a trailing
                // slash like the top directory added by append_dir_recursive
                state.print_verbose(path, true)?;
                append_entry(&mut state, path, &normalized_name.join(""), &metadata)
            }
            .map_err(|e| {
                with_io_context(e, |source| TarError::CannotAddDirectory {
                    path: path.to_path_buf(),
                    source,
                })
            })?;
        } else {
            state.print_verbose(path, false)?;
            append_entry(&mut state, path, &normalized_name, &metadata).map_err(|e| {
                with_io_context(e, |source| TarError::CannotAddFile {
                    path: path.to_path_buf(),
                    source,
                })
            })?;
        }
    }

    state.status_output.flush().map_err(TarError::Io)?;
    state
        .builder
        .finish()
        .map_err(TarError::CannotFinalizeArchive)?;
    let writer = state
        .builder
        .into_inner()
        .map_err(|e| TarError::TarOperationError(format!("Failed to finalize archive: {e}")))?;
    writer.finish()?;

    if state.had_recoverable_error {
        return finish_after_previous_errors();
    }
    Ok(())
}

impl<W: Write, S: Write> ArchiveState<W, S> {
    fn print_verbose(&mut self, path: &Path, is_dir: bool) -> Result<(), TarError> {
        if !self.verbose {
            return Ok(());
        }
        if is_dir {
            writeln!(
                self.status_output,
                "{}{}",
                path.display(),
                path::MAIN_SEPARATOR
            )?;
        } else {
            writeln!(self.status_output, "{}", path.display())?;
        }
        // Flush before any error or warning is written to stderr.
        self.status_output.flush()?;
        Ok(())
    }

    fn report_recoverable_error(&mut self, err: &TarError) -> Result<(), TarError> {
        self.status_output.flush()?;
        report_recoverable(err)?;
        self.had_recoverable_error = true;
        Ok(())
    }
}

fn read_metadata(path: &Path, dereference: bool) -> io::Result<Metadata> {
    if dereference {
        fs::metadata(path)
    } else {
        fs::symlink_metadata(path)
    }
}

#[cfg(unix)]
type DirId = (u64, u64);

#[cfg(not(unix))]
type DirId = PathBuf;

#[cfg(unix)]
fn file_id(metadata: &Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((metadata.dev(), metadata.ino()))
}

#[cfg(not(unix))]
fn file_id(_metadata: &Metadata) -> Option<(u64, u64)> {
    None
}

#[cfg(unix)]
fn dir_id(_path: &Path, metadata: &Metadata) -> Option<DirId> {
    file_id(metadata)
}

#[cfg(not(unix))]
fn dir_id(path: &Path, _metadata: &Metadata) -> Option<DirId> {
    fs::canonicalize(path).ok()
}

/// Recursively adds `dir` and everything below it, keeping `root` -> `root_name`
/// mapping while guarding against directory symlink cycles when dereferencing.
fn append_dir_recursive<W: Write, S: Write>(
    state: &mut ArchiveState<W, S>,
    root: &Path,
    dir: &Path,
    root_name: &Path,
    metadata: &Metadata,
) -> Result<(), TarError> {
    let current_dir_id = if state.dereference {
        dir_id(dir, metadata)
    } else {
        None
    };

    if let Some(id) = current_dir_id {
        if state.ancestors.contains(&id) {
            state.report_recoverable_error(&TarError::TooManySymlinkLevels {
                path: dir.to_path_buf(),
            })?;
            return Ok(());
        }
        state.ancestors.push(id);
        let result = append_dir_contents(state, root, dir, root_name, metadata);
        state.ancestors.pop();
        return result;
    }

    append_dir_contents(state, root, dir, root_name, metadata)
}

fn append_dir_contents<W: Write, S: Write>(
    state: &mut ArchiveState<W, S>,
    root: &Path,
    dir: &Path,
    root_name: &Path,
    metadata: &Metadata,
) -> Result<(), TarError> {
    let entry_name = root_name.join(dir.strip_prefix(root).unwrap_or(dir));
    state.print_verbose(dir, true)?;
    // `/` with the leading slash stripped has no name of its own.
    if entry_name != Path::new("") {
        append_entry(state, dir, &entry_name, metadata)?;
    }

    // Collect entries before descending so the directory descriptor is closed
    // before recursing into subdirectories.
    let children: Vec<PathBuf> = fs::read_dir(dir)?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<io::Result<_>>()?;

    for child_path in children {
        let child_meta = match read_metadata(&child_path, state.dereference) {
            Ok(meta) => meta,
            Err(source) => {
                if source.kind() == io::ErrorKind::NotFound {
                    state.status_output.flush()?;
                    report_file_change(&TarError::FileRemoved { path: child_path })?;
                } else {
                    state.report_recoverable_error(&TarError::CannotStat {
                        path: child_path,
                        source,
                    })?;
                }
                continue;
            }
        };

        if child_meta.is_dir() {
            append_dir_recursive(state, root, &child_path, root_name, &child_meta)?;
        } else {
            let child_name = root_name.join(child_path.strip_prefix(root).unwrap_or(&child_path));
            state.print_verbose(&child_path, false)?;
            append_entry(state, &child_path, &child_name, &child_meta)?;
        }
    }
    Ok(())
}

/// Adds one entry under `name`. `metadata` is the entry's own (or its target's
/// when `--dereference` is enabled).
fn append_entry<W: Write, S: Write>(
    state: &mut ArchiveState<W, S>,
    src: &Path,
    name: &Path,
    metadata: &Metadata,
) -> Result<(), TarError> {
    let file_type = metadata.file_type();
    if file_type.is_file() {
        let id = state.dereference.then(|| file_id(metadata)).flatten();
        if let Some(target) = id.and_then(|id| state.seen_inodes.get(&id)) {
            let mut header = entry_header(metadata)?;
            header.set_entry_type(EntryType::Link);
            header.set_size(0);
            state.builder.append_link(&mut header, name, target)?;
            return Ok(());
        }
        append_file(&mut state.builder, src, name)?;
        if let Some(id) = id {
            state.seen_inodes.insert(id, name.to_path_buf());
        }
        return Ok(());
    }
    let mut header = entry_header(metadata)?;
    if file_type.is_dir() {
        state.builder.append_data(&mut header, name, io::empty())?;
    } else if file_type.is_symlink() {
        state
            .builder
            .append_link(&mut header, name, fs::read_link(src)?)?;
    } else {
        append_special(&mut state.builder, header, src, name, metadata)?;
    }
    Ok(())
}

/// Adds a regular file, cut or padded to the size in its header if it changes.
fn append_file<W: Write>(
    builder: &mut Builder<W>,
    src: &Path,
    name: &Path,
) -> Result<(), TarError> {
    let file = fs::File::open(src)?;
    let metadata = file.metadata()?;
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
