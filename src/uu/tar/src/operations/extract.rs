// This file is part of the uutils tar package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

use crate::compression::open_archive_reader;
use crate::errors::{finish_after_previous_errors, io_error_message, report_recoverable, TarError};
use crate::CompressionMode;
use std::collections::{HashSet, VecDeque};
use std::ffi::OsString;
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
/// was refused or could not be extracted due to a recoverable filesystem error,
/// which has already been reported.
fn unpack_entry<R: Read>(
    entry: &mut Entry<R>,
    path: PathBuf,
    out: &mut impl Write,
) -> UResult<bool> {
    // `unpack_in` skips, and returns false for, a member whose name contains
    // a `..` component, as it would escape the target directory.
    match entry.unpack_in(".") {
        Ok(true) => Ok(false),
        Ok(false) => {
            out.flush().map_err(TarError::Io)?;
            report_recoverable(&TarError::MemberNameContainsDotDot { path })?;
            Ok(true)
        }
        Err(err) => {
            if let Some(failure) = classify_parent_failure(&path, &err) {
                out.flush().map_err(TarError::Io)?;
                report_extraction_failure(entry, &path, &failure)?;
                return Ok(true);
            }
            Err(TarError::CannotExtract { path, source: err }.into())
        }
    }
}

struct ExtractionFailure {
    mkdir_failure: Option<(PathBuf, String)>,
    member_reason: String,
}

fn strip_leading_root(path: &Path) -> PathBuf {
    path.components()
        .skip_while(|c| matches!(c, Component::RootDir | Component::Prefix(_)))
        .collect()
}

/// Diagnoses parent-path failures (dangling/escaping/looping symlinks,
/// non-directory ancestors, or unwritable parents) so GNU-compatible
/// recoverable diagnostics can be emitted and extraction can continue.
fn classify_parent_failure(raw_path: &Path, err: &io::Error) -> Option<ExtractionFailure> {
    let display_path = strip_leading_root(raw_path);
    let parent = display_path.parent()?;
    if parent.as_os_str().is_empty() || parent == Path::new(".") {
        return None;
    }

    let mut cursor = parent;
    let mut missing_descendant: Option<&Path> = None;
    let (existing, sym_meta) = loop {
        if cursor.as_os_str().is_empty() || cursor == Path::new(".") {
            return None;
        }
        if let Ok(meta) = fs::symlink_metadata(cursor) {
            break (cursor, meta);
        }
        missing_descendant = Some(cursor);
        cursor = cursor.parent()?;
    };

    if sym_meta.file_type().is_symlink() {
        return classify_symlink_ancestor(existing, missing_descendant, err);
    }

    if !sym_meta.is_dir() {
        return Some(ExtractionFailure {
            mkdir_failure: None,
            member_reason: "Not a directory".to_string(),
        });
    }

    if err.kind() == io::ErrorKind::PermissionDenied {
        return Some(permission_denied_failure(missing_descendant));
    }

    None
}

fn classify_symlink_ancestor(
    existing: &Path,
    missing_descendant: Option<&Path>,
    err: &io::Error,
) -> Option<ExtractionFailure> {
    match fs::metadata(existing) {
        Err(meta_err) if meta_err.kind() == io::ErrorKind::NotFound => {
            if symlink_escapes_root(existing) {
                return Some(ExtractionFailure {
                    mkdir_failure: None,
                    member_reason: "Invalid cross-device link".to_string(),
                });
            }
            let mkdir_failure = match missing_descendant {
                Some(missing) => (
                    missing.to_path_buf(),
                    "No such file or directory".to_string(),
                ),
                None => (existing.to_path_buf(), "File exists".to_string()),
            };
            Some(ExtractionFailure {
                mkdir_failure: Some(mkdir_failure),
                member_reason: "No such file or directory".to_string(),
            })
        }
        Err(meta_err) => Some(ExtractionFailure {
            mkdir_failure: None,
            member_reason: io_error_message(&meta_err),
        }),
        Ok(target_meta) if !target_meta.is_dir() => Some(ExtractionFailure {
            mkdir_failure: None,
            member_reason: "Not a directory".to_string(),
        }),
        Ok(_) if !existing_inside_cwd(existing) => Some(ExtractionFailure {
            mkdir_failure: None,
            member_reason: "Invalid cross-device link".to_string(),
        }),
        Ok(_) if err.kind() == io::ErrorKind::PermissionDenied => {
            Some(permission_denied_failure(missing_descendant))
        }
        Ok(_) => None,
    }
}

