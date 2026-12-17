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
            ("dir/sub/".to_string(), 0o4750),
        ]
    );
}

/// The device fields of a non-device are empty, as in GNU tar. -tvf doesn't show them.
#[test]
#[cfg(unix)]
fn test_create_archive_device_fields_are_empty_for_entries_that_are_not_devices() {
    let tempdir = tempdir().unwrap();
    let _guard = crate::operations::TestDirGuard::enter(tempdir.path());
    fs::create_dir("dir").unwrap();
    fs::write("dir/file", "a").unwrap();
    std::os::unix::fs::symlink("file", "dir/link").unwrap();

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
    assert_eq!(entries, 3);
}

/// With -P, an absolute Windows name keeps its drive or share.
#[test]
#[cfg(windows)]
fn test_archive_name_keeps_windows_prefix_with_allow_absolute() {
    assert_eq!(
        archive_name(Path::new(r"C:\dir\file"), false, true).unwrap(),
        b"C:/dir/file"
    );
    assert_eq!(
        archive_name(Path::new(r"C:\dir"), true, true).unwrap(),
        b"C:/dir/"
    );
    assert_eq!(
        archive_name(Path::new(r"\\server\share\file"), false, true).unwrap(),
        b"//server/share/file"
    );
    // A drive-relative name is not absolute, so -P does not apply to it.
    assert!(matches!(
        archive_name(Path::new(r"C:file"), false, true),
        Err(TarError::NameNotRelative { .. })
    ));
}

/// The Unix names `archive_name` builds.
#[test]
#[cfg(unix)]
fn test_archive_name_unix_forms() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let name = |path: &str, is_dir, allow_absolute| {
        archive_name(Path::new(path), is_dir, allow_absolute).unwrap()
    };
    assert_eq!(name(".", false, false), b".");
    assert_eq!(name(".", true, false), b"./");
    assert_eq!(name("./a", false, false), b"a");
    assert_eq!(name("./a/b", true, false), b"a/b/");
    assert_eq!(name("a//b/", true, false), b"a/b/");
    assert_eq!(name("/", true, true), b"/");
    assert_eq!(name("/abs/x", false, true), b"/abs/x");
    assert_eq!(name("/abs/x", false, false), b"abs/x");

    let raw = Path::new(OsStr::from_bytes(b"dir/\xff\xfe"));
    assert_eq!(archive_name(raw, false, false).unwrap(), b"dir/\xff\xfe");
}

// --format: header details that -tvf doesn't show. Expected values are GNU tar 1.35's.

/// Each header and its data in an archive of `names`, special entries included.
fn raw_entries(format: ArchiveFormat, names: &[&str]) -> Vec<(Header, Vec<u8>)> {
    use std::io::Read;

    let paths: Vec<&Path> = names.iter().map(Path::new).collect();
    let mut archive_bytes = Vec::new();
    create_archive(
        &mut archive_bytes,
        io::sink(),
        &paths,
        &CreateOptions {
            format,
            ..CreateOptions::default()
        },
    )
    .unwrap();
    let mut archive = Archive::new(archive_bytes.as_slice());
    let entries = archive.entries().unwrap().raw(true);
    entries
        .map(|entry| {
            let mut entry = entry.unwrap();
            let mut data = Vec::new();
            entry.read_to_end(&mut data).unwrap();
            (entry.header().clone(), data)
        })
        .collect()
}

/// A header field up to its first NUL.
fn field_str(field: &[u8]) -> &[u8] {
    &field[..field.iter().position(|&b| b == 0).unwrap_or(field.len())]
}

/// Creates a relative path of exactly `len` bytes.
fn create_long_path(len: usize) -> String {
    let unit = format!("{}/", "a".repeat(60));
    let mut path = unit.repeat(len / unit.len() + 1)[..len].to_string();
    if path.ends_with('/') {
        path.pop();
        path.push('z');
    }
    if let Some(parent) = Path::new(&path).parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(&path, "content").unwrap();
    path
}

/// Sets the mtime of `name` to `mtime` after the epoch.
fn set_mtime(name: &str, mtime: std::time::Duration) {
    fs::File::options()
        .write(true)
        .open(name)
        .unwrap()
        .set_modified(UNIX_EPOCH + mtime)
        .unwrap();
}

