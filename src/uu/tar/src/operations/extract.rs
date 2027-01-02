// This file is part of the uutils tar package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

use crate::compression::open_archive_reader;
use crate::errors::{finish_after_previous_errors, report_recoverable, TarError};
use crate::CompressionMode;
use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::io::{self, BufWriter, Write};
use std::path::{Component, Path, PathBuf};
use tar::{Archive, Entry, EntryType};
use uucore::error::UResult;

/// Extract files from a tar archive
///
/// # Arguments
///
/// * `verbose` - Whether to print verbose output during extraction
///
/// # Errors
///
/// Returns an error if:
/// - The archive file cannot be opened
/// - The archive format is invalid
/// - Files cannot be extracted due to I/O or permission errors
pub fn extract_archive(
    input: impl Read,
    verbose: bool,
    compression: CompressionMode,
) -> UResult<()> {
    let reader = open_archive_reader(input, compression)?;
    let mut archive = Archive::new(reader);
    let mut out = BufWriter::new(io::stdout().lock());

    // Members that were refused are reported as they are met; like GNU tar, the
    // remaining members are still extracted and the exit status records the failure.
    let mut refused_member = false;

    // Like GNU tar, directories get their permissions after their contents
    // are extracted, or a read-only directory could not be filled.
    let mut directories = Vec::new();

    let mut warned_slashes = HashSet::new();
    let mut warned_link_slashes = HashSet::new();

    // Iterate through entries for verbose output and error handling
    for entry_result in archive.entries().map_err(TarError::CannotReadEntries)? {
        let mut entry = entry_result.map_err(TarError::CannotReadEntry)?;

        // Get the path before unpacking (clone it so we can use it after borrowing entry mutably)
        let path = entry
            .path()
            .map_err(TarError::CannotReadEntryPath)?
            .to_path_buf();

        warn_leading_slashes(&path, &mut warned_slashes, &mut out, false)?;
        if verbose {
            writeln!(out, "{}", path.display()).map_err(TarError::Io)?;
        }

        // Directories with a `..` component are not deferred, so they are
        // refused in archive order
        if (entry.header().entry_type() == EntryType::Directory || super::is_dump_dir(&entry))
            && !path.components().any(|c| c == Component::ParentDir)
        {
            directories.push((path, entry));
            continue;
        }
        refused_member |= unpack_entry(&mut entry, path, &mut warned_link_slashes, &mut out)?;
    }

    // Children before parents, so a read-only parent is restored last
    directories.sort_by(|a, b| b.0.cmp(&a.0));
    for (path, mut entry) in directories {
        refused_member |= unpack_entry(&mut entry, path, &mut warned_link_slashes, &mut out)?;
    }

    out.flush().map_err(TarError::Io)?;
    if refused_member {
        return finish_after_previous_errors();
    }
    Ok(())
}

/// Drops leading slashes from a member name or hard-link target. Like GNU tar,
/// warn once for each different number of slashes.
fn warn_leading_slashes(
    path: &Path,
    warned: &mut HashSet<usize>,
    out: &mut impl Write,
    is_link_target: bool,
) -> UResult<()> {
    let slashes = path
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .take_while(|&&b| b == b'/')
        .count();
    if slashes > 0 && warned.insert(slashes) {
        out.flush().map_err(TarError::Io)?;
        let prefix = "/".repeat(slashes);
        if is_link_target {
            super::warn_removed_link_prefix(prefix).map_err(TarError::Io)?;
        } else {
            super::warn_removed_prefix(prefix).map_err(TarError::Io)?;
        }
    }
    Ok(())
}

fn strip_leading_root_and_curdir(path: &Path) -> PathBuf {
    path.components()
        .skip_while(|c| {
            matches!(
                c,
                Component::RootDir | Component::Prefix(_) | Component::CurDir
            )
        })
        .collect()
}

