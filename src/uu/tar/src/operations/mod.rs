// This file is part of the uutils tar package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

use std::fmt::Display;
use std::io::{self, Read, Write};
#[cfg(test)]
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::{Mutex, MutexGuard, OnceLock};
use tar::Entry;

pub mod create;
pub mod extract;
pub mod list;

/// The warning GNU tar gives when it strips a leading prefix (`/`, `../`)
/// from a member name.
pub(crate) fn warn_removed_prefix(prefix: impl Display) -> io::Result<()> {
    writeln!(
        io::stderr(),
        "tar: Removing leading `{prefix}' from member names"
    )
}

/// The warning GNU tar gives when it strips a leading prefix (`/`, `../`)
/// from a hard-link target.
#[cfg(unix)]
pub(crate) fn warn_removed_link_prefix(prefix: impl Display) -> io::Result<()> {
    writeln!(
        io::stderr(),
        "tar: Removing leading `{prefix}' from hard link targets"
    )
}

/// Whether the member is a directory in an incremental backup of GNU tar (`-g`).
/// tar-rs doesn't know their type `D`. It makes a directory only if the name ends
/// with a slash and the header isn't ustar, which is what GNU tar always writes.
pub(crate) fn is_dump_dir<R: Read>(entry: &Entry<R>) -> bool {
    entry.header().entry_type().as_byte() == b'D'
        && entry.header().as_ustar().is_none()
        && entry.path_bytes().ends_with(b"/")
}

#[cfg(test)]
pub(crate) fn test_cwd_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

#[cfg(test)]
pub(crate) struct TestDirGuard {
    old_dir: PathBuf,
    _guard: MutexGuard<'static, ()>,
}

#[cfg(test)]
impl TestDirGuard {
    pub(crate) fn enter(path: &Path) -> Self {
        let guard = test_cwd_lock().lock().unwrap();
        let old_dir = std::env::current_dir().unwrap();
        std::env::set_current_dir(path).unwrap();
        Self {
            old_dir,
            _guard: guard,
        }
    }
}

#[cfg(test)]
impl Drop for TestDirGuard {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.old_dir);
    }
}
