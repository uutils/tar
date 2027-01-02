// This file is part of the uutils tar package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

use crate::errors::{report_recoverable, TarError};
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

/// Size of a single tar archive block in bytes.
const BLOCK_SIZE: usize = 512;

/// Reader with the first 512-byte archive block chained back in front of `R`.
pub(crate) type PrefixedReader<R> = io::Chain<io::Cursor<[u8; BLOCK_SIZE]>, R>;

/// Reads the first 512-byte block of an archive and chains it back in front of
/// `reader`. If EOF is reached before a full block, reports GNU tar's
/// `"This does not look like a tar archive"` message and returns `Ok(None)` so
/// the caller can finish with `finish_after_previous_errors`.
pub(crate) fn read_first_block<R: Read>(
    mut reader: R,
) -> Result<Option<PrefixedReader<R>>, TarError> {
    let mut block = [0u8; BLOCK_SIZE];
    let mut read = 0;
    while read < BLOCK_SIZE {
        match reader.read(&mut block[read..]) {
            Ok(0) => {
                report_recoverable(&TarError::NotATarArchive)?;
                return Ok(None);
            }
            Ok(n) => read += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(TarError::CannotReadEntry(e)),
        }
    }
    Ok(Some(io::Cursor::new(block).chain(reader)))
}

/// The warning GNU tar gives when it strips a leading prefix (`/`, `../`)
/// from a member name.
pub(crate) fn warn_removed_prefix(prefix: impl Display) -> io::Result<()> {
    writeln!(
        io::stderr(),
        "tar: Removing leading `{prefix}' from member names"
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

#[cfg(test)]
mod tests {
    use super::*;

    struct ChunkedReader<R> {
        inner: R,
        chunk: usize,
        interrupt_once: bool,
    }

    impl<R: Read> Read for ChunkedReader<R> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.interrupt_once {
                self.interrupt_once = false;
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            let len = buf.len().min(self.chunk);
            self.inner.read(&mut buf[..len])
        }
    }

    struct FailingReader;

    impl Read for FailingReader {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("read failed"))
        }
    }

    #[test]
    fn read_first_block_reconstructs_stream_after_short_and_interrupted_reads() {
        let mut data = vec![b'a'; BLOCK_SIZE];
        data.extend_from_slice(b"tail");

        let reader = ChunkedReader {
            inner: io::Cursor::new(data.clone()),
            chunk: 100,
            interrupt_once: true,
        };
        let mut chained = read_first_block(reader)
            .unwrap()
            .expect("full first block should succeed");

        let mut output = Vec::new();
        chained.read_to_end(&mut output).unwrap();
        assert_eq!(output, data);
    }

    #[test]
    fn read_first_block_returns_none_for_short_inputs() {
        for len in [0, 1, BLOCK_SIZE - 1] {
            let reader = io::Cursor::new(vec![0u8; len]);
            assert!(read_first_block(reader).unwrap().is_none());
        }
    }

    #[test]
    fn read_first_block_propagates_io_errors() {
        let err = read_first_block(FailingReader)
            .err()
            .expect("I/O error should be propagated");
        assert!(matches!(err, TarError::CannotReadEntry(_)));
    }
}
