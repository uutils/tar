// This file is part of the uutils tar package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

use crate::compression::open_archive_reader;
use crate::errors::{finish_after_previous_errors, report_recoverable, TarError};
use crate::CompressionMode;
use std::collections::HashSet;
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
/// was refused or didn't get its owner, which has already been reported.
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
        return Ok(true);
    }
    #[cfg(unix)]
    if let Err(source) = restore_owner(entry, &path) {
        out.flush().map_err(TarError::Io)?;
        report_recoverable(&TarError::CannotChangeOwnership { path, source })?;
        return Ok(true);
    }
    Ok(false)
}

/// Like GNU tar run by root, gives an extracted member the owner and group of the
/// archive, but by number only. tar-rs can do that too, but then it fails on
/// members without a number, such as those of npm packages.
#[cfg(unix)]
fn restore_owner<R: Read>(entry: &Entry<R>, path: &Path) -> io::Result<()> {
    let header = entry.header();
    if uucore::process::geteuid() != 0
        || matches!(
            header.entry_type(),
            // The owner came with the first name of the file
            EntryType::Link
                // Not files, `git archive` writes a global header
                | EntryType::XGlobalHeader
                | EntryType::XHeader
                | EntryType::GNULongName
                | EntryType::GNULongLink
        )
    {
        return Ok(());
    }
    let id = |field: &[u8], id: io::Result<u64>| {
        if field.iter().all(|&b| b == 0 || b == b' ') {
            return Ok(None);
        }
        id.ok()
            .and_then(|id| u32::try_from(id).ok())
            // -1 for lchown, which keeps the current owner
            .filter(|&id| id != u32::MAX)
            .map(Some)
            .ok_or_else(|| io::Error::other(TarError::InvalidOwner))
    };
    let fields = header.as_old();
    let uid = id(&fields.uid, header.uid())?;
    let gid = id(&fields.gid, header.gid())?;
    // Where `unpack_in` put the member
    let target: PathBuf = std::iter::once(Component::CurDir)
        .chain(
            path.components()
                .filter(|c| matches!(c, Component::Normal(_))),
        )
        .collect();
    std::os::unix::fs::lchown(target, uid, gid)
}

#[cfg(test)]
#[path = "extract_tests.rs"]
mod tests;
