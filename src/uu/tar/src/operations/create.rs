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
#[cfg(unix)]
use std::collections::{HashMap, HashSet};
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
    pub check_links: bool,
    pub compression: CompressionMode,
}

impl Default for CreateOptions {
    fn default() -> Self {
        Self {
            allow_absolute: false,
            verbose: false,
            recursive: true,
            check_links: false,
            compression: CompressionMode::None,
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
        check_links,
        compression,
    } = *options;
    let output = BufWriter::new(output);
    let mut status_output = BufWriter::new(status_output);

    // Create Builder instance
    let writer = ArchiveWriter::new(output, compression)?;
    let mut builder = Builder::new(writer);
    builder.preserve_absolute(allow_absolute);

    let mut hard_links = HardLinkTracker::new();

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

        let (normalized_name, removed_prefix) = get_normalized_path(path, allow_absolute)?;

        if metadata.is_dir() {
            if recursive {
                // If it's a directory, recursively add all contents
                append_tree(
                    &mut builder,
                    path,
                    &normalized_name,
                    removed_prefix.as_deref(),
                    &mut hard_links,
                )
            } else {
                // --no-recursion: the directory entry only, named with a trailing
                // slash like the top directory added by append_tree
                append_entry(
                    &mut builder,
                    path,
                    &normalized_name.join(""),
                    &metadata,
                    removed_prefix.as_deref(),
                    &mut hard_links,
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
            append_entry(
                &mut builder,
                path,
                &normalized_name,
                &metadata,
                removed_prefix.as_deref(),
                &mut hard_links,
            )
            .map_err(|e| {
                with_io_context(e, |source| TarError::CannotAddFile {
                    path: path.to_path_buf(),
                    source,
                })
            })?;
        }
    }

    builder.finish().map_err(TarError::CannotFinalizeArchive)?;
    let writer = builder
        .into_inner()
        .map_err(|e| TarError::TarOperationError(format!("Failed to finalize archive: {e}")))?;
    writer.finish()?;

    status_output.flush().map_err(TarError::Io)?;
    if check_links {
        for path in hard_links.missing_links() {
            report_recoverable(&TarError::MissingLinks { path })?;
        }
    }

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
    removed_prefix: Option<&str>,
    hard_links: &mut HardLinkTracker,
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
                append_entry(
                    builder,
                    &entry,
                    &entry_name,
                    &metadata,
                    removed_prefix,
                    hard_links,
                )?;
            }
        } else {
            append_entry(
                builder,
                &entry,
                &entry_name,
                &metadata,
                removed_prefix,
                hard_links,
            )?;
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
    removed_prefix: Option<&str>,
    hard_links: &mut HardLinkTracker,
) -> Result<(), TarError> {
    let file_type = metadata.file_type();
    if file_type.is_file() || file_type.is_symlink() {
        if let Some(target) = hard_links.record_or_link(metadata, name, removed_prefix)? {
            let mut header = entry_header(metadata)?;
            header.set_entry_type(EntryType::Link);
            header.set_size(0);
            builder.append_link(&mut header, name, &target)?;
            return Ok(());
        }
    }
    if file_type.is_file() {
        return append_file(builder, src, name);
    }
    let mut header = entry_header(metadata)?;
    if file_type.is_dir() {
        builder.append_data(&mut header, name, io::empty())?;
    } else if file_type.is_symlink() {
        builder.append_link(&mut header, name, fs::read_link(src)?)?;
    } else {
        append_special(builder, header, src, name, metadata)?;
    }
    Ok(())
}

#[cfg(unix)]
struct HardLinkEntry {
    name: PathBuf,
    remaining: u64,
    seen_names: HashSet<PathBuf>,
}

#[cfg(unix)]
struct HardLinkTracker {
    entries: Vec<HardLinkEntry>,
    index: HashMap<(u64, u64), usize>,
    warned_prefixes: HashSet<String>,
}

#[cfg(unix)]
impl HardLinkTracker {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
            index: HashMap::new(),
            warned_prefixes: HashSet::new(),
        }
    }

    fn record_or_link(
        &mut self,
        metadata: &Metadata,
        name: &Path,
        removed_prefix: Option<&str>,
    ) -> Result<Option<PathBuf>, TarError> {
        use std::os::unix::fs::MetadataExt;

        let nlink = metadata.nlink();
        if nlink <= 1 {
            return Ok(None);
        }

        if let Some(prefix) = removed_prefix {
            if self.warned_prefixes.insert(prefix.to_owned()) {
                super::warn_removed_link_prefix(prefix)?;
            }
        }

        let key = (metadata.dev(), metadata.ino());
        let normalized_name: PathBuf = name.components().collect();
        if let Some(&idx) = self.index.get(&key) {
            let entry = &mut self.entries[idx];
            // Archiving the same path twice (e.g. `tar -cf a.tar f1 f1`) must
            // neither emit a self-link nor hide another unarchived hard link.
            if !entry.seen_names.insert(normalized_name) {
                return Ok(None);
            }
            entry.remaining = entry.remaining.saturating_sub(1);
            return Ok(Some(entry.name.clone()));
        }

        let idx = self.entries.len();
        let mut seen_names = HashSet::new();
        seen_names.insert(normalized_name);
        self.entries.push(HardLinkEntry {
            name: name.to_path_buf(),
            remaining: nlink - 1,
            seen_names,
        });
        self.index.insert(key, idx);
        Ok(None)
    }

    fn missing_links(&self) -> Vec<PathBuf> {
        self.entries
            .iter()
            .filter(|entry| entry.remaining > 0)
            .map(|entry| entry.name.clone())
            .collect()
    }
}

#[cfg(not(unix))]
struct HardLinkTracker;

#[cfg(not(unix))]
impl HardLinkTracker {
    fn new() -> Self {
        Self
    }

    fn record_or_link(
        &mut self,
        _metadata: &Metadata,
        _name: &Path,
        _removed_prefix: Option<&str>,
    ) -> Result<Option<PathBuf>, TarError> {
        Ok(None)
    }

    fn missing_links(&self) -> Vec<PathBuf> {
        Vec::new()
    }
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

fn get_normalized_path(
    path: &Path,
    allow_absolute: bool,
) -> Result<(PathBuf, Option<String>), TarError> {
    if let Some(normalized) = normalize_path(path, allow_absolute) {
        let original_components: Vec<Component> = path.components().collect();
        let normalized_components: Vec<Component> = normalized.components().collect();
        let removed = if original_components.len() > normalized_components.len() {
            let removed: PathBuf = original_components
                [..original_components.len() - normalized_components.len()]
                .iter()
                .collect();
            let prefix = removed.display().to_string();
            super::warn_removed_prefix(&prefix)?;
            Some(prefix)
        } else {
            None
        };
        Ok((normalized, removed))
    } else {
        Ok((path.to_path_buf(), None))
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
