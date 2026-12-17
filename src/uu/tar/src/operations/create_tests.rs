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

/// The mode field holds the permission and set-id bits, without the file type.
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

/// Which `--mode` arguments GNU tar accepts.
#[test]
#[cfg(unix)]
fn test_mode_change_refuses_what_gnu_tar_refuses() {
    for spec in [
        "",
        ",",
        "a+r,",
        ",a+r",
        "a+r,,g+r",
        " u+r",
        "u+r ,g+r",
        "u+ r",
        "0644 ",
        "064 4",
        "0644,u+x",
        "u+x,0644",
        "0644,0755",
        "644,",
        "u",
        "u*rw",
        "rw+x",
        "x",
        "u,g+r",
        "u+rwq",
        "u=rw+q",
        "10755",
        "u+r7",
        "0x1",
        "8",
        "0o644",
    ] {
        assert!(
            ModeChange::parse(spec, 0o022).is_none(),
            "{spec:?} should be refused"
        );
    }
}

#[test]
#[cfg(unix)]
fn test_mode_change_accepts_what_gnu_tar_accepts() {
    for spec in [
        "=",
        "+",
        "-",
        "+0100",
        "-4",
        "00750",
        "0000750",
        "7777",
        "4000",
        "01000",
        "+r+w",
        "u=rw+x",
        "ugoa+r",
        "a+s+t",
        "g+r,o+r",
        "u=rwx,go=rx",
        "0644",
    ] {
        assert!(
            ModeChange::parse(spec, 0o022).is_some(),
            "{spec:?} should be accepted"
        );
    }
}

/// A clause without `ugo` is masked by the umask, as in chmod.
#[test]
#[cfg(unix)]
fn test_mode_change_umask_masks_a_clause_without_who() {
    let with_umask = ModeChange::parse("+w", 0o022).unwrap();
    assert_eq!(with_umask.compute(0o444, false), Some(0o644));
    let no_umask = ModeChange::parse("+w", 0).unwrap();
    assert_eq!(no_umask.compute(0o444, false), Some(0o666));
    let explicit = ModeChange::parse("a+w", 0o022).unwrap();
    assert_eq!(explicit.compute(0o444, false), Some(0o666));
    let numeric = ModeChange::parse("+0070", 0o077).unwrap();
    assert_eq!(numeric.compute(0o444, false), Some(0o474));
}

/// `X` sees the bits set by the clauses before it.
#[test]
#[cfg(unix)]
fn test_mode_change_capital_x_depends_on_directory_and_current_bits() {
    let change = ModeChange::parse("a+X", 0).unwrap();
    assert_eq!(change.compute(0o600, false), Some(0o600));
    assert_eq!(change.compute(0o610, false), Some(0o711));
    assert_eq!(change.compute(0o600, true), Some(0o711));
    let chained = ModeChange::parse("u+x,go+X", 0).unwrap();
    assert_eq!(chained.compute(0o600, false), Some(0o711));
}

/// A directory keeps its set-id bits unless the numeric mode has five digits.
#[test]
#[cfg(unix)]
fn test_mode_change_set_id_bits_of_directories() {
    let numeric = ModeChange::parse("0750", 0).unwrap();
    assert_eq!(numeric.compute(0o4755, true), Some(0o4750));
    assert_eq!(numeric.compute(0o4755, false), Some(0o750));
    let five_digits = ModeChange::parse("00750", 0).unwrap();
    assert_eq!(five_digits.compute(0o4755, true), Some(0o750));
    let equals = ModeChange::parse("go=", 0).unwrap();
    assert_eq!(equals.compute(0o4750, true), Some(0o4700));
    assert_eq!(equals.compute(0o4750, false), Some(0o4700));
}

/// The mode from `--mode` has no file type bits.
#[test]
#[cfg(unix)]
fn test_create_archive_mode_field_has_no_type_bits_with_mode() {
    use std::os::unix::fs::PermissionsExt;

    let tempdir = tempdir().unwrap();
    let _guard = crate::operations::TestDirGuard::enter(tempdir.path());
    fs::create_dir("dir").unwrap();
    fs::set_permissions("dir", fs::Permissions::from_mode(0o750)).unwrap();

    let mut archive_bytes = Vec::new();
    create_archive(
        &mut archive_bytes,
        io::sink(),
        &[Path::new("dir")],
        &CreateOptions {
            mode: ModeChange::parse("go-w", 0o022),
            ..CreateOptions::default()
        },
    )
    .unwrap();

    let mut archive = Archive::new(archive_bytes.as_slice());
    let entry = archive.entries().unwrap().next().unwrap().unwrap();
    assert_eq!(entry.header().mode().unwrap(), 0o750);
}

/// A mode that cannot be computed is a TarError (built directly: `parse` refuses it).
#[test]
#[cfg(unix)]
fn test_mode_change_that_cannot_apply_is_tar_error() {
    let change = ModeChange {
        spec: "u*rw".to_string(),
        umask: 0,
    };
    let mut header = Header::new_gnu();
    header.set_mode(0o644);
    assert!(matches!(
        change.apply_to_header(&mut header, false),
        Err(TarError::InvalidMode { spec }) if spec == "u*rw"
    ));
}
