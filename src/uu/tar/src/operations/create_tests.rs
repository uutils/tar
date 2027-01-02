// This file is part of the uutils tar package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

use super::*;
use std::io::{self, Write};
use tar::Archive;
use tempfile::{tempdir, TempDir};

struct FailFlushWriter;
impl Write for FailFlushWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Err(io::Error::other("flush failed"))
    }
}

#[test]
fn test_create_archive_flush_failed() {
    let dir = TempDir::new().unwrap();
    let file_path = dir.path().join("test.txt");
    fs::write(&file_path, "hello").unwrap();

    let output = FailFlushWriter;
    let status_output = io::sink();

    let res = create_archive(
        output,
        status_output,
        &[file_path.as_path()],
        &CreateOptions::default(),
    );
    assert!(res.is_err());
}

#[test]
fn test_create_archive_gzip_flush_failed() {
    let dir = TempDir::new().unwrap();
    let file_path = dir.path().join("test.txt");
    fs::write(&file_path, "hello").unwrap();

    let output = FailFlushWriter;
    let status_output = io::sink();

    let res = create_archive(
        output,
        status_output,
        &[file_path.as_path()],
        &CreateOptions {
            compression: CompressionMode::Gzip,
            ..CreateOptions::default()
        },
    );
    assert!(res.is_err());
}

#[test]
fn test_create_archive_with_zstd() {
    let tempdir = tempdir().unwrap();
    let _guard = crate::operations::TestDirGuard::enter(tempdir.path());
    fs::write("file.txt", "hello").unwrap();

    create_archive(
        fs::File::create("archive.tar.zst").unwrap(),
        io::sink(),
        &[Path::new("file.txt")],
        &CreateOptions {
            compression: CompressionMode::Zstd,
            ..CreateOptions::default()
        },
    )
    .unwrap();

    let decoder =
        zstd::stream::read::Decoder::new(fs::File::open("archive.tar.zst").unwrap()).unwrap();
    let mut archive = Archive::new(decoder);
    let mut entries = archive.entries().unwrap();
    let entry = entries.next().unwrap().unwrap();
    assert_eq!(entry.path().unwrap().to_str(), Some("file.txt"));
}

/// `tar -tvf` lists a GNU sparse entry like a regular one, so the type is read here.
#[test]
fn test_create_archive_sparse_file_is_regular_entry() {
    let tempdir = tempdir().unwrap();
    let _guard = crate::operations::TestDirGuard::enter(tempdir.path());
    let size = 1024 * 1024;
    fs::File::create("sparse").unwrap().set_len(size).unwrap();

    let mut archive_bytes = Vec::new();
    create_archive(
        &mut archive_bytes,
        io::sink(),
        &[Path::new("sparse")],
        &CreateOptions::default(),
    )
    .unwrap();

    let mut archive = Archive::new(archive_bytes.as_slice());
    let entries: Vec<_> = archive
        .entries()
        .unwrap()
        .map(|entry| {
            let header = entry.unwrap().header().clone();
            (header.entry_type(), header.size().unwrap())
        })
        .collect();
    assert_eq!(entries, [(tar::EntryType::Regular, size)]);
}

#[test]
#[cfg(unix)]
fn test_create_archive_header_mode_is_permission_bits_only() {
    use std::os::unix::fs::PermissionsExt;

    let tempdir = tempdir().unwrap();
    let _guard = crate::operations::TestDirGuard::enter(tempdir.path());
    fs::create_dir_all("dir/sub").unwrap();
    fs::write("dir/file", "a").unwrap();
    fs::set_permissions("dir/file", fs::Permissions::from_mode(0o640)).unwrap();
    fs::set_permissions("dir/sub", fs::Permissions::from_mode(0o4750)).unwrap();
    fs::set_permissions("dir", fs::Permissions::from_mode(0o750)).unwrap();

    let mut archive_bytes = Vec::new();
    create_archive(
        &mut archive_bytes,
        io::sink(),
        &[Path::new("dir")],
        &CreateOptions::default(),
    )
    .unwrap();

    let mut archive = Archive::new(archive_bytes.as_slice());
    let mut modes: Vec<_> = archive
        .entries()
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let name = entry.path().unwrap().to_string_lossy().into_owned();
            (name, entry.header().mode().unwrap())
        })
        .collect();
    modes.sort();
    assert_eq!(
        modes,
        [
            ("dir/".to_string(), 0o750),
            ("dir/file".to_string(), 0o640),
            ("dir/sub/".to_string(), 0o4750),
        ]
    );
}

/// GNU tar leaves the device fields of a non-device empty.
#[test]
#[cfg(unix)]
fn test_create_archive_device_fields_are_empty_for_entries_that_are_not_devices() {
    let tempdir = tempdir().unwrap();
    let _guard = crate::operations::TestDirGuard::enter(tempdir.path());
    fs::create_dir("dir").unwrap();
    fs::write("dir/file", "a").unwrap();
    std::os::unix::fs::symlink("file", "dir/link").unwrap();
    let mkfifo = std::process::Command::new("mkfifo")
        .arg("dir/fifo")
        .status();
    assert!(mkfifo.unwrap().success());

    let mut archive_bytes = Vec::new();
    create_archive(
        &mut archive_bytes,
        io::sink(),
        &[Path::new("dir")],
        &CreateOptions::default(),
    )
    .unwrap();

    let mut archive = Archive::new(archive_bytes.as_slice());
    let mut entries = 0;
    for entry in archive.entries().unwrap() {
        let entry = entry.unwrap();
        let name = entry.path().unwrap().into_owned();
        let gnu = entry.header().as_gnu().unwrap();
        assert_eq!(gnu.dev_major, [0; 8], "{name:?}");
        assert_eq!(gnu.dev_minor, [0; 8], "{name:?}");
        entries += 1;
    }
    assert_eq!(entries, 4);
}

#[test]
#[cfg(unix)]
fn test_create_archive_keeps_device_numbers() {
    use std::os::unix::fs::MetadataExt;
    use uucore::fs::{major, minor};

    let rdev = fs::metadata("/dev/null").unwrap().rdev() as _;

    let mut archive_bytes = Vec::new();
    create_archive(
        &mut archive_bytes,
        io::sink(),
        &[Path::new("/dev/null")],
        &CreateOptions::default(),
    )
    .unwrap();

    let mut archive = Archive::new(archive_bytes.as_slice());
    let entry = archive.entries().unwrap().next().unwrap().unwrap();
    let header = entry.header();
    assert!(header.entry_type().is_character_special());
    let (major, minor) = (major(rdev) as u32, minor(rdev) as u32);
    assert_eq!(header.device_major().unwrap(), Some(major));
    assert_eq!(header.device_minor().unwrap(), Some(minor));
}
