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

/// Unpacks one entry into the current directory. Returns true when the entry
/// was refused, which has already been reported.
fn unpack_entry<R: Read>(
    entry: &mut Entry<R>,
    path: PathBuf,
    out: &mut impl Write,
) -> UResult<bool> {
    let already_linked = prepare_hard_link(entry, &path).map_err(|e| TarError::CannotExtract {
        path: path.clone(),
        source: e,
    })?;
    if already_linked {
        return Ok(false);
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

/// tar-rs fails a hard link whose destination already exists. Like GNU tar,
/// accept a link that names its own target, as in an archive made with
/// `tar -cf x.tar a a`, and replace any other existing non-directory.
/// Returns true when the link is already in place.
fn prepare_hard_link<R: Read>(entry: &Entry<R>, path: &Path) -> io::Result<bool> {
    if entry.header().entry_type() != EntryType::Link {
        return Ok(false);
    }
    let Some(target) = entry.link_name()? else {
        return Ok(false);
    };
    if target.has_root() {
        return Ok(false);
    }
    let (Some(dest), Some(target)) = (member_path(path), member_path(&target)) else {
        return Ok(false);
    };
    let Ok(metadata) = fs::symlink_metadata(&dest) else {
        return Ok(false);
    };
    // A symlink extracted earlier may lead out of the target directory; leave
    // such a member to `unpack_in`, which refuses it.
    if !parent_is_inside_cwd(&dest)? {
        return Ok(false);
    }
    if dest == target {
        return Ok(true);
    }
    // When the link is going to fail anyway, keep the existing file.
    if !metadata.is_dir() && can_be_linked_to(&target) {
        fs::remove_file(&dest)?;
    }
    Ok(false)
}

/// Whether a hard link to `target` can be made: directories cannot be linked
/// to, and tar-rs refuses a target that is missing or that resolves to a path
/// outside of the target directory.
fn can_be_linked_to(target: &Path) -> bool {
    fs::symlink_metadata(target).is_ok_and(|metadata| !metadata.is_dir())
        && is_inside_cwd(target).unwrap_or(false)
}

fn parent_is_inside_cwd(path: &Path) -> io::Result<bool> {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => is_inside_cwd(parent),
        _ => Ok(true),
    }
}

fn is_inside_cwd(path: &Path) -> io::Result<bool> {
    Ok(fs::canonicalize(path)?.starts_with(fs::canonicalize(".")?))
}

/// The relative path `unpack_in` uses for a member name, or `None` for a name
/// it refuses or that names no file.
fn member_path(path: &Path) -> Option<PathBuf> {
    let mut relative = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => relative.push(part),
            Component::ParentDir => return None,
            Component::RootDir | Component::Prefix(_) | Component::CurDir => {}
        }
    }
    (!relative.as_os_str().is_empty()).then_some(relative)
}

#[cfg(test)]
#[path = "extract_tests.rs"]
mod tests;