/// Rejects any existing symbolic link among the parent directory components of
/// `rel_path` so hard-link extraction stays inside the extraction directory.
fn reject_symlink_parents(rel_path: &Path, err_path: &Path) -> Result<(), TarError> {
    let Some(parent) = rel_path.parent() else {
        return Ok(());
    };
    let mut prefix = PathBuf::new();
    for component in parent.components() {
        prefix.push(component);
        if matches!(component, Component::CurDir) {
            continue;
        }
        match fs::symlink_metadata(&prefix) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(TarError::CannotExtract {
                    path: err_path.to_path_buf(),
                    source: io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!("destination '{}' is a symbolic link", prefix.display()),
                    ),
                });
            }
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(source) => {
                return Err(TarError::CannotExtract {
                    path: err_path.to_path_buf(),
                    source,
                });
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
fn is_same_inode(src: &Path, dst: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (fs::symlink_metadata(src), fs::symlink_metadata(dst)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

#[cfg(not(unix))]
fn is_same_inode(src: &Path, dst: &Path) -> bool {
    src == dst && fs::symlink_metadata(src).is_ok()
}

/// Unpacks a hard link entry, replacing any pre-existing non-directory file at
/// the destination and stripping leading slashes from absolute link targets
/// (like GNU tar). Returns `Ok(Some(refused))` when handled directly, or
/// `Ok(None)` to fall back to `entry.unpack_in(".")`.
fn try_unpack_hard_link<R: Read>(
    entry: &Entry<R>,
    path: &Path,
    warned_link_slashes: &mut HashSet<usize>,
    out: &mut impl Write,
) -> UResult<Option<bool>> {
    if entry.header().entry_type() != EntryType::Link {
        return Ok(None);
    }
    if path.components().any(|c| c == Component::ParentDir) {
        out.flush().map_err(TarError::Io)?;
        report_recoverable(&TarError::MemberNameContainsDotDot {
            path: path.to_path_buf(),
        })?;
        return Ok(Some(true));
    }
    let Some(link_name) = entry.link_name().map_err(TarError::CannotReadEntryPath)? else {
        return Ok(None);
    };
    if link_name.components().any(|c| c == Component::ParentDir) {
        return Ok(None);
    }

    warn_leading_slashes(&link_name, warned_link_slashes, out, true)?;

    let dst = strip_leading_root_and_curdir(path);
    let src = strip_leading_root_and_curdir(&link_name);
    if dst.as_os_str().is_empty() || src.as_os_str().is_empty() {
        return Ok(None);
    }

    reject_symlink_parents(&dst, path)?;
    reject_symlink_parents(&src, path)?;

    // Self-links or re-extracting an already linked pair is a no-op; never
    // unlink `dst` when it points to the same inode as `src`.
    if is_same_inode(&src, &dst) {
        return Ok(Some(false));
    }

    if let Some(parent) = dst.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|source| TarError::CannotExtract {
                path: path.to_path_buf(),
                source,
            })?;
        }
    }

    // Unlike regular files, tar-rs does not unlink an existing destination
    // before `hard_link`, which would fail with EEXIST on re-extraction.
    if let Ok(meta) = fs::symlink_metadata(&dst) {
        if !meta.is_dir() {
            fs::remove_file(&dst).map_err(|source| TarError::CannotExtract {
                path: path.to_path_buf(),
                source,
            })?;
        }
    }

    fs::hard_link(&src, &dst).map_err(|source| TarError::CannotExtract {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(Some(false))
}

/// Unpacks one entry into the current directory. Returns true when the entry
/// was refused, which has already been reported.
fn unpack_entry<R: Read>(
    entry: &mut Entry<R>,
    path: PathBuf,
    warned_link_slashes: &mut HashSet<usize>,
    out: &mut impl Write,
) -> UResult<bool> {
    if let Some(refused) = try_unpack_hard_link(entry, &path, warned_link_slashes, out)? {
        return Ok(refused);
    }

    // `unpack_in` skips, and returns false for, a member whose name contains
    // a `..` component, as it would escape the target directory.
    let unpacked = entry.unpack_in(".").map_err(|e| TarError::CannotExtract {
        path: path.clone(),
        source: e,
    })?;
    if !unpacked {
        out.flush().map_err(TarError::Io)?;
        report_recoverable(&TarError::MemberNameContainsDotDot { path })?;
    }
    Ok(!unpacked)
}

#[cfg(test)]
#[path = "extract_tests.rs"]
mod tests;
