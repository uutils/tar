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

#[derive(Clone, Debug)]
pub struct ExtractOptions<'a> {
    pub verbose: bool,
    pub compression: CompressionMode,
    pub one_top_level: Option<&'a Path>,
}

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
    extract_archive_with_options(
        input,
        &ExtractOptions {
            verbose,
            compression,
            one_top_level: None,
        },
    )
}

/// Extract files from a tar archive with full extraction options.
pub fn extract_archive_with_options(input: impl Read, options: &ExtractOptions<'_>) -> UResult<()> {
    let reader = open_archive_reader(input, options.compression)?;
    let mut archive = Archive::new(reader);
    let mut out = BufWriter::new(io::stdout().lock());

    // Members that were refused are reported as they are met; like GNU tar, the
    // remaining members are still extracted and the exit status records the failure.
    let mut refused_member = false;

    // Like GNU tar, directories get their permissions after their contents
    // are extracted, or a read-only directory could not be filled.
    let mut directories = Vec::new();

    let mut warned_slashes = HashSet::new();
    let mut created_top_dir = false;

    // Iterate through entries for verbose output and error handling
    for entry_result in archive.entries().map_err(TarError::CannotReadEntries)? {
        let mut entry = entry_result.map_err(TarError::CannotReadEntry)?;

        // Get the path before unpacking (clone it so we can use it after borrowing entry mutably)
        let path = entry
            .path()
            .map_err(TarError::CannotReadEntryPath)?
            .to_path_buf();

        warn_leading_slashes(&path, &mut warned_slashes, &mut out)?;
        if options.verbose {
            writeln!(out, "{}", path.display()).map_err(TarError::Io)?;
        }

        let rel_path = strip_leading_root_and_curdir(&path);
        let dest = extraction_dest(&rel_path, options.one_top_level);

        // Directories with a `..` component are not deferred, so they are
        // refused in archive order
        if (entry.header().entry_type() == EntryType::Directory || super::is_dump_dir(&entry))
            && !path.components().any(|c| c == Component::ParentDir)
        {
            let sort_key = dest.join(&rel_path);
            directories.push((sort_key, dest, path, entry));
            continue;
        }
        refused_member |= unpack_entry(&mut entry, path, dest, &mut created_top_dir, &mut out)?;
    }

    // Children before parents, so a read-only parent is restored last
    directories.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, dest, path, mut entry) in directories {
        refused_member |= unpack_entry(&mut entry, path, dest, &mut created_top_dir, &mut out)?;
    }

    out.flush().map_err(TarError::Io)?;
    if refused_member {
        return finish_after_previous_errors();
    }
    Ok(())
}

/// Drops leading root, prefix, and `.` components from a member path so it can
/// be compared against `--one-top-level=DIR`.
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

/// Returns the root directory into which a member should be unpacked.
/// When `--one-top-level=DIR` is active, members that already reside inside
/// `DIR` unpack relative to `.` instead of being nested under `DIR/DIR`.
fn extraction_dest<'a>(rel_path: &Path, one_top_level: Option<&'a Path>) -> &'a Path {
    let Some(top_dir) = one_top_level else {
        return Path::new(".");
    };
    if !rel_path.as_os_str().is_empty() && rel_path.starts_with(top_dir) {
        Path::new(".")
    } else {
        top_dir
    }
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

/// Unpacks one entry into `dest`. Returns true when the entry was refused,
/// which has already been reported.
fn unpack_entry<R: Read>(
    entry: &mut Entry<R>,
    path: PathBuf,
    dest: &Path,
    created_top_dir: &mut bool,
    out: &mut impl Write,
) -> UResult<bool> {
    // Avoid creating the top-level directory for a member that will be refused
    // for containing `..`.
    if path.components().any(|c| c == Component::ParentDir) {
        out.flush().map_err(TarError::Io)?;
        report_recoverable(&TarError::MemberNameContainsDotDot { path })?;
        return Ok(true);
    }

    if dest != Path::new(".") && !*created_top_dir {
        fs::create_dir_all(dest).map_err(|e| TarError::CannotExtract {
            path: dest.join(&path),
            source: e,
        })?;
        *created_top_dir = true;
    }

    // `unpack_in` skips, and returns false for, a member whose name contains
    // a `..` component, as it would escape the target directory.
    let unpacked = entry.unpack_in(dest).map_err(|e| TarError::CannotExtract {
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