#[test]
fn test_format_magic_and_type_flag() {
    let tempdir = tempdir().unwrap();
    let _guard = crate::operations::TestDirGuard::enter(tempdir.path());
    fs::write("file.txt", "content").unwrap();
    // A sub-second mtime would make the posix format write an extended header.
    set_mtime("file.txt", std::time::Duration::from_secs(1_577_836_801));

    for format in [ArchiveFormat::Gnu, ArchiveFormat::OldGnu] {
        let entries = raw_entries(format, &["file.txt"]);
        let header = &entries[0].0;
        assert!(header.as_gnu().is_some(), "{format:?}");
        assert_eq!(header.as_old().linkflag, [b'0'], "{format:?}");
    }
    for format in [ArchiveFormat::Ustar, ArchiveFormat::Posix] {
        let entries = raw_entries(format, &["file.txt"]);
        let header = &entries[0].0;
        assert!(header.as_ustar().is_some(), "{format:?}");
        assert_eq!(header.as_old().linkflag, [b'0'], "{format:?}");
    }
    // Version 7 has no magic, and a NUL type flag for a regular file.
    let entries = raw_entries(ArchiveFormat::V7, &["file.txt"]);
    let header = &entries[0].0.as_old();
    assert_eq!(header.pad, [0; 255]);
    assert_eq!(header.linkflag, [0]);
}

#[test]
#[cfg(unix)]
fn test_format_mode_field() {
    use std::os::unix::fs::PermissionsExt;

    // oldgnu keeps the file type in the mode; gnu doesn't.
    let tempdir = tempdir().unwrap();
    let _guard = crate::operations::TestDirGuard::enter(tempdir.path());
    fs::write("file.txt", "content").unwrap();
    fs::create_dir("dir").unwrap();
    fs::set_permissions("file.txt", fs::Permissions::from_mode(0o644)).unwrap();
    fs::set_permissions("dir", fs::Permissions::from_mode(0o755)).unwrap();

    let modes = |format| -> Vec<u32> {
        raw_entries(format, &["file.txt", "dir"])
            .iter()
            .map(|(header, _)| header.mode().unwrap())
            .collect()
    };
    assert_eq!(modes(ArchiveFormat::Gnu), [0o644, 0o755]);
    assert_eq!(modes(ArchiveFormat::OldGnu), [0o100_644, 0o40755]);
}

#[test]
fn test_format_gnu_long_name_uses_long_name_entry() {
    let tempdir = tempdir().unwrap();
    let _guard = crate::operations::TestDirGuard::enter(tempdir.path());
    let name = create_long_path(120);

    // An 'L' entry holds the full name; the member keeps the first 100 bytes.
    let entries = raw_entries(ArchiveFormat::Gnu, &[&name]);
    assert_eq!(entries.len(), 2);
    let (long, data) = &entries[0];
    assert_eq!(field_str(&long.as_old().name), b"././@LongLink");
    assert_eq!(long.entry_type(), EntryType::GNULongName);
    assert_eq!(data, format!("{name}\0").as_bytes());
    assert_eq!(entries[1].0.as_old().name, name.as_bytes()[..100]);
}

#[test]
fn test_format_oldgnu_name_limit() {
    // oldgnu keeps a NUL after the name, so 100 bytes already need an 'L' entry.
    let tempdir = tempdir().unwrap();
    let _guard = crate::operations::TestDirGuard::enter(tempdir.path());
    let fits = create_long_path(99);
    let too_long = create_long_path(100);

    let entries = raw_entries(ArchiveFormat::OldGnu, &[&fits]);
    assert_eq!(entries.len(), 1);
    assert_eq!(field_str(&entries[0].0.as_old().name), fits.as_bytes());

    let entries = raw_entries(ArchiveFormat::OldGnu, &[&too_long]);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].0.entry_type(), EntryType::GNULongName);
    assert_eq!(entries[0].1, format!("{too_long}\0").as_bytes());
    let name_field = entries[1].0.as_old().name;
    assert_eq!(name_field[..99], too_long.as_bytes()[..99]);
    assert_eq!(name_field[99], 0);
}

