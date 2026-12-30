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
            let is_dir_entry = is_directory_entry(entry);
            if let Some(failure) = classify_extraction_failure(&path, is_dir_entry, &err) {
                out.flush().map_err(TarError::Io)?;
                report_extraction_failure(entry, &path, failure)?;
                return Ok(true);
            }
            Err(TarError::CannotExtract { path, source: err }.into())
        }
    }
}

struct ExtractionFailure {
    mkdir_failure: Option<(PathBuf, io::Error)>,
    member_error: io::Error,
}

fn is_directory_entry<R: Read>(entry: &Entry<R>) -> bool {
    entry.header().entry_type() == EntryType::Directory || super::is_dump_dir(entry)
}

fn strip_leading_root(path: &Path) -> PathBuf {
    path.components()
        .skip_while(|c| matches!(c, Component::RootDir | Component::Prefix(_)))
        .collect()
}

/// Unwraps nested `tar::TarError` wrappers to recover the innermost OS
/// `io::Error` (preserving raw errno on Unix, e.g. `EACCES` vs `EPERM`).
fn root_io_error(err: &io::Error) -> io::Error {
    let mut cur: &(dyn std::error::Error + 'static) = err;
    let mut deepest: Option<&io::Error> = Some(err);
    while let Some(source) = cur.source() {
        if let Some(io_err) = source.downcast_ref::<io::Error>() {
            deepest = Some(io_err);
        }
        cur = source;
    }
    let io_err = deepest.unwrap_or(err);
    if let Some(code) = io_err.raw_os_error() {
        io::Error::from_raw_os_error(code)
    } else {
        io::Error::new(io_err.kind(), io_err.to_string())
    }
}

/// Diagnoses recoverable filesystem failures (dangling/escaping/looping
/// symlinks, non-directory ancestors, conflicting directory targets, or
/// unwritable parents) so extraction can report them and continue.
fn classify_extraction_failure(
    raw_path: &Path,
    is_dir_entry: bool,
    err: &io::Error,
) -> Option<ExtractionFailure> {
    let display_path = strip_leading_root(raw_path);
    let parent = display_path.parent();
    let Some(parent) = parent.filter(|p| !p.as_os_str().is_empty() && *p != Path::new(".")) else {
        return classify_top_level_failure(&display_path, is_dir_entry, err);
    };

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
        return classify_symlink_ancestor(&display_path, existing, missing_descendant, err);
    }

    if !sym_meta.is_dir() {
        let member_error = fs::symlink_metadata(&display_path)
            .err()
            .unwrap_or_else(|| root_io_error(err));
        return Some(ExtractionFailure {
            mkdir_failure: None,
            member_error,
        });
    }

    if !existing_inside_cwd(existing) {
        return Some(ExtractionFailure {
            mkdir_failure: None,
            member_error: io::Error::new(err.kind(), err.to_string()),
        });
    }

    if err.kind() == io::ErrorKind::PermissionDenied {
        return Some(permission_denied_failure(
            &display_path,
            missing_descendant,
            err,
        ));
    }

    None
}

fn classify_top_level_failure(
    display_path: &Path,
    is_dir_entry: bool,
    err: &io::Error,
) -> Option<ExtractionFailure> {
    if is_dir_entry
        && err.kind() == io::ErrorKind::AlreadyExists
        && fs::symlink_metadata(display_path).is_ok()
    {
        let member_error = fs::create_dir(display_path)
            .err()
            .unwrap_or_else(|| root_io_error(err));
        return Some(ExtractionFailure {
            mkdir_failure: None,
            member_error,
        });
    }
    if err.kind() == io::ErrorKind::PermissionDenied {
        return Some(ExtractionFailure {
            mkdir_failure: None,
            member_error: root_io_error(err),
        });
    }
    None
}

fn classify_symlink_ancestor(
    display_path: &Path,
    existing: &Path,
    missing_descendant: Option<&Path>,
    err: &io::Error,
) -> Option<ExtractionFailure> {
    match fs::metadata(existing) {
        Err(meta_err) if meta_err.kind() == io::ErrorKind::NotFound => {
            let target_dir = missing_descendant.unwrap_or(existing);
            let mkdir_err = fs::create_dir(target_dir)
                .err()
                .unwrap_or_else(|| root_io_error(err));
            Some(ExtractionFailure {
                mkdir_failure: Some((target_dir.to_path_buf(), mkdir_err)),
                member_error: meta_err,
            })
        }
        Err(meta_err) => Some(ExtractionFailure {
            mkdir_failure: None,
            member_error: meta_err,
        }),
        Ok(target_meta) if !target_meta.is_dir() => {
            let member_error = fs::symlink_metadata(display_path)
                .err()
                .unwrap_or_else(|| root_io_error(err));
            Some(ExtractionFailure {
                mkdir_failure: None,
                member_error,
            })
        }
        Ok(_) if !existing_inside_cwd(existing) => Some(ExtractionFailure {
            mkdir_failure: None,
            member_error: io::Error::new(err.kind(), err.to_string()),
        }),
        Ok(_) if err.kind() == io::ErrorKind::PermissionDenied => Some(permission_denied_failure(
            display_path,
            missing_descendant,
            err,
        )),
        Ok(_) => None,
    }
}

fn permission_denied_failure(
    display_path: &Path,
    missing_descendant: Option<&Path>,
    err: &io::Error,
) -> ExtractionFailure {
    match missing_descendant {
        Some(missing) => {
            let member_error = fs::symlink_metadata(display_path)
                .err()
                .unwrap_or_else(|| root_io_error(err));
            ExtractionFailure {
                mkdir_failure: Some((missing.to_path_buf(), root_io_error(err))),
                member_error,
            }
        }
        None => ExtractionFailure {
            mkdir_failure: None,
            member_error: root_io_error(err),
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

fn entry_link_target<R: Read>(entry: &Entry<R>) -> PathBuf {
    entry
        .link_name()
        .ok()
        .flatten()
        .map_or_else(PathBuf::new, std::borrow::Cow::into_owned)
}

fn report_extraction_failure<R: Read>(
    entry: &Entry<R>,
    raw_path: &Path,
    failure: ExtractionFailure,
) -> Result<(), TarError> {
    if let Some((dir, source)) = failure.mkdir_failure {
        report_recoverable(&TarError::CannotMkdir { path: dir, source })?;
    }
    let display_path = strip_leading_root(raw_path);
    let entry_type = entry.header().entry_type();
    let member_err = if is_directory_entry(entry) {
        TarError::CannotMkdir {
            path: display_path,
            source: failure.member_error,
        }
    } else if entry_type == EntryType::Symlink {
        TarError::CannotCreateSymlink {
            path: display_path,
            target: entry_link_target(entry),
            source: failure.member_error,
        }
    } else if entry_type == EntryType::Link {
        TarError::CannotCreateHardLink {
            path: display_path,
            target: entry_link_target(entry),
            source: failure.member_error,
        }
    } else {
        TarError::CannotOpen {
            path: display_path,
            source: failure.member_error,
        }
    };
    report_recoverable(&member_err)
}

#[cfg(test)]
#[path = "extract_tests.rs"]
mod tests;
