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

impl Default for ExtractOptions<'_> {
    fn default() -> Self {
        Self {
            verbose: false,
            compression: CompressionMode::None,
            one_top_level: None,
        }
    }
}

/// Extract files from a tar archive.
///
/// # Errors
///
/// Returns an error if:
/// - The archive file cannot be opened
/// - The archive format is invalid
/// - Files cannot be extracted due to I/O or permission errors
pub fn extract_archive(input: impl Read, options: &ExtractOptions<'_>) -> UResult<()> {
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
            directories.push((sort_key, dest, rel_path, path, entry));
            continue;
        }
        refused_member |= unpack_entry(
            &mut entry,
            &rel_path,
            path,
            dest,
            options.one_top_level,
            &mut created_top_dir,
            &mut out,
        )?;
    }

    // Children before parents, so a read-only parent is restored last
    directories.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, dest, rel_path, path, mut entry) in directories {
        refused_member |= unpack_entry(
            &mut entry,
            &rel_path,
            path,
            dest,
            options.one_top_level,
            &mut created_top_dir,
            &mut out,
        )?;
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

/// Checks that `target` does not traverse any symbolic link component.
/// For relative paths every existing component prefix is checked; for absolute
/// paths only the final normalized path itself is checked so system symlinks
/// such as `/var -> /private/var` on macOS remain allowed.
fn reject_symlink_path(target: &Path, err_path: &Path) -> Result<(), TarError> {
    if target.is_absolute() {
        let normalized: PathBuf = target.components().collect();
        return reject_symlink_entry(&normalized, err_path);
    }
    let mut prefix = PathBuf::new();
    for component in target.components() {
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

fn reject_symlink_entry(path: &Path, err_path: &Path) -> Result<(), TarError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(TarError::CannotExtract {
            path: err_path.to_path_buf(),
            source: io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("destination '{}' is a symbolic link", path.display()),
            ),
        }),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(TarError::CannotExtract {
            path: err_path.to_path_buf(),
            source,
        }),
    }
}

/// Ensures `dest` (when `--one-top-level=DIR` is active) exists and does not
/// point through a symbolic link (whether pre-existing or created by an earlier
/// member in the archive).
fn ensure_safe_top_dir(
    dest: &Path,
    path: &Path,
    created_top_dir: &mut bool,
) -> Result<(), TarError> {
    if dest == Path::new(".") {
        return Ok(());
    }
    let full_err_path = dest.join(path);
    reject_symlink_path(dest, &full_err_path)?;
    if !*created_top_dir {
        fs::create_dir_all(dest).map_err(|source| TarError::CannotExtract {
            path: full_err_path,
            source,
        })?;
        *created_top_dir = true;
    }
    Ok(())
}

/// Handles a hard link whose member path and link target map to different base
/// directories under `--one-top-level` (for example `foo/a` and `b -> foo/a`
/// under `--one-top-level=foo`). Returns `Ok(true)` if handled, or `Ok(false)`
/// to fall back to `entry.unpack_in(dest)`.
fn try_unpack_mixed_hard_link<R: Read>(
    entry: &Entry<R>,
    rel_path: &Path,
    path: &Path,
    dest: &Path,
    one_top_level: Option<&Path>,
    created_top_dir: &mut bool,
) -> Result<bool, TarError> {
    let Some(top_dir) = one_top_level else {
        return Ok(false);
    };
    if entry.header().entry_type() != EntryType::Link {
        return Ok(false);
    }
    let Some(link_name) = entry.link_name().map_err(TarError::CannotReadEntryPath)? else {
        return Ok(false);
    };
    if link_name.components().any(|c| c == Component::ParentDir) {
        return Ok(false);
    }

    let link_rel = strip_leading_root_and_curdir(&link_name);
    let src_base = extraction_dest(&link_rel, Some(top_dir));
    if src_base == dest || rel_path.as_os_str().is_empty() || link_rel.as_os_str().is_empty() {
        return Ok(false);
    }

    ensure_safe_top_dir(dest, path, created_top_dir)?;
    ensure_safe_top_dir(src_base, &link_rel, created_top_dir)?;

    let dst = dest.join(rel_path);
    let src = src_base.join(&link_rel);
    if let Some(parent) = dst.parent() {
        reject_symlink_path(parent, path)?;
        fs::create_dir_all(parent).map_err(|source| TarError::CannotExtract {
            path: path.to_path_buf(),
            source,
        })?;
    }
    if let Some(parent) = src.parent() {
        reject_symlink_path(parent, path)?;
    }

    fs::hard_link(&src, &dst).map_err(|source| TarError::CannotExtract {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(true)
}

/// Unpacks one entry into `dest`. Returns true when the entry was refused,
/// which has already been reported.
fn unpack_entry<R: Read>(
    entry: &mut Entry<R>,
    rel_path: &Path,
    path: PathBuf,
    dest: &Path,
    one_top_level: Option<&Path>,
    created_top_dir: &mut bool,
    out: &mut impl Write,
) -> UResult<bool> {
    // Avoid creating the top-level directory for a member that will be refused
    // for containing `..`; `unpack_in` also returns false for such members.
    let refused = if path.components().any(|c| c == Component::ParentDir) {
        true
    } else if try_unpack_mixed_hard_link(
        entry,
        rel_path,
        &path,
        dest,
        one_top_level,
        created_top_dir,
    )? {
        false
    } else {
        ensure_safe_top_dir(dest, &path, created_top_dir)?;
        !entry.unpack_in(dest).map_err(|e| TarError::CannotExtract {
            path: path.clone(),
            source: e,
        })?
    };

    if refused {
        out.flush().map_err(TarError::Io)?;
        report_recoverable(&TarError::MemberNameContainsDotDot { path })?;
    }
    Ok(refused)
}

#[cfg(test)]
#[path = "extract_tests.rs"]
mod tests;