#[test]
#[cfg(unix)]
fn test_format_gnu_long_link_uses_long_link_entry() {
    let tempdir = tempdir().unwrap();
    let _guard = crate::operations::TestDirGuard::enter(tempdir.path());
    let target = "t".repeat(150);
    std::os::unix::fs::symlink(&target, "link").unwrap();

    let entries = raw_entries(ArchiveFormat::Gnu, &["link"]);
    assert_eq!(entries.len(), 2);
    let (long, data) = &entries[0];
    assert_eq!(field_str(&long.as_old().name), b"././@LongLink");
    assert_eq!(long.entry_type(), EntryType::GNULongLink);
    assert_eq!(data, format!("{target}\0").as_bytes());
    let member = &entries[1].0;
    assert_eq!(member.entry_type(), EntryType::Symlink);
    assert_eq!(member.as_old().linkname, target.as_bytes()[..100]);
}

#[test]
fn test_format_ustar_splits_long_name_into_prefix() {
    let tempdir = tempdir().unwrap();
    let _guard = crate::operations::TestDirGuard::enter(tempdir.path());
    let name = create_long_path(150);

    // The longest prefix, at a '/', for which the rest fits the name field.
    let entries = raw_entries(ArchiveFormat::Ustar, &[&name]);
    assert_eq!(entries.len(), 1);
    let ustar = entries[0].0.as_ustar().unwrap();
    assert_eq!(field_str(&ustar.prefix), &name.as_bytes()[..121]);
    assert_eq!(field_str(&ustar.name), &name.as_bytes()[122..]);
}

#[test]
#[cfg(unix)]
fn test_format_v7_type_flags() {
    // A v7 file has a NUL type flag, a directory '5' and a symlink '2'.
    let tempdir = tempdir().unwrap();
    let _guard = crate::operations::TestDirGuard::enter(tempdir.path());
    fs::write("file.txt", "content").unwrap();
    fs::create_dir("dir").unwrap();
    std::os::unix::fs::symlink("file.txt", "link").unwrap();

    let flags: Vec<u8> = raw_entries(ArchiveFormat::V7, &["file.txt", "dir", "link"])
        .iter()
        .map(|(header, _)| header.as_old().linkflag[0])
        .collect();
    assert_eq!(flags, [0, b'5', b'2']);
}

#[test]
fn test_format_posix_long_name_uses_extended_header() {
    let tempdir = tempdir().unwrap();
    let _guard = crate::operations::TestDirGuard::enter(tempdir.path());
    let name = create_long_path(120);
    set_mtime(&name, std::time::Duration::from_secs(1_577_836_801));

    let entries = raw_entries(ArchiveFormat::Posix, &[&name]);
    assert_eq!(entries.len(), 2);
    let (extended, records) = &entries[0];
    assert_eq!(extended.entry_type(), EntryType::XHeader);
    // "130 path=NAME\n": the record length counts its own digits.
    assert_eq!(records, format!("130 path={name}\n").as_bytes());
    assert_eq!(entries[1].0.as_old().name, name.as_bytes()[..100]);
}

#[test]
fn test_format_posix_no_extended_header_when_not_needed() {
    // Short names, and whole-second mtimes, need no pax record.
    let tempdir = tempdir().unwrap();
    let _guard = crate::operations::TestDirGuard::enter(tempdir.path());
    fs::write("file.txt", "content").unwrap();
    set_mtime("file.txt", std::time::Duration::from_secs(1_577_836_801));

    let entries = raw_entries(ArchiveFormat::Posix, &["file.txt"]);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].0.entry_type(), EntryType::Regular);
}

#[test]
fn test_format_posix_subsecond_mtime_record() {
    // A sub-second mtime goes in an "mtime" record, without trailing zeros.
    let tempdir = tempdir().unwrap();
    let _guard = crate::operations::TestDirGuard::enter(tempdir.path());
    fs::write("file.txt", "content").unwrap();
    set_mtime(
        "file.txt",
        std::time::Duration::new(1_577_836_801, 500_000_000),
    );

    let entries = raw_entries(ArchiveFormat::Posix, &["file.txt"]);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].0.entry_type(), EntryType::XHeader);
    assert_eq!(entries[0].1, b"22 mtime=1577836801.5\n");
}
