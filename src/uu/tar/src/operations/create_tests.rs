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
            ("dir/sub".to_string(), 0o4750),
        ]
    );
}

#[test]
fn test_parse_owner() {
    for (values, name, id) in [
        (&["nosuchuser:7"][..], "nosuchuser", Some(7)),
        (&["root: +7"], "root", Some(7)),
        (&["nosuchuser:7", ":5"], "nosuchuser", Some(5)),
        (&["nosuchuser:7", "5"], "nosuchuser", Some(5)),
        (&["nosuchuser:7", "other:5"], "other", Some(5)),
        (&["nosuchuser:7", "nosuchuser"], "nosuchuser", None),
        (&["3000000007"], "", Some(3_000_000_007)),
        (&["nosuchuser:4294967295"], "nosuchuser", None),
        (&["+5"], "+5", None),
        (&["5x"], "5x", None),
        (&["-1"], "-1", None),
        (&[""], "", None),
        #[cfg(unix)]
        (&["root"], "root", Some(0)),
        #[cfg(unix)]
        (&["0"], "root", Some(0)),
        #[cfg(unix)]
        (&[":3000000007", "0"], "root", Some(0)),
    ] {
        let values: Vec<_> = values.iter().map(ToString::to_string).collect();
        let expected = Identity {
            name: Some(name.to_string()),
            id,
        };
        assert_eq!(parse_owner(values.iter()).unwrap(), expected, "{values:?}");
    }
    assert_eq!(parse_owner([].iter()).unwrap(), Identity::default());
}

#[test]
fn test_parse_owner_invalid_id() {
    for (value, invalid) in [
        ("root:abc", "abc"),
        ("root:4294967296", "4294967296"),
        ("4294967296", "4294967296"),
        ("root:5x", "5x"),
        ("root:-1", "-1"),
        ("root:+", "+"),
        ("a:b:7", "b:7"),
        ("root:", ""),
        (":", ""),
    ] {
        let error = parse_owner([value.to_string()].iter()).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("{invalid}: Invalid owner or group ID")
        );
    }
}
