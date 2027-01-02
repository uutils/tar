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

    // Iterate through entries for verbose output and error handling
    for entry_result in archive.entries().map_err(TarError::CannotReadEntries)? {
        let mut entry = entry_result.map_err(TarError::CannotReadEntry)?;

        // Get the path before unpacking (clone it so we can use it after borrowing entry mutably)
        let path = entry
            .path()
            .map_err(TarError::CannotReadEntryPath)?
            .to_path_buf();

        warn_leading_slashes(&path, &mut warned_slashes, &mut out)?;
        if verbose {
            writeln!(out, "{}", path.display()).map_err(TarError::Io)?;
        }

        if is_directory(&entry) {
            // GNU tar keeps a symlink that it can't remove, and may still write
            // the members below it through the symlink. Stop instead.
            replace_symlink(&path).map_err(|e| TarError::CannotExtract {
                path: path.clone(),
                source: e,
            })?;
        }

        // Directories with a `..` component are not deferred, so they are
        // refused in archive order
        if (entry.header().entry_type() == EntryType::Directory || super::is_dump_dir(&entry))
            && !path.components().any(|c| c == Component::ParentDir)
        {
            directories.push((path, entry));
            continue;
        }
        refused_member |= unpack_entry(&mut entry, path, &mut out)?;
    }

    // Children before parents, so a read-only parent is restored last
    directories.sort_by(|a, b| b.0.cmp(&a.0));
    for (path, mut entry) in directories {
        refused_member |= unpack_entry(&mut entry, path, &mut out)?;
    }

    out.flush().map_err(TarError::Io)?;
    if refused_member {
        return finish_after_previous_errors();
    }
    Ok(())
}

/// `unpack_in` drops leading slashes from a member name. Like GNU tar, say so
/// once for each different number of them.
fn warn_leading_slashes(
    path: &Path,
    warned: &mut HashSet<usize>,
    out: &mut impl Write,
) -> UResult<()> {
    let slashes = path
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .take_while(|&&b| b == b'/')
        .count();
    if slashes > 0 && warned.insert(slashes) {
        out.flush().map_err(TarError::Io)?;
        super::warn_removed_prefix("/".repeat(slashes)).map_err(TarError::Io)?;
    }
    Ok(())
}

/// Whether tar-rs unpacks `entry` as a directory. In headers of the oldest format
/// and in incremental archives (type `D`) only the trailing slash says so.
fn is_directory<R: Read>(entry: &Entry<R>) -> bool {
    let entry_type = entry.header().entry_type();
    entry_type == EntryType::Directory
        || matches!(entry_type.as_byte(), b'0' | b'D')
            && entry.header().as_ustar().is_none()
            && entry.path_bytes().ends_with(b"/")
}

/// Like GNU tar, replaces an existing symlink that has the name of a directory
/// member, or the members below it would be written through the symlink.
fn replace_symlink(path: &Path) -> io::Result<()> {
    // `link/.` is the directory that the symlink leads to
    if path.to_string_lossy().trim_end_matches('/').ends_with("/.") {
        return Ok(());
    }

    let mut dst = PathBuf::from(".");
    for component in path.components() {
        match component {
            Component::Normal(part) => dst.push(part),
            // `unpack_in` refuses this member
            Component::ParentDir => return Ok(()),
            _ => {}
        }
    }
    let (Ok(metadata), Some(parent)) = (fs::symlink_metadata(&dst), dst.parent()) else {
        return Ok(());
    };
    // `unpack_in` also refuses a member whose parent is a symlink that leads out
    // of the target directory
    if !metadata.is_symlink() || !fs::canonicalize(parent)?.starts_with(fs::canonicalize(".")?) {
        return Ok(());
    }

    // On Windows only `remove_dir` removes a symlink to a directory
    fs::remove_file(&dst).or_else(|e| fs::remove_dir(&dst).map_err(|_| e))?;
    // The member itself may only be unpacked at the end
    fs::create_dir(&dst)
}

/// Unpacks one entry into the current directory. Returns true when the entry
/// was refused, which has already been reported.
fn unpack_entry<R: Read>(
    entry: &mut Entry<R>,
    path: PathBuf,
    out: &mut impl Write,
) -> UResult<bool> {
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
