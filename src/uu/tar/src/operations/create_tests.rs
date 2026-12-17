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

/// Without a colon, only digits are an ID: "+0" is a name, as in GNU tar.
#[test]
#[cfg(unix)]
fn test_owner_and_group_plus_sign_is_a_name_not_an_id() {
    for value in ["+0", "+1", "+5"] {
        let expected = Identity {
            name: Some(value.to_string()),
            id: None,
        };
        assert_eq!(parse_owner([value]).unwrap(), expected, "--owner={value}");
        assert_eq!(parse_group([value]).unwrap(), expected, "--group={value}");
    }
    // A name that a user has is looked up: "root" is uid 0.
    assert_eq!(
        parse_owner(["root"]).unwrap(),
        Identity {
            name: Some("root".to_string()),
            id: Some(0),
        }
    );
}

/// The name and ID each `--owner` value gives; `None` keeps the file's own.
#[test]
fn test_owner_values_give_name_and_id() {
    let some = |name: &str, id| Identity {
        name: Some(name.to_string()),
        id,
    };
    for (values, expected) in [
        (&["nosuchuser:7"][..], some("nosuchuser", Some(7))),
        (&["root: +7"], some("root", Some(7))),
        // A later ID-only value keeps the earlier name.
        (&["nosuchuser:7", ":5"], some("nosuchuser", Some(5))),
        (&["nosuchuser:7", "other:5"], some("other", Some(5))),
        (&["nosuchuser_zz"], some("nosuchuser_zz", None)),
        (&["-1"], some("-1", None)),
        (&[""], some("", None)),
    ] {
        assert_eq!(
            parse_owner(values.iter().copied()).unwrap(),
            expected,
            "{values:?}"
        );
    }
}