fn permission_denied_failure(missing_descendant: Option<&Path>) -> ExtractionFailure {
    match missing_descendant {
        Some(missing) => ExtractionFailure {
            mkdir_failure: Some((missing.to_path_buf(), "Permission denied".to_string())),
            member_reason: "No such file or directory".to_string(),
        },
        None => ExtractionFailure {
            mkdir_failure: None,
            member_reason: "Permission denied".to_string(),
        },
    }
}

fn existing_inside_cwd(path: &Path) -> bool {
    let Ok(canon_cwd) = fs::canonicalize(".") else {
        return true;
    };
    let Ok(canon_path) = fs::canonicalize(path) else {
        return false;
    };
    canon_path.starts_with(&canon_cwd)
}

/// Returns `true` if resolving the symlink chain at `path` leaves the current
/// working directory via an absolute target or `..` ascending above `.`.
fn symlink_escapes_root(path: &Path) -> bool {
    let mut pending: VecDeque<OsString> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(part) => Some(part.to_os_string()),
            _ => None,
        })
        .collect();
    let mut resolved: Vec<OsString> = Vec::new();
    let mut hops = 0usize;

    while let Some(part) = pending.pop_front() {
        resolved.push(part);
        let candidate: PathBuf = resolved.iter().collect();
        if fs::symlink_metadata(&candidate).is_ok_and(|m| m.file_type().is_symlink()) {
            hops += 1;
            if hops > 40 {
                return false;
            }
            let Ok(target) = fs::read_link(&candidate) else {
                return false;
            };
            resolved.pop();
            let mut target_parts = Vec::new();
            for comp in target.components() {
                match comp {
                    Component::Prefix(_) | Component::RootDir => return true,
                    Component::CurDir => {}
                    Component::ParentDir => {
                        if target_parts.pop().is_none() && resolved.pop().is_none() {
                            return true;
                        }
                    }
                    Component::Normal(p) => target_parts.push(p.to_os_string()),
                }
            }
            for p in target_parts.into_iter().rev() {
                pending.push_front(p);
            }
        }
    }
    false
}

fn report_extraction_failure<R: Read>(
    entry: &Entry<R>,
    raw_path: &Path,
    failure: &ExtractionFailure,
) -> Result<(), TarError> {
    if let Some((dir, reason)) = &failure.mkdir_failure {
        report_recoverable(&TarError::CannotMkdir {
            path: dir.clone(),
            reason: reason.clone(),
        })?;
    }
    let display_path = strip_leading_root(raw_path);
    let entry_type = entry.header().entry_type();
    let member_err = if entry_type == EntryType::Directory || super::is_dump_dir(entry) {
        TarError::CannotMkdir {
            path: display_path,
            reason: failure.member_reason.clone(),
        }
    } else if entry_type == EntryType::Symlink {
        let target = entry
            .link_name()
            .ok()
            .flatten()
            .map_or_else(PathBuf::new, std::borrow::Cow::into_owned);
        TarError::CannotCreateSymlink {
            path: display_path,
            target,
            reason: failure.member_reason.clone(),
        }
    } else if entry_type == EntryType::Link {
        let target = entry
            .link_name()
            .ok()
            .flatten()
            .map_or_else(PathBuf::new, std::borrow::Cow::into_owned);
        TarError::CannotCreateHardLink {
            path: display_path,
            target,
            reason: failure.member_reason.clone(),
        }
    } else {
        TarError::CannotOpen {
            path: display_path,
            reason: failure.member_reason.clone(),
        }
    };
    report_recoverable(&member_err)
}

#[cfg(test)]
#[path = "extract_tests.rs"]
mod tests;
