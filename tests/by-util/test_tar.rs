// This file is part of the uutils tar package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

use std::env::consts::EXE_SUFFIX;
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::path::{self, PathBuf};
use std::process::Stdio;

use tar_rs_crate::{Archive as TarRsArchive, Builder as TarRsBuilder, Header as TarRsHeader};
use uutests::{at_and_ucmd, new_ucmd};

/// Size of a single tar block in bytes (per POSIX specification).
// TODO: This should be exported from the tar crate instead of being redefined here.
// The tar crate has `BLOCK_SIZE` defined but it's marked `pub(crate)`.
const TAR_BLOCK_SIZE: usize = 512;

// Basic CLI tests

#[test]
fn test_invalid_arg() {
    new_ucmd!()
        .arg("--definitely-invalid")
        .fails()
        .code_is(64)
        .stderr_contains("unexpected argument");
}

#[test]
fn test_help() {
    new_ucmd!()
        .arg("--help")
        .succeeds()
        .code_is(0)
        .stdout_contains("an archiving utility");
}

#[test]
fn test_version() {
    new_ucmd!()
        .arg("--version")
        .succeeds()
        .code_is(0)
        .stdout_contains("tar");
}

#[test]
fn test_conflicting_operations() {
    new_ucmd!()
        .args(&["-c", "-x", "-f", "archive.tar"])
        .fails()
        .code_is(2)
        .stderr_contains("cannot be used with");
}

#[test]
fn test_no_operation_specified() {
    new_ucmd!()
        .args(&["-f", "archive.tar"])
        .fails()
        .code_is(2)
        .stderr_contains("must specify one")
        .stderr_does_not_contain("not recoverable");
}

#[test]
fn test_missing_archive_name_is_usage_error() {
    // GNU tar: "option requires an argument -- 'f'", exit status 64.
    for args in [["-cf"], ["-tf"], ["-xf"]] {
        new_ucmd!()
            .args(&args)
            .fails()
            .code_is(64)
            .stderr_contains("a value is required for '--file <ARCHIVE>'")
            .stderr_does_not_contain("not recoverable");
    }
}

#[test]
fn test_empty_archive_name_cannot_open() {
    // GNU tar: `-f ""` is not a usage error but a "Cannot open" failure, exit 2.
    for args in [&["-tf", ""][..], &["-xf", ""], &["-t", "--file="]] {
        new_ucmd!()
            .args(args)
            .fails()
            .code_is(2)
            .stderr_contains(": Cannot open: No such file or directory")
            .stderr_does_not_contain("a value is required");
    }

    let (at, mut ucmd) = at_and_ucmd!();
    at.write("a.txt", "a");
    ucmd.args(&["-cf", "", "a.txt"])
        .fails()
        .code_is(2)
        .stderr_contains("Cannot create archive ''")
        .stderr_does_not_contain("a value is required");
}

#[test]
fn test_empty_file_operand_is_not_usage_error() {
    // GNU tar: `tar -cf a.tar ""` reports ": Cannot stat" and exits 2; an
    // empty file operand is not a missing `--file` value (exit 64).
    let (at, mut ucmd) = at_and_ucmd!();
    at.write("a.txt", "a");
    ucmd.args(&["-cf", "archive.tar", "a.txt", ""])
        .fails()
        .code_is(2)
        .stderr_contains(": Cannot ")
        .stderr_does_not_contain("a value is required");

    new_ucmd!()
        .args(&["-cf", "archive.tar", ""])
        .fails()
        .code_is(2)
        .stderr_does_not_contain("a value is required");
}

#[test]
fn test_conflicting_operations_is_usage_error() {
    new_ucmd!()
        .args(&["-c", "-x", "-f", "archive.tar"])
        .fails()
        .code_is(2)
        .stderr_contains("cannot be used with")
        .stderr_does_not_contain("not recoverable");
}

// Create operation tests
#[test]
fn test_create_dir_verbose() {
    let (at, mut ucmd) = at_and_ucmd!();

    // TODO(jeffbailey): Use PathBuf here instead
    let separator = path::MAIN_SEPARATOR;
    let dir1_path = "dir1";
    let dir2_path = format!("{dir1_path}{separator}dir2");
    let file1_path = format!("{dir1_path}{separator}file1.txt");
    let file2_path = format!("{dir2_path}{separator}file2.txt");

    at.mkdir(dir1_path);
    at.mkdir(&dir2_path);
    at.write(&file1_path, "test content 1");
    at.write(&file2_path, "test content 2");

    ucmd.args(&["-cvf", "archive.tar", dir1_path])
        .succeeds()
        .stdout_contains(dir1_path)
        .stdout_contains(dir2_path)
        .stdout_contains(file1_path)
        .stdout_contains(file2_path);
}

#[test]
fn test_create_no_recursion() {
    let (at, mut ucmd) = at_and_ucmd!();
    let separator = path::MAIN_SEPARATOR;

    at.mkdir("dir1");
    at.mkdir(format!("dir1{separator}dir2"));
    at.write(&format!("dir1{separator}file1.txt"), "test content 1");
    at.write(
        &format!("dir1{separator}dir2{separator}file2.txt"),
        "test content 2",
    );

    ucmd.args(&[
        "--no-recursion",
        "-cvf",
        "archive.tar",
        "dir1",
        &format!("dir1{separator}file1.txt"),
    ])
    .succeeds()
    .stdout_is(format!("dir1{separator}\ndir1{separator}file1.txt\n"));

    new_ucmd!()
        .arg("-tf")
        .arg(at.plus("archive.tar"))
        .succeeds()
        .stdout_is("dir1/\ndir1/file1.txt\n");
}

#[test]
fn test_create_files_from() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.mkdir("dir");
    at.write("dir/c.txt", "c");
    at.write("a.txt", "a");
    at.write("b.txt", "b");
    at.write("with space", "s");
    // One name per line, blank lines skipped, spaces kept, no final newline.
    at.write("list", "b.txt\n\nwith space\ndir");
    at.write("list2", "a.txt\n");

    // The names are archived where -T is given among the operands.
    ucmd.args(&[
        "-cf",
        "archive.tar",
        "a.txt",
        "-T",
        "list",
        "b.txt",
        "--files-from=list2",
    ])
    .succeeds()
    .no_output();

    let listing = new_ucmd!()
        .arg("-tf")
        .arg(at.plus("archive.tar"))
        .succeeds()
        .stdout_move_str()
        .lines()
        .map(|name| name.trim_end_matches('/').to_string())
        .collect::<Vec<_>>();
    assert_eq!(
        listing,
        [
            "a.txt",
            "b.txt",
            "with space",
            "dir",
            "dir/c.txt",
            "b.txt",
            "a.txt"
        ]
    );
}

#[test]
fn test_create_files_from_stdin() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.write("a.txt", "a");

    ucmd.args(&["-cf", "archive.tar", "-T", "-"])
        .pipe_in("a.txt\n")
        .succeeds()
        .no_output();

    new_ucmd!()
        .arg("-tf")
        .arg(at.plus("archive.tar"))
        .succeeds()
        .stdout_is("a.txt\n");
}

#[test]
fn test_create_files_from_empty_list() {
    // Unlike no operands at all, an empty list makes an empty archive.
    let (at, mut ucmd) = at_and_ucmd!();
    at.touch("list");

    ucmd.args(&["-cf", "archive.tar", "-T", "list"])
        .succeeds()
        .no_output();

    new_ucmd!()
        .arg("-tf")
        .arg(at.plus("archive.tar"))
        .succeeds()
        .no_output();
}

#[test]
fn test_create_files_from_errors() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.write("a.txt", "a");
    at.write("list", "missing.txt\na.txt\n");

    // A missing name is reported and the others are archived.
    ucmd.args(&["-cf", "archive.tar", "-T", "list"])
        .fails()
        .code_is(2)
        .stderr_contains(": missing.txt: Cannot stat: No such file or directory")
        .stderr_contains("Exiting with failure status due to previous errors");
    new_ucmd!()
        .arg("-tf")
        .arg(at.plus("archive.tar"))
        .succeeds()
        .stdout_is("a.txt\n");

    // A missing list is fatal.
    new_ucmd!()
        .args(&["-cf", "other.tar", "-T", "nope", "a.txt"])
        .current_dir(at.as_string())
        .fails()
        .code_is(2)
        .stderr_contains(": nope: Cannot stat: No such file or directory")
        .stderr_contains("Error is not recoverable: exiting now");
}

#[test]
fn test_files_from_rejected_without_create() {
    // Selecting members with -T is not supported yet, so it is refused
    // instead of being ignored.
    let (at, mut ucmd) = at_and_ucmd!();
    at.write("a.txt", "a");
    at.write("list", "a.txt\n");
    ucmd.args(&["-cf", "archive.tar", "a.txt"]).succeeds();

    for (mode, long) in [("-xf", "--extract"), ("-tf", "--list")] {
        new_ucmd!()
            .args(&[mode, "archive.tar", "-T", "list"])
            .current_dir(at.as_string())
            .fails()
            .code_is(2)
            .stderr_contains(format!(
                "the argument '{long}' cannot be used with '--files-from <FILE>'"
            ));
    }
}

#[test]
fn test_create_single_file() {
    let (at, mut ucmd) = at_and_ucmd!();

    at.write("file1.txt", "test content");

    ucmd.args(&["-cf", "archive.tar", "file1.txt"])
        .succeeds()
        .no_output();

    assert!(at.file_exists("archive.tar"));
    assert!(at.read_bytes("archive.tar").len() > TAR_BLOCK_SIZE); // Basic sanity check
}

#[test]
fn test_create_multiple_files() {
    let (at, mut ucmd) = at_and_ucmd!();

    at.write("file1.txt", "content1");
    at.write("file2.txt", "content2");
    at.write("file3.txt", "content3");

    ucmd.args(&["-cf", "archive.tar", "file1.txt", "file2.txt", "file3.txt"])
        .succeeds()
        .no_output();

    assert!(at.file_exists("archive.tar"));
    assert!(at.read_bytes("archive.tar").len() > TAR_BLOCK_SIZE); // Basic sanity check
}

#[test]
fn test_create_zstd_archive() {
    let (at, mut ucmd) = at_and_ucmd!();

    at.write("file1.txt", "test content");

    ucmd.args(&["--zstd", "-cf", "archive.tar.zst", "file1.txt"])
        .succeeds()
        .no_output();

    assert!(at.file_exists("archive.tar.zst"));
    assert!(!at.read_bytes("archive.tar.zst").is_empty());
}

#[test]
fn test_create_zstd_archive_is_readable_by_independent_readers() {
    let (at, mut ucmd) = at_and_ucmd!();

    at.write("file1.txt", "test content");

    ucmd.args(&["--zstd", "-cf", "archive.tar.zst", "file1.txt"])
        .succeeds()
        .no_output();

    let compressed = at.read_bytes("archive.tar.zst");
    let decoded = zstd::stream::decode_all(Cursor::new(compressed)).unwrap();
    let mut archive = TarRsArchive::new(Cursor::new(decoded));
    let mut entries = archive.entries().unwrap();
    let mut entry = entries.next().unwrap().unwrap();

    assert_eq!(entry.path().unwrap().to_str(), Some("file1.txt"));

    let mut contents = String::new();
    entry.read_to_string(&mut contents).unwrap();
    assert_eq!(contents, "test content");
    assert!(entries.next().is_none());
}

#[test]
fn test_create_directory() {
    let (at, mut ucmd) = at_and_ucmd!();

    at.mkdir("dir1");
    at.write("dir1/file1.txt", "content1");
    at.write("dir1/file2.txt", "content2");
    at.mkdir("dir1/subdir");
    at.write("dir1/subdir/file3.txt", "content3");

    ucmd.args(&["-cf", "archive.tar", "dir1"])
        .succeeds()
        .no_output();

    assert!(at.file_exists("archive.tar"));
    assert!(at.read_bytes("archive.tar").len() > TAR_BLOCK_SIZE); // Basic sanity check
}

#[test]
fn test_create_verbose() {
    let (at, mut ucmd) = at_and_ucmd!();

    at.write("file1.txt", "content");

    ucmd.args(&["-cvf", "archive.tar", "file1.txt"])
        .succeeds()
        .stdout_contains("file1.txt");

    assert!(at.file_exists("archive.tar"));
}

#[test]
fn test_create_verbose_to_stdout_uses_stderr() {
    let (at, mut ucmd) = at_and_ucmd!();

    at.write("file.txt", "hello");

    ucmd.args(&["-cvf", "-", "file.txt"])
        .succeeds()
        .stderr_contains("file.txt");
}

#[test]
fn test_create_empty_archive_fails() {
    new_ucmd!()
        .args(&["-cf", "archive.tar"])
        .fails()
        .code_is(2)
        .stderr_contains("empty archive")
        .stderr_does_not_contain("not recoverable");
}

#[test]
fn test_create_nonexistent_file_fails() {
    let (at, mut ucmd) = at_and_ucmd!();
    ucmd.args(&["-cf", "archive.tar", "nonexistent.txt"])
        .fails()
        .code_is(2)
        .stderr_contains("nonexistent.txt: Cannot stat: No such file or directory")
        .stderr_contains("Exiting with failure status due to previous errors");

    // GNU tar still writes the (empty) archive
    assert!(at.file_exists("archive.tar"));
}

#[test]
fn test_create_skips_nonexistent_file_and_archives_the_rest() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.write("a.txt", "a");
    at.write("b.txt", "b");

    ucmd.args(&["-cf", "archive.tar", "a.txt", "missing.txt", "b.txt"])
        .fails()
        .code_is(2)
        .stderr_contains("missing.txt: Cannot stat: No such file or directory")
        .stderr_contains("Exiting with failure status due to previous errors")
        .stderr_does_not_contain("not recoverable");

    new_ucmd!()
        .args(&["-tf", "archive.tar"])
        .current_dir(at.as_string())
        .succeeds()
        .stdout_is("a.txt\nb.txt\n");
}

#[test]
#[cfg(unix)]
fn test_create_reports_stat_error_of_operand() {
    use std::os::unix::fs::PermissionsExt;

    if rustix::process::geteuid().is_root() {
        return;
    }

    let (at, mut ucmd) = at_and_ucmd!();
    at.mkdir("locked");
    at.write("locked/file.txt", "x");
    let locked = at.plus("locked");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();

    let result = ucmd.args(&["-cf", "archive.tar", "locked/file.txt"]).run();

    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    result
        .failure()
        .code_is(2)
        .stderr_contains("locked/file.txt: Cannot stat: Permission denied")
        .stderr_does_not_contain("os error");
}

#[test]
#[cfg(unix)]
fn test_create_archives_dangling_symlink() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.write("a.txt", "a");
    std::os::unix::fs::symlink("nowhere", at.plus("dangling")).unwrap();

    // GNU tar archives the symlink itself and does not report it as missing
    ucmd.args(&["-cf", "archive.tar", "a.txt", "dangling"])
        .succeeds()
        .no_stderr();

    let result = new_ucmd!()
        .args(&["-tvf", "archive.tar"])
        .current_dir(at.as_string())
        .succeeds();
    let lines: Vec<&str> = result.stdout_str().lines().collect();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].ends_with(" a.txt"));
    assert!(lines[1].starts_with('l'));
    assert!(lines[1].ends_with(" dangling -> nowhere"));
}

#[test]
#[cfg(unix)]
fn test_create_does_not_follow_symlinks() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.mkdir("dir");
    at.write("dir/file.txt", "content");
    std::os::unix::fs::symlink("file.txt", at.plus("dir/inner_link")).unwrap();
    std::os::unix::fs::symlink("dir/file.txt", at.plus("file_link")).unwrap();
    std::os::unix::fs::symlink("dir", at.plus("dir_link")).unwrap();

    // GNU tar without -h archives symlinks as symlinks, both as operands and
    // inside directories, and does not descend into a symlink to a directory
    ucmd.args(&["-cvf", "archive.tar", "dir", "file_link", "dir_link"])
        .succeeds()
        .no_stderr();

    let result = new_ucmd!()
        .args(&["-tvf", "archive.tar"])
        .current_dir(at.as_string())
        .succeeds();
    let symlinks: Vec<&str> = result
        .stdout_str()
        .lines()
        .filter(|l| l.starts_with('l'))
        .collect();
    assert_eq!(symlinks.len(), 3, "{symlinks:?}");
    assert!(
        symlinks
            .iter()
            .any(|l| l.ends_with(" dir/inner_link -> file.txt"))
    );
    assert!(
        symlinks
            .iter()
            .any(|l| l.ends_with(" file_link -> dir/file.txt"))
    );
    assert!(symlinks.iter().any(|l| l.ends_with(" dir_link -> dir")));
    assert!(!result.stdout_str().contains("dir_link/"));
}

#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
struct ListedEntry {
    mode: String,
    owner: String,
    size: u64,
    mtime: String,
    name: String,
}

#[cfg(unix)]
fn list_verbose(at: &uutests::util::AtPath, archive: &str) -> Vec<ListedEntry> {
    let result = new_ucmd!()
        // chrono reads TZ on Unix only
        .env("TZ", "UTC0")
        .args(&["-tvf", archive])
        .current_dir(at.as_string())
        .succeeds();
    let mut entries: Vec<ListedEntry> = result
        .stdout_str()
        .lines()
        .map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            ListedEntry {
                mode: fields[0].to_string(),
                owner: fields[1].to_string(),
                size: fields[2].parse().unwrap(),
                mtime: format!("{} {}", fields[3], fields[4]),
                name: fields[5..].join(" "),
            }
        })
        .collect();
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    entries
}

#[cfg(unix)]
fn listed_time(secs: i64) -> String {
    use chrono::TimeZone;
    chrono::Utc
        .timestamp_opt(secs, 0)
        .unwrap()
        .format("%Y-%m-%d %H:%M")
        .to_string()
}

#[test]
#[cfg(unix)]
fn test_create_entries_keep_their_metadata() {
    use std::os::unix::fs::MetadataExt;

    let (at, mut ucmd) = at_and_ucmd!();
    at.mkdir("dir");
    at.write("dir/file", "hello");
    at.set_mode("dir/file", 0o640);
    std::fs::File::options()
        .write(true)
        .open(at.plus("dir/file"))
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000))
        .unwrap();
    std::os::unix::fs::symlink("file", at.plus("dir/link")).unwrap();
    at.set_mode("dir", 0o750);

    ucmd.args(&["-cf", "archive.tar", "dir"])
        .succeeds()
        .no_output();

    let owner = |path: &str| {
        let metadata = at.symlink_metadata(path);
        format!("{}/{}", metadata.uid(), metadata.gid())
    };
    let mtime = |path: &str| listed_time(at.symlink_metadata(path).mtime());
    let entries = list_verbose(&at, "archive.tar");
    assert_eq!(entries.len(), 3, "{entries:?}");
    assert_eq!(
        entries[0],
        ListedEntry {
            mode: "drwxr-x---".to_string(),
            owner: owner("dir"),
            size: 0,
            mtime: mtime("dir"),
            name: "dir/".to_string(),
        }
    );
    assert_eq!(
        entries[1],
        ListedEntry {
            mode: "-rw-r-----".to_string(),
            owner: owner("dir/file"),
            size: 5,
            mtime: listed_time(1_000_000_000),
            name: "dir/file".to_string(),
        }
    );
    // A symlink's own permissions differ between systems; its type does not.
    let link = &entries[2];
    assert!(link.mode.starts_with('l'), "{link:?}");
    assert_eq!(
        (&link.owner, link.size, &link.mtime, link.name.as_str()),
        (
            &owner("dir/link"),
            0,
            &mtime("dir/link"),
            "dir/link -> file"
        )
    );
}

#[test]
#[cfg(unix)]
fn test_create_absolute_device_operand() {
    let (at, mut ucmd) = at_and_ucmd!();

    ucmd.args(&["-cf", "archive.tar", "/dev/null"])
        .succeeds()
        .stderr_is("tar: Removing leading `/' from member names\n");

    new_ucmd!()
        .args(&["-tf", "archive.tar"])
        .current_dir(at.as_string())
        .succeeds()
        .stdout_is("dev/null\n");
}

#[test]
#[cfg(unix)]
fn test_create_absolute_fifo_operand() {
    let (at, mut ucmd) = at_and_ucmd!();
    let fifo = at.plus_as_string("fifo");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );

    ucmd.args(&["-cf", "archive.tar", &fifo])
        .succeeds()
        .stderr_is("tar: Removing leading `/' from member names\n");

    new_ucmd!()
        .args(&["-tf", "archive.tar"])
        .current_dir(at.as_string())
        .succeeds()
        .stdout_is(format!("{}\n", fifo.trim_start_matches('/')));
}

#[test]
#[cfg(unix)]
fn test_create_socket_is_error() {
    // The first command owns the test directory, so it is kept to the end.
    let (at, _ucmd) = at_and_ucmd!();
    at.mkdir("dir");
    let _listener = std::os::unix::net::UnixListener::bind(at.plus("dir/sock")).unwrap();

    for operand in ["dir/sock", "dir"] {
        new_ucmd!()
            .args(&["-cf", "archive.tar", operand])
            .current_dir(at.as_string())
            .fails()
            .code_is(2)
            .stderr_contains(": dir/sock: socket can not be archived\n")
            .stderr_contains("Error is not recoverable: exiting now")
            .stderr_does_not_contain("Cannot add");
    }
}

#[test]
#[cfg(target_os = "linux")]
fn test_create_sparse_file_is_archived_as_regular_file_with_all_data() {
    let (at, mut ucmd) = at_and_ucmd!();
    let size: u64 = 1024 * 1024;
    // Only a length: the file is one hole on file systems with sparse files.
    std::fs::File::create(at.plus("sparse"))
        .unwrap()
        .set_len(size)
        .unwrap();

    ucmd.args(&["-cf", "archive.tar", "sparse"]).succeeds();

    let entries = list_verbose(&at, "archive.tar");
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert!(entries[0].mode.starts_with('-'), "{:?}", entries[0]);
    assert_eq!(entries[0].size, size);
}

#[test]
fn test_create_absolute_path() {
    let (at, mut ucmd) = at_and_ucmd!();

    let mut file_abs_path = PathBuf::from(at.root_dir_resolved());
    file_abs_path.push("file1.txt");

    at.write(&file_abs_path.display().to_string(), "content1");

    // Trim leading '/'
    ucmd.args(&[
        "-cf",
        "archive-trimed.tar",
        &file_abs_path.display().to_string(),
    ])
    .succeeds()
    .stderr_contains("tar: Removing leading");

    assert!(at.file_exists("archive-trimed.tar"));

    let expected_trimmed_path = file_abs_path
        .components()
        .filter(|c| !matches!(c, path::Component::RootDir | path::Component::Prefix(_)))
        .map(|c| c.as_os_str().display().to_string())
        .collect::<Vec<_>>()
        .join("/");

    new_ucmd!()
        .args(&["-tf", "archive-trimed.tar"])
        .current_dir(at.as_string())
        .succeeds()
        .stdout_contains(&expected_trimmed_path);

    let (at, mut ucmd) = at_and_ucmd!();
    // Preserve leading '/'
    ucmd.args(&[
        "-cPf",
        "archive-preserved.tar",
        &file_abs_path.display().to_string(),
    ])
    .succeeds()
    .no_output();

    assert!(at.file_exists("archive-preserved.tar"));

    let expected_prefix = file_abs_path
        .components()
        .find(|c| matches!(c, path::Component::RootDir | path::Component::Prefix(_)))
        .map(|c| c.as_os_str().display().to_string())
        .unwrap();

    new_ucmd!()
        .args(&["-tf", "archive-preserved.tar"])
        .current_dir(at.as_string())
        .succeeds()
        .stdout_contains(expected_prefix)
        .stdout_contains(expected_trimmed_path);
}

#[test]
#[cfg(unix)]
fn test_create_keeps_permission_and_set_id_bits() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.mkdir("dir");
    at.write("dir/file", "a");
    at.mkdir("dir/sub");
    at.set_mode("dir/file", 0o640);
    at.set_mode("dir/sub", 0o4750);
    at.set_mode("dir", 0o750);

    ucmd.args(&["-cf", "archive.tar", "dir"])
        .succeeds()
        .no_output();

    let modes: Vec<_> = list_verbose(&at, "archive.tar")
        .into_iter()
        .map(|entry| (entry.name, entry.mode))
        .collect();
    assert_eq!(
        modes,
        [
            ("dir/", "drwxr-x---"),
            ("dir/file", "-rw-r-----"),
            ("dir/sub", "drwsr-x---"),
        ]
        .map(|(name, mode)| (name.to_string(), mode.to_string()))
    );
}

// Extract operation tests

#[test]
fn test_extract_single_file() {
    let (at, mut ucmd) = at_and_ucmd!();

    // Create an archive first
    at.write("original.txt", "test content");
    ucmd.args(&["-cf", "archive.tar", "original.txt"])
        .succeeds();

    // Remove original and extract
    at.remove("original.txt");

    new_ucmd!()
        .arg("-xf")
        .arg(at.plus("archive.tar"))
        .current_dir(at.as_string())
        .succeeds()
        .no_output();

    assert!(at.file_exists("original.txt"));
    assert_eq!(at.read("original.txt"), "test content");
}

#[test]
fn test_extract_verbose() {
    let (at, mut ucmd) = at_and_ucmd!();

    // Create an archive with multiple files
    at.write("file1.txt", "content1");
    at.write("file2.txt", "content2");
    at.write("file3.txt", "content3");

    ucmd.args(&["-cf", "archive.tar", "file1.txt", "file2.txt", "file3.txt"])
        .succeeds();

    at.remove("file1.txt");
    at.remove("file2.txt");
    at.remove("file3.txt");

    // Extract with verbose: like GNU tar, only the member names are printed
    new_ucmd!()
        .arg("-xvf")
        .arg(at.plus("archive.tar"))
        .current_dir(at.as_string())
        .succeeds()
        .stdout_only("file1.txt\nfile2.txt\nfile3.txt\n");

    // Verify files were extracted
    assert!(at.file_exists("file1.txt"));
    assert!(at.file_exists("file2.txt"));
    assert!(at.file_exists("file3.txt"));
}

#[test]
fn test_extract_multiple_files() {
    let (at, mut ucmd) = at_and_ucmd!();

    // Create an archive with multiple files
    at.write("file1.txt", "content1");
    at.write("file2.txt", "content2");
    ucmd.args(&["-cf", "archive.tar", "file1.txt", "file2.txt"])
        .succeeds();

    // Remove originals
    at.remove("file1.txt");
    at.remove("file2.txt");

    // Extract
    new_ucmd!()
        .arg("-xf")
        .arg(at.plus("archive.tar"))
        .current_dir(at.as_string())
        .succeeds();

    assert!(at.file_exists("file1.txt"));
    assert!(at.file_exists("file2.txt"));
    assert_eq!(at.read("file1.txt"), "content1");
    assert_eq!(at.read("file2.txt"), "content2");
}

#[test]
fn test_list_zstd_archive() {
    let (at, mut ucmd) = at_and_ucmd!();

    at.write("file1.txt", "content1");
    at.write("file2.txt", "content2");

    ucmd.args(&["--zstd", "-cf", "archive.tar.zst", "file1.txt", "file2.txt"])
        .succeeds();

    new_ucmd!()
        .args(&["--zstd", "-tf", "archive.tar.zst"])
        .current_dir(at.as_string())
        .succeeds()
        .stdout_contains("file1.txt")
        .stdout_contains("file2.txt");
}

#[test]
fn test_list_zstd_archive_created_outside_tar() {
    let at = &at_and_ucmd!().0;

    let mut tar_bytes = Vec::new();
    {
        let mut builder = TarRsBuilder::new(&mut tar_bytes);
        let mut header = TarRsHeader::new_gnu();
        header.set_mode(0o644);
        header.set_size("content".len() as u64);
        header.set_cksum();
        builder
            .append_data(&mut header, "external.txt", Cursor::new("content"))
            .unwrap();
        builder.finish().unwrap();
    }

    let compressed = zstd::stream::encode_all(Cursor::new(tar_bytes), 0).unwrap();
    at.write_bytes("external.tar.zst", &compressed);

    new_ucmd!()
        .args(&["--zstd", "-tf", "external.tar.zst"])
        .current_dir(at.as_string())
        .succeeds()
        .stdout_contains("external.txt");
}

fn archive_with_raw_members(members: &[(&[u8], &[u8])]) -> Vec<u8> {
    let mut tar_bytes = Vec::new();
    {
        let mut builder = TarRsBuilder::new(&mut tar_bytes);
        for &(name, content) in members {
            let mut header = TarRsHeader::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o644);
            header.as_old_mut().name[..name.len()].copy_from_slice(name);
            header.set_cksum();
            builder.append(&header, Cursor::new(content)).unwrap();
        }
        builder.finish().unwrap();
    }
    tar_bytes
}

#[cfg(unix)]
#[test]
fn test_list_locale_changes_valid_utf8_member_name() {
    let (at, _ucmd) = at_and_ucmd!();
    at.write_bytes(
        "unicode-name.tar",
        &archive_with_raw_members(&[("é".as_bytes(), b"x")]),
    );
    for (locale, expected) in [("C", "\\303\\251\n"), ("C.UTF-8", "é\n")] {
        for flag in ["-tf", "-tvf"] {
            let output = new_ucmd!()
                .args(&[flag, "unicode-name.tar"])
                .env("LC_ALL", locale)
                .current_dir(at.as_string())
                .succeeds()
                .stdout_str()
                .to_owned();
            if flag == "-tf" {
                assert_eq!(output, expected, "{locale}");
            } else {
                assert_eq!(output.lines().count(), 1, "{locale}: {output:?}");
                assert!(output.ends_with(expected), "{locale}: {output:?}");
            }
        }
    }
}

#[cfg(windows)]
#[test]
fn test_list_windows_keeps_non_ascii_name_with_c_locale() {
    let (at, _ucmd) = at_and_ucmd!();
    at.write_bytes(
        "unicode-name.tar",
        &archive_with_raw_members(&[("é".as_bytes(), b"x")]),
    );
    let output = new_ucmd!()
        .args(&["-tf", "unicode-name.tar"])
        .env("LC_ALL", "C")
        .current_dir(at.as_string())
        .succeeds();
    assert_eq!(output.stdout_str(), "é\n");
}

#[test]
fn test_list_quotes_newline_in_plain_and_verbose_output() {
    let (at, _ucmd) = at_and_ucmd!();
    at.write_bytes(
        "newline-name.tar",
        &archive_with_raw_members(&[(b"line\nname", b"x")]),
    );
    for flag in ["-tf", "-tvf"] {
        let output = new_ucmd!()
            .args(&[flag, "newline-name.tar"])
            .current_dir(at.as_string())
            .succeeds()
            .stdout_str()
            .to_owned();
        if flag == "-tf" {
            assert_eq!(output, "line\\nname\n");
        } else {
            assert_eq!(output.lines().count(), 1, "{flag}: {output:?}");
            assert!(output.ends_with("line\\nname\n"), "{flag}: {output:?}");
        }
    }
}

#[cfg(unix)]
#[test]
fn test_plain_and_verbose_list_quote_the_same_member_name() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.write_bytes(
        "mixed-name.tar",
        &archive_with_raw_members(&[(b"bad-\xff\\tab\t", b"x")]),
    );

    let plain = ucmd
        .args(&["-tf", "mixed-name.tar"])
        .env("LC_ALL", "C.UTF-8")
        .succeeds()
        .stdout_str()
        .to_owned();
    let verbose = new_ucmd!()
        .args(&["-tvf", "mixed-name.tar"])
        .env("LC_ALL", "C.UTF-8")
        .current_dir(at.as_string())
        .succeeds()
        .stdout_str()
        .to_owned();
    assert_eq!(plain, "bad-\\377\\\\tab\\t\n");
    assert!(verbose.ends_with(&plain), "verbose output: {verbose:?}");
}

#[test]
fn test_extract_zstd_archive() {
    let (at, mut ucmd) = at_and_ucmd!();

    at.write("original.txt", "test content");
    ucmd.args(&["--zstd", "-cf", "archive.tar.zst", "original.txt"])
        .succeeds();

    at.remove("original.txt");

    new_ucmd!()
        .args(&["--zstd", "-xf", "archive.tar.zst"])
        .current_dir(at.as_string())
        .succeeds()
        .no_output();

    assert!(at.file_exists("original.txt"));
    assert_eq!(at.read("original.txt"), "test content");
}

#[test]
fn test_list_zstd_archive_without_flag_fails() {
    let (at, mut ucmd) = at_and_ucmd!();

    at.write("file1.txt", "content1");
    ucmd.args(&["--zstd", "-cf", "archive.tar.zst", "file1.txt"])
        .succeeds();

    new_ucmd!()
        .args(&["-tf", "archive.tar.zst"])
        .current_dir(at.as_string())
        .fails()
        .code_is(2);
}

#[test]
fn test_list_invalid_zstd_archive_fails() {
    let (at, mut ucmd) = at_and_ucmd!();

    at.write("invalid.tar.zst", "definitely not zstd");

    ucmd.args(&["--zstd", "-tf", "invalid.tar.zst"])
        .fails()
        .code_is(2);
}

#[test]
fn test_list_truncated_zstd_archive_fails() {
    let at = &at_and_ucmd!().0;

    let mut tar_bytes = Vec::new();
    {
        let mut builder = TarRsBuilder::new(&mut tar_bytes);
        let mut header = TarRsHeader::new_gnu();
        header.set_mode(0o644);
        header.set_size("content".len() as u64);
        header.set_cksum();
        builder
            .append_data(&mut header, "truncated.txt", Cursor::new("content"))
            .unwrap();
        builder.finish().unwrap();
    }

    let mut compressed = zstd::stream::encode_all(Cursor::new(tar_bytes), 0).unwrap();
    compressed.truncate(compressed.len().saturating_sub(2));
    at.write_bytes("truncated.tar.zst", &compressed);

    new_ucmd!()
        .args(&["--zstd", "-tf", "truncated.tar.zst"])
        .current_dir(at.as_string())
        .fails()
        .code_is(2);
}

#[test]
fn test_extract_warns_about_leading_slashes_once_per_prefix() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.mkdir("out");

    let mut tar_bytes = Vec::new();
    {
        let mut builder = TarRsBuilder::new(&mut tar_bytes);
        for name in ["/a/one", "//a/two", "rel", "/a/three"] {
            let mut header = TarRsHeader::new_gnu();
            header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
            header.set_mode(0o644);
            header.set_size(1);
            header.set_cksum();
            builder.append(&header, Cursor::new("x")).unwrap();
        }
        builder.finish().unwrap();
    }
    at.write_bytes("abs.tar", &tar_bytes);

    ucmd.args(&["-xf", "../abs.tar"])
        .current_dir(at.plus("out"))
        .succeeds()
        .stderr_is(
            "tar: Removing leading `/' from member names\n\
             tar: Removing leading `//' from member names\n",
        );
    assert_eq!(at.read("out/a/one"), "x");
    // On Windows `//a/two` is a UNC path, which has no relative part to extract.
    #[cfg(unix)]
    assert_eq!(at.read("out/a/two"), "x");
    assert_eq!(at.read("out/a/three"), "x");
}

#[test]
fn test_extract_reports_member_with_parent_dir_and_continues() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.mkdir("out");

    let mut tar_bytes = Vec::new();
    {
        let mut builder = TarRsBuilder::new(&mut tar_bytes);
        for name in ["../item", "ok"] {
            let mut header = TarRsHeader::new_gnu();
            header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
            header.set_mode(0o644);
            header.set_size(1);
            header.set_cksum();
            builder.append(&header, Cursor::new("x")).unwrap();
        }
        builder.finish().unwrap();
    }
    at.write_bytes("members.tar", &tar_bytes);

    ucmd.args(&["-xf", "../members.tar"])
        .current_dir(at.plus("out"))
        .fails()
        .code_is(2)
        .stderr_contains("../item: Member name contains '..'")
        .stderr_contains("Exiting with failure status due to previous errors")
        .stderr_does_not_contain("not recoverable");

    assert_eq!(at.read("out/ok"), "x");
    assert!(!at.file_exists("item"));
}

#[test]
#[cfg(unix)]
fn test_extract_read_only_directory() {
    use std::os::unix::fs::PermissionsExt;
    use tar_rs_crate::EntryType;

    // `tar -g` stores a directory as type `D` with the names in it as data
    for (entry_type, data) in [(EntryType::Directory, ""), (EntryType::new(b'D'), "Yf\0\0")] {
        let (at, mut ucmd) = at_and_ucmd!();
        at.mkdir("out");

        let mut tar_bytes = Vec::new();
        {
            let mut builder = TarRsBuilder::new(&mut tar_bytes);
            let mut header = TarRsHeader::new_gnu();
            header.set_entry_type(entry_type);
            header.set_mode(0o555);
            header.set_size(data.len() as u64);
            builder
                .append_data(&mut header, "locked/", Cursor::new(data))
                .unwrap();
            let mut header = TarRsHeader::new_gnu();
            header.set_mode(0o644);
            header.set_size(1);
            builder
                .append_data(&mut header, "locked/f", Cursor::new("x"))
                .unwrap();
            builder.finish().unwrap();
        }
        at.write_bytes("locked.tar", &tar_bytes);

        ucmd.args(&["-xf", "../locked.tar"])
            .current_dir(at.plus("out"))
            .succeeds()
            .no_output();

        assert_eq!(at.read("out/locked/f"), "x");
        let mode = at.metadata("out/locked").permissions().mode();
        // Restore write permission so the test directory can be cleaned up
        at.set_mode("out/locked", 0o755);
        assert_eq!(mode & 0o777, 0o555);
    }
}

#[test]
#[cfg(unix)]
fn test_extract_nested_read_only_directories() {
    use std::os::unix::fs::PermissionsExt;

    let (at, mut ucmd) = at_and_ucmd!();
    at.mkdir("out");

    let mut tar_bytes = Vec::new();
    {
        let mut builder = TarRsBuilder::new(&mut tar_bytes);
        for dir in ["locked/", "locked/sub/"] {
            let mut header = TarRsHeader::new_gnu();
            header.set_entry_type(tar_rs_crate::EntryType::Directory);
            header.set_mode(0o555);
            header.set_size(0);
            builder
                .append_data(&mut header, dir, std::io::empty())
                .unwrap();
        }
        let mut header = TarRsHeader::new_gnu();
        header.set_mode(0o644);
        header.set_size(1);
        builder
            .append_data(&mut header, "locked/f", Cursor::new("x"))
            .unwrap();
        builder.finish().unwrap();
    }
    at.write_bytes("locked.tar", &tar_bytes);

    ucmd.args(&["-xf", "../locked.tar"])
        .current_dir(at.plus("out"))
        .succeeds();

    assert_eq!(at.read("out/locked/f"), "x");
    let parent = at.metadata("out/locked").permissions().mode();
    let child = at.metadata("out/locked/sub").permissions().mode();
    // Restore write permission so the test directory can be cleaned up
    at.set_mode("out/locked", 0o755);
    at.set_mode("out/locked/sub", 0o755);
    assert_eq!(parent & 0o777, 0o555);
    assert_eq!(child & 0o777, 0o555);
}

#[test]
fn test_extract_nonexistent_archive() {
    new_ucmd!()
        .args(&["-xf", "nonexistent.tar"])
        .fails()
        .code_is(2)
        .stderr_contains(": nonexistent.tar: Cannot open")
        .stderr_does_not_contain(": tar: ");
}

#[test]
fn test_extract_directory_structure() {
    let (at, mut ucmd) = at_and_ucmd!();

    // Create directory structure
    at.mkdir("testdir");
    at.write("testdir/file1.txt", "content1");
    at.mkdir("testdir/subdir");
    at.write("testdir/subdir/file2.txt", "content2");

    // Create archive
    ucmd.args(&["-cf", "archive.tar", "testdir"]).succeeds();

    // Remove directory contents and directory itself
    at.remove("testdir/subdir/file2.txt");
    at.remove("testdir/file1.txt");
    at.rmdir("testdir/subdir");
    at.rmdir("testdir");

    // Extract (extracts to current directory)
    new_ucmd!()
        .arg("-xf")
        .arg(at.plus("archive.tar"))
        .current_dir(at.as_string())
        .succeeds();

    // Verify structure
    assert!(at.dir_exists("testdir"));
    assert!(at.file_exists("testdir/file1.txt"));
    assert!(at.dir_exists("testdir/subdir"));
    assert!(at.file_exists("testdir/subdir/file2.txt"));
    assert_eq!(at.read("testdir/file1.txt"), "content1");
    assert_eq!(at.read("testdir/subdir/file2.txt"), "content2");
}

// Round-trip tests

#[test]
fn test_roundtrip_empty_files() {
    let (at, mut ucmd) = at_and_ucmd!();

    // Create empty files
    at.touch("empty1.txt");
    at.touch("empty2.txt");

    // Create archive
    ucmd.args(&["-cf", "archive.tar", "empty1.txt", "empty2.txt"])
        .succeeds();

    // Remove originals
    at.remove("empty1.txt");
    at.remove("empty2.txt");

    // Extract
    new_ucmd!()
        .arg("-xf")
        .arg(at.plus("archive.tar"))
        .current_dir(at.as_string())
        .succeeds();

    // Verify empty files exist and are still empty
    assert!(at.file_exists("empty1.txt"));
    assert!(at.file_exists("empty2.txt"));
    assert_eq!(at.read("empty1.txt"), "");
    assert_eq!(at.read("empty2.txt"), "");
}

// Error handling and exit code tests

#[test]
#[cfg(unix)]
fn test_create_permission_denied() {
    if rustix::process::geteuid().is_root() {
        eprintln!("skipping: running as root");
        return;
    }

    let (at, mut ucmd) = at_and_ucmd!();

    at.write("file.txt", "content");
    at.mkdir("readonly");

    // Make directory read-only
    at.set_readonly("readonly");

    ucmd.args(&["-cf", "readonly/archive.tar", "file.txt"])
        .fails()
        .code_is(2)
        .stderr_contains("readonly/archive.tar");

    // Cleanup - restore permissions so test cleanup can work
    at.set_mode("readonly", 0o755);
}

#[test]
fn test_extract_corrupted_archive() {
    let (at, mut ucmd) = at_and_ucmd!();

    // Create a corrupted tar file (invalid header)
    at.write("corrupted.tar", "This is not a valid tar file content");

    ucmd.args(&["-xf", "corrupted.tar"]).fails().code_is(2);
}

#[test]
fn test_create_with_dash_in_filename() {
    let (at, mut ucmd) = at_and_ucmd!();

    // Create files starting with dash
    at.write("-dash-file.txt", "content with dash");
    at.write("normal.txt", "normal content");

    ucmd.args(&["-cf", "archive.tar", "--", "-dash-file.txt", "normal.txt"])
        .succeeds();

    assert!(at.file_exists("archive.tar"));

    // Verify extraction works
    at.remove("-dash-file.txt");
    at.remove("normal.txt");

    new_ucmd!()
        .arg("-xf")
        .arg(at.plus("archive.tar"))
        .current_dir(at.as_string())
        .succeeds();

    assert!(at.file_exists("-dash-file.txt"));
    assert_eq!(at.read("-dash-file.txt"), "content with dash");
}

// CLI argument handling tests

#[test]
fn test_mixed_short_and_long_options() {
    let (at, mut ucmd) = at_and_ucmd!();

    at.write("file.txt", "content");

    // Test mixing -x with --file
    ucmd.args(&["-c", "--file=archive.tar", "file.txt"])
        .succeeds();

    assert!(at.file_exists("archive.tar"));

    at.remove("file.txt");

    // Test extraction with mixed options
    new_ucmd!()
        .args(&["-x", "--file", "archive.tar"])
        .current_dir(at.as_string())
        .succeeds();

    assert!(at.file_exists("file.txt"));
}

#[test]
fn test_option_order_variations() {
    let (at, mut ucmd) = at_and_ucmd!();

    at.write("file.txt", "content");

    // Test standard -cf order
    ucmd.args(&["-cf", "archive1.tar", "file.txt"]).succeeds();

    assert!(at.file_exists("archive1.tar"));

    // Test separate options
    new_ucmd!()
        .args(&["-c", "-f", "archive2.tar", "file.txt"])
        .current_dir(at.as_string())
        .succeeds();

    assert!(at.file_exists("archive2.tar"));

    // Test long form
    new_ucmd!()
        .args(&["--create", "--file", "archive3.tar", "file.txt"])
        .current_dir(at.as_string())
        .succeeds();

    assert!(at.file_exists("archive3.tar"));
}

#[test]
fn test_extract_overwrites_existing_by_default() {
    let (at, mut ucmd) = at_and_ucmd!();

    // Create original file and archive
    at.write("file.txt", "original content");
    ucmd.args(&["-cf", "archive.tar", "file.txt"]).succeeds();

    // Modify the file
    at.write("file.txt", "modified content");

    // Extract should overwrite
    new_ucmd!()
        .arg("-xf")
        .arg(at.plus("archive.tar"))
        .current_dir(at.as_string())
        .succeeds();

    // Verify original content is restored
    assert_eq!(at.read("file.txt"), "original content");
}

// Edge case tests

// TODO(jeffbailey): This should move to tar-rs
#[test]
fn test_file_with_spaces_in_name() {
    let (at, mut ucmd) = at_and_ucmd!();

    // Create files with spaces in names
    at.write("file with spaces.txt", "content 1");
    at.write("another file.txt", "content 2");

    // Create archive
    ucmd.args(&[
        "-cf",
        "archive.tar",
        "file with spaces.txt",
        "another file.txt",
    ])
    .succeeds();

    // Remove originals
    at.remove("file with spaces.txt");
    at.remove("another file.txt");

    // Extract
    new_ucmd!()
        .arg("-xf")
        .arg(at.plus("archive.tar"))
        .current_dir(at.as_string())
        .succeeds();

    // Verify files extracted correctly
    assert!(at.file_exists("file with spaces.txt"));
    assert!(at.file_exists("another file.txt"));
    assert_eq!(at.read("file with spaces.txt"), "content 1");
    assert_eq!(at.read("another file.txt"), "content 2");
}

#[test]
fn test_large_number_of_files() {
    let (at, mut ucmd) = at_and_ucmd!();

    // Create 100 files
    let num_files = 100;
    for i in 0..num_files {
        at.write(&format!("file{i}.txt"), &format!("content {i}"));
    }

    // Collect file names for archive creation
    let files: Vec<String> = (0..num_files).map(|i| format!("file{i}.txt")).collect();
    let mut args = vec!["-cf", "archive.tar"];
    args.extend(files.iter().map(String::as_str));

    // Create archive
    ucmd.args(&args).succeeds();

    // Verify archive was created with reasonable size
    assert!(at.file_exists("archive.tar"));
    let archive_size = at.read_bytes("archive.tar").len();
    assert!(
        archive_size > TAR_BLOCK_SIZE * num_files,
        "Archive should contain data for {num_files} files"
    );
}

#[test]
fn test_extract_created_from_absolute_path() {
    let (at, mut ucmd) = at_and_ucmd!();

    let mut file_abs_path = PathBuf::from(at.root_dir_resolved());
    file_abs_path.push("file1.txt");

    at.write(&file_abs_path.display().to_string(), "content1");
    ucmd.args(&[
        "-cf",
        "archive-trimed.tar",
        &file_abs_path.display().to_string(),
    ])
    .succeeds();

    new_ucmd!()
        .args(&["-xf", "archive-trimed.tar"])
        .current_dir(at.as_string())
        .succeeds();

    let expected_path = file_abs_path
        .components()
        .filter(|c| !matches!(c, path::Component::RootDir | path::Component::Prefix(_)))
        .map(|c| c.as_os_str().display().to_string())
        .collect::<Vec<_>>()
        .join(std::path::MAIN_SEPARATOR_STR);

    assert!(at.file_exists(&expected_path));

    new_ucmd!()
        .args(&[
            "-cPf",
            "archive-preserved.tar",
            &file_abs_path.display().to_string(),
        ])
        .current_dir(at.as_string())
        .succeeds();

    at.remove(&expected_path);
    new_ucmd!()
        .args(&["-xf", "archive-preserved.tar"])
        .current_dir(at.as_string())
        .succeeds();

    assert!(at.file_exists(expected_path));
}

// POSIX keystring tests (no leading '-' on the key operand)

#[test]
fn test_posix_create_verbose() {
    let (at, mut ucmd) = at_and_ucmd!();

    at.write("file1.txt", "content");

    ucmd.args(&["cvf", "archive.tar", "file1.txt"])
        .succeeds()
        .stdout_contains("file1.txt");

    assert!(at.file_exists("archive.tar"));
}

#[test]
fn test_posix_extract_verbose() {
    let (at, mut ucmd) = at_and_ucmd!();

    at.write("file1.txt", "content1");
    at.write("file2.txt", "content2");
    ucmd.args(&["cf", "archive.tar", "file1.txt", "file2.txt"])
        .succeeds();

    at.remove("file1.txt");
    at.remove("file2.txt");

    let result = new_ucmd!()
        .args(&["xvf", &at.plus_as_string("archive.tar")])
        .current_dir(at.as_string())
        .succeeds();

    let stdout = result.stdout_str();
    assert!(stdout.contains("file1.txt"));
    assert!(stdout.contains("file2.txt"));

    assert!(at.file_exists("file1.txt"));
    assert!(at.file_exists("file2.txt"));
}

#[test]
fn test_posix_and_dash_prefix_both_work() {
    // Confirm that POSIX-style and dash-prefixed styles produce identical results.
    let (at, mut ucmd) = at_and_ucmd!();

    at.write("file.txt", "hello");

    // POSIX style
    ucmd.args(&["cf", "posix.tar", "file.txt"]).succeeds();

    // Dash-prefix style
    new_ucmd!()
        .args(&["-cf", "dash.tar", "file.txt"])
        .current_dir(at.as_string())
        .succeeds();

    assert_eq!(
        at.read_bytes("posix.tar").len(),
        at.read_bytes("dash.tar").len()
    );
}

#[test]
fn test_posix_b_matches_dash_prefix_failure() {
    let (at, mut ucmd) = at_and_ucmd!();

    at.write("file.txt", "hello");

    // Dash-prefixed form currently rejects '-b'.
    new_ucmd!()
        .args(&["-cbf", "20", "dash.tar", "file.txt"])
        .current_dir(at.as_string())
        .fails()
        .code_is(64)
        .stderr_contains("unexpected argument '-b'");

    // POSIX keystring form should fail with the same unsupported option.
    ucmd.args(&["cbf", "20", "posix.tar", "file.txt"])
        .fails()
        .code_is(64)
        .stderr_contains("unexpected argument '-b'");
}

// List operation tests

#[test]
fn test_list_single_file() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.write("file.txt", "test content");
    ucmd.args(&["-cf", "archive.tar", "file.txt"]).succeeds();

    new_ucmd!()
        .args(&["-tf", "archive.tar"])
        .current_dir(at.as_string())
        .succeeds()
        .stdout_contains("file.txt");
}

#[test]
fn test_list_multiple_files() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.write("file1.txt", "content1");
    at.write("file2.txt", "content2");
    at.write("file3.txt", "content3");

    ucmd.args(&["-cf", "archive.tar", "file1.txt", "file2.txt", "file3.txt"])
        .succeeds();

    new_ucmd!()
        .args(&["-tf", "archive.tar"])
        .current_dir(at.as_string())
        .succeeds()
        .stdout_contains("file1.txt")
        .stdout_contains("file2.txt")
        .stdout_contains("file3.txt");
}

#[test]
fn test_list_directory() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.mkdir("testdir");
    at.write("testdir/file1.txt", "content1");
    at.mkdir("testdir/subdir");
    at.write("testdir/subdir/file2.txt", "content2");

    ucmd.args(&["-cf", "archive.tar", "testdir"]).succeeds();

    new_ucmd!()
        .args(&["-tf", "archive.tar"])
        .current_dir(at.as_string())
        .succeeds()
        .stdout_contains("testdir")
        .stdout_contains("testdir/file1.txt")
        .stdout_contains("testdir/subdir")
        .stdout_contains("testdir/subdir/file2.txt");
}

#[test]
fn test_list_verbose() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.write("file.txt", "content");
    ucmd.args(&["-cf", "archive.tar", "file.txt"]).succeeds();

    new_ucmd!()
        .args(&["-tvf", "archive.tar"])
        .current_dir(at.as_string())
        .succeeds()
        .stdout_contains("file.txt")
        .stdout_contains("7 "); // verbose output includes file size; absent from plain -t listing
}

#[test]
// chrono reads TZ on Unix only
#[cfg(unix)]
fn test_list_verbose_owner_and_size_columns() {
    // GNU tar shows the numeric ids when the header has no names, and keeps
    // "owner/group size" 19 columns wide, widening it for a longer entry.
    let at = &at_and_ucmd!().0;

    let mut tar_bytes = Vec::new();
    {
        let mut builder = TarRsBuilder::new(&mut tar_bytes);
        for (name, user, group, size) in [
            ("named.txt", "po", "po", 2),
            ("ids.txt", "", "", 200_000),
            ("long.txt", "averyveryverylongusername", "gg", 2),
            ("after.txt", "po", "po", 2),
        ] {
            let mut header = TarRsHeader::new_gnu();
            header.set_mode(0o644);
            header.set_uid(1000);
            header.set_gid(1000);
            header.set_mtime(0);
            header.set_size(size);
            header.set_username(user).unwrap();
            header.set_groupname(group).unwrap();
            header.set_cksum();
            builder
                .append_data(&mut header, name, std::io::repeat(0).take(size))
                .unwrap();
        }
        builder.finish().unwrap();
    }
    at.write_bytes("owners.tar", &tar_bytes);

    new_ucmd!()
        .env("TZ", "UTC0")
        .args(&["-tvf", "owners.tar"])
        .current_dir(at.as_string())
        .succeeds()
        .stdout_only(concat!(
            "-rw-r--r-- po/po             2 1970-01-01 00:00 named.txt\n",
            "-rw-r--r-- 1000/1000    200000 1970-01-01 00:00 ids.txt\n",
            "-rw-r--r-- averyveryverylongusername/gg 2 1970-01-01 00:00 long.txt\n",
            "-rw-r--r-- po/po                        2 1970-01-01 00:00 after.txt\n",
        ));
}

#[test]
fn test_list_verbose_links() {
    let at = &at_and_ucmd!().0;

    let mut tar_bytes = Vec::new();
    {
        let mut builder = TarRsBuilder::new(&mut tar_bytes);
        let mut header = TarRsHeader::new_gnu();
        header.set_mode(0o644);
        header.set_size(5);
        header.set_cksum();
        builder
            .append_data(&mut header, "a.txt", Cursor::new("hello"))
            .unwrap();

        let mut header = TarRsHeader::new_gnu();
        header.set_entry_type(tar_rs_crate::EntryType::Symlink);
        header.set_mode(0o777);
        header.set_size(0);
        builder.append_link(&mut header, "sym", "a.txt").unwrap();

        let mut header = TarRsHeader::new_gnu();
        header.set_entry_type(tar_rs_crate::EntryType::Link);
        header.set_mode(0o644);
        header.set_size(0);
        builder.append_link(&mut header, "hard", "a.txt").unwrap();
        builder.finish().unwrap();
    }
    at.write_bytes("links.tar", &tar_bytes);

    new_ucmd!()
        .args(&["-tvf", "links.tar"])
        .current_dir(at.as_string())
        .succeeds()
        .stdout_contains("\nlrwxrwxrwx ")
        .stdout_contains(" sym -> a.txt\n")
        .stdout_contains("\nhrw-r--r-- ")
        .stdout_contains(" hard link to a.txt\n");
}

#[test]
fn test_list_verbose_directory_of_incremental_backup() {
    let at = &at_and_ucmd!().0;

    let mut tar_bytes = Vec::new();
    {
        let mut builder = TarRsBuilder::new(&mut tar_bytes);
        let mut header = TarRsHeader::new_gnu();
        header.set_entry_type(tar_rs_crate::EntryType::new(b'D'));
        header.set_mode(0o755);
        header.set_size(4);
        builder
            .append_data(&mut header, "dir/", Cursor::new("Yf\0\0"))
            .unwrap();
        builder.finish().unwrap();
    }
    at.write_bytes("backup.tar", &tar_bytes);

    new_ucmd!()
        .args(&["-tvf", "backup.tar"])
        .current_dir(at.as_string())
        .succeeds()
        .stdout_contains("drwxr-xr-x ")
        .stdout_contains(" dir/\n");
}

#[test]
// chrono reads TZ on Unix only
#[cfg(unix)]
fn test_list_verbose_uses_local_time() {
    let at = &at_and_ucmd!().0;

    let mut tar_bytes = Vec::new();
    {
        let mut builder = TarRsBuilder::new(&mut tar_bytes);
        let mut header = TarRsHeader::new_gnu();
        header.set_mode(0o644);
        header.set_size(0);
        header.set_mtime(0);
        header.set_cksum();
        builder
            .append_data(&mut header, "epoch.txt", Cursor::new(""))
            .unwrap();
        builder.finish().unwrap();
    }
    at.write_bytes("epoch.tar", &tar_bytes);

    new_ucmd!()
        .env("TZ", "IST-5:30")
        .args(&["-tvf", "epoch.tar"])
        .current_dir(at.as_string())
        .succeeds()
        .stdout_contains("1970-01-01 05:30 epoch.txt");
}

#[test]
fn test_list_nonexistent_archive() {
    new_ucmd!()
        .args(&["-tf", "nonexistent.tar"])
        .fails()
        .code_is(2)
        .stderr_contains("nonexistent.tar");
}

#[test]
fn test_list_conflicts_with_create() {
    new_ucmd!()
        .args(&["-ctf", "archive.tar", "file.txt"])
        .fails()
        .code_is(2)
        .stderr_contains("cannot be used with");
}

#[test]
fn test_list_conflicts_with_extract() {
    new_ucmd!()
        .args(&["-xtf", "archive.tar"])
        .fails()
        .code_is(2)
        .stderr_contains("cannot be used with");
}

// stdin/stdout (-f -) tests

#[test]
fn test_create_to_stdout() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.write("file.txt", "hello");

    let result = ucmd.args(&["-cf", "-", "file.txt"]).succeeds();
    let bytes = result.stdout();
    // A tar archive is at least two blocks: one header + two end-of-archive blocks
    assert!(
        bytes.len() >= TAR_BLOCK_SIZE,
        "stdout should contain tar data (got {} bytes)",
        bytes.len()
    );
    // The first 100 bytes of a tar header are the file name
    let header_prefix = std::str::from_utf8(&bytes[..100]).unwrap_or("");
    assert!(
        header_prefix.contains("file.txt"),
        "tar header should contain filename"
    );
}

#[test]
fn test_create_verbose_to_stdout_keeps_stdout_as_tar_data() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.write("file.txt", "hello");

    let result = ucmd.args(&["-cvf", "-", "file.txt"]).succeeds();
    let bytes = result.stdout();
    let header_prefix = std::str::from_utf8(&bytes[..100]).unwrap_or("");

    assert!(
        bytes.len() >= TAR_BLOCK_SIZE,
        "stdout should contain tar data (got {} bytes)",
        bytes.len()
    );
    assert!(
        header_prefix.contains("file.txt"),
        "tar header should contain filename"
    );
    assert_eq!(&bytes[..8], b"file.txt");
    assert_eq!(
        bytes[8], 0,
        "stdout should not contain verbose output prefix"
    );
}

#[test]
fn test_create_absolute_path_to_stdout_uses_stderr_for_normalization_notice() {
    let (at, mut ucmd) = at_and_ucmd!();

    let mut file_abs_path = PathBuf::from(at.root_dir_resolved());
    file_abs_path.push("file1.txt");

    at.write(&file_abs_path.display().to_string(), "content1");

    let result = ucmd
        .args(&["-cf", "-", &file_abs_path.display().to_string()])
        .succeeds();
    result.stderr_contains("Removing leading");
    let bytes = result.stdout();
    let header_prefix = std::str::from_utf8(&bytes[..100]).unwrap_or("");

    assert!(
        bytes.len() >= TAR_BLOCK_SIZE,
        "stdout should contain tar data (got {} bytes)",
        bytes.len()
    );
    assert!(
        !header_prefix.contains("Removing leading"),
        "stdout should not contain normalization notices"
    );
}

#[test]
fn test_list_from_stdin() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.write("file.txt", "hello");

    // Create archive to a file in the same sandbox
    new_ucmd!()
        .args(&["-cf", &at.plus_as_string("archive.tar"), "file.txt"])
        .current_dir(at.as_string())
        .succeeds();

    let archive_bytes = at.read_bytes("archive.tar");
    ucmd.args(&["-tf", "-"])
        .pipe_in(archive_bytes)
        .succeeds()
        .stdout_contains("file.txt");
}

#[test]
fn test_extract_from_stdin() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.write("file.txt", "hello world");

    // Create archive to a file in the same sandbox
    new_ucmd!()
        .args(&["-cf", &at.plus_as_string("archive.tar"), "file.txt"])
        .current_dir(at.as_string())
        .succeeds();

    at.remove("file.txt");

    let archive_bytes = at.read_bytes("archive.tar");
    ucmd.args(&["-xf", "-"]).pipe_in(archive_bytes).succeeds();

    assert_eq!(at.read("file.txt"), "hello world");
}

#[test]
fn test_gzip_verbose_stdio_roundtrip() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.write("stdio-gzip.txt", "gzip through stdio");

    let result = ucmd.args(&["-zcvf", "-", "stdio-gzip.txt"]).succeeds();
    result.stderr_contains("stdio-gzip.txt");
    let archive_bytes = result.stdout().to_vec();
    assert_eq!(&archive_bytes[..2], &[0x1f, 0x8b]);

    new_ucmd!()
        .args(&["-tf", "-"])
        .pipe_in(archive_bytes.clone())
        .current_dir(at.as_string())
        .succeeds()
        .stdout_contains("stdio-gzip.txt");

    at.remove("stdio-gzip.txt");

    new_ucmd!()
        .args(&["-xf", "-"])
        .pipe_in(archive_bytes)
        .current_dir(at.as_string())
        .succeeds();

    assert_eq!(at.read("stdio-gzip.txt"), "gzip through stdio");
}

// Gzip-compressed archive tests

#[test]
fn test_extract_gzip_archive() {
    let (at, _ucmd) = at_and_ucmd!();

    // Build a .tar.gz in memory: tar containing one file, then gzip-compress it
    let mut tar_bytes = Vec::new();
    {
        let mut builder = tar_rs_crate::Builder::new(&mut tar_bytes);
        let content = b"hello from gzip";
        let mut header = tar_rs_crate::Header::new_gnu();
        header.set_path("gzfile.txt").unwrap();
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append(&header, &content[..]).unwrap();
        builder.finish().unwrap();
    }

    // Gzip-compress the tar bytes
    let mut gz_bytes = Vec::new();
    {
        let mut encoder =
            flate2::write::GzEncoder::new(&mut gz_bytes, flate2::Compression::default());
        encoder.write_all(&tar_bytes).unwrap();
        encoder.finish().unwrap();
    }

    at.write_bytes("archive.tar.gz", &gz_bytes);

    // Extract using our tar implementation
    new_ucmd!()
        .arg("-xf")
        .arg(at.plus("archive.tar.gz"))
        .current_dir(at.as_string())
        .succeeds();

    assert!(at.file_exists("gzfile.txt"));
    assert_eq!(at.read("gzfile.txt"), "hello from gzip");
}

#[test]
fn test_extract_gzip_archive_with_explicit_flag() {
    let (at, _ucmd) = at_and_ucmd!();

    let mut tar_bytes = Vec::new();
    {
        let mut builder = tar_rs_crate::Builder::new(&mut tar_bytes);
        let content = b"hello from explicit gzip";
        let mut header = tar_rs_crate::Header::new_gnu();
        header.set_path("explicit-gzfile.txt").unwrap();
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append(&header, &content[..]).unwrap();
        builder.finish().unwrap();
    }

    let mut gz_bytes = Vec::new();
    {
        let mut encoder =
            flate2::write::GzEncoder::new(&mut gz_bytes, flate2::Compression::default());
        encoder.write_all(&tar_bytes).unwrap();
        encoder.finish().unwrap();
    }

    at.write_bytes("archive.tar.gz", &gz_bytes);

    new_ucmd!()
        .args(&["-zxf", &at.plus_as_string("archive.tar.gz")])
        .current_dir(at.as_string())
        .succeeds();

    assert!(at.file_exists("explicit-gzfile.txt"));
    assert_eq!(at.read("explicit-gzfile.txt"), "hello from explicit gzip");
}

#[test]
fn test_create_gzip_archive() {
    let (at, mut ucmd) = at_and_ucmd!();

    at.write("file1.txt", "test content");

    ucmd.args(&["-zcf", "archive.tar.gz", "file1.txt"])
        .succeeds()
        .no_output();

    let mut decoder =
        flate2::read::GzDecoder::new(std::io::Cursor::new(at.read_bytes("archive.tar.gz")));
    let mut decoded = Vec::new();
    std::io::Read::read_to_end(&mut decoder, &mut decoded).unwrap();

    let mut archive = tar_rs_crate::Archive::new(std::io::Cursor::new(decoded));
    let mut entries = archive.entries().unwrap();
    let mut entry = entries.next().unwrap().unwrap();
    let mut contents = String::new();
    std::io::Read::read_to_string(&mut entry, &mut contents).unwrap();

    assert_eq!(entry.path().unwrap().to_str(), Some("file1.txt"));
    assert_eq!(contents, "test content");
    assert!(entries.next().is_none());
}

#[test]
fn test_gzip_roundtrip() {
    let (at, mut ucmd) = at_and_ucmd!();

    at.write("roundtrip.txt", "roundtrip gzip content");

    ucmd.args(&["-zcf", "archive.tar.gz", "roundtrip.txt"])
        .succeeds()
        .no_output();

    at.remove("roundtrip.txt");

    new_ucmd!()
        .args(&["-xf", &at.plus_as_string("archive.tar.gz")])
        .current_dir(at.as_string())
        .succeeds()
        .no_output();

    assert!(at.file_exists("roundtrip.txt"));
    assert_eq!(at.read("roundtrip.txt"), "roundtrip gzip content");
}

#[test]
fn test_list_gzip_archive() {
    let (at, _ucmd) = at_and_ucmd!();

    // Build a .tar.gz in memory
    let mut tar_bytes = Vec::new();
    {
        let mut builder = tar_rs_crate::Builder::new(&mut tar_bytes);
        let content = b"list test content";
        let mut header = tar_rs_crate::Header::new_gnu();
        header.set_path("listed.txt").unwrap();
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append(&header, &content[..]).unwrap();
        builder.finish().unwrap();
    }

    let mut gz_bytes = Vec::new();
    {
        let mut encoder =
            flate2::write::GzEncoder::new(&mut gz_bytes, flate2::Compression::default());
        encoder.write_all(&tar_bytes).unwrap();
        encoder.finish().unwrap();
    }

    at.write_bytes("archive.tar.gz", &gz_bytes);

    new_ucmd!()
        .args(&["-tf", &at.plus_as_string("archive.tar.gz")])
        .succeeds()
        .stdout_contains("listed.txt");
}

#[test]
fn test_list_gzip_archive_with_explicit_flag() {
    let (at, _ucmd) = at_and_ucmd!();

    let mut tar_bytes = Vec::new();
    {
        let mut builder = tar_rs_crate::Builder::new(&mut tar_bytes);
        let content = b"explicit gzip";
        let mut header = tar_rs_crate::Header::new_gnu();
        header.set_path("explicit.txt").unwrap();
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append(&header, &content[..]).unwrap();
        builder.finish().unwrap();
    }

    let mut gz_bytes = Vec::new();
    {
        let mut encoder =
            flate2::write::GzEncoder::new(&mut gz_bytes, flate2::Compression::default());
        encoder.write_all(&tar_bytes).unwrap();
        encoder.finish().unwrap();
    }

    at.write_bytes("archive.tar.gz", &gz_bytes);

    new_ucmd!()
        .args(&["-ztf", &at.plus_as_string("archive.tar.gz")])
        .succeeds()
        .stdout_contains("explicit.txt");
}

#[test]
fn test_extract_invalid_gzip_archive_fails() {
    let (at, mut ucmd) = at_and_ucmd!();

    at.write("invalid.tar.gz", "definitely not gzip");

    ucmd.args(&["-xf", "invalid.tar.gz"]).fails().code_is(2);
}

// A file that changes while it is archived

/// Checks that the archive is valid when `change` modifies `f` while it is read.
fn check_file_changed_while_read(change: impl FnOnce(std::fs::File), message: &str) {
    // More than the pipe and the buffers hold, so tar cannot have read all of it.
    const SIZE: usize = 4 * 1024 * 1024;

    let (at, mut ucmd) = at_and_ucmd!();
    at.write_bytes("f", &vec![b'x'; SIZE]);
    at.write("z", "z");
    // Not append mode, which cannot shrink a file on Windows.
    let open = || {
        std::fs::OpenOptions::new()
            .write(true)
            .open(at.plus("f"))
            .unwrap()
    };
    // An old time, so that any change to the file moves it.
    open().set_modified(std::time::UNIX_EPOCH).unwrap();

    let mut child = ucmd
        .args(&["-cvf", "-", "f", "z"])
        .set_stdout(Stdio::piped())
        .run_no_wait();
    let mut archive = child.stdout_exact_bytes(TAR_BLOCK_SIZE);
    let mut file = open();
    file.seek(SeekFrom::End(0)).unwrap();
    change(file);
    let result = child.wait().unwrap();
    result
        .code_is(1)
        .stderr_is(format!("f\ntarapp{EXE_SUFFIX}: {message}\nz\n"));
    archive.extend_from_slice(result.stdout());
    at.write_bytes("archive.tar", &archive);

    let listing = new_ucmd!()
        .args(&["-tvf", "archive.tar"])
        .current_dir(at.as_string())
        .succeeds();
    let members: Vec<_> = listing
        .stdout_str()
        .lines()
        .map(|line| {
            let columns: Vec<_> = line.split_whitespace().collect();
            (columns[2], columns[columns.len() - 1])
        })
        .collect();
    assert_eq!(members, [(SIZE.to_string().as_str(), "f"), ("1", "z")]);
}

#[test]
fn test_create_file_grows_while_read() {
    // A whole header, which would be read back as one more member.
    let mut header = TarRsHeader::new_gnu();
    header.set_path("injected").unwrap();
    header.set_size(0);
    header.set_cksum();
    check_file_changed_while_read(
        |mut file| file.write_all(header.as_bytes()).unwrap(),
        "f: file changed as we read it",
    );
}

#[test]
fn test_create_file_shrinks_while_read() {
    check_file_changed_while_read(
        |file| file.set_len(3 * 1024 * 1024).unwrap(),
        "f: File shrank by 1048576 bytes; padding with zeros",
    );
    check_file_changed_while_read(
        |file| file.set_len(4 * 1024 * 1024 - 1).unwrap(),
        "f: File shrank by 1 byte; padding with zeros",
    );
}

#[test]
fn test_create_file_modified_while_read_keeps_its_size() {
    check_file_changed_while_read(
        |mut file| {
            file.rewind().unwrap();
            file.write_all(b"y").unwrap();
        },
        "f: file changed as we read it",
    );
}

// --one-top-level tests

#[test]
fn test_extract_one_top_level_explicit_and_deduced() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.write("a.txt", "alpha");
    at.mkdir("dir");
    at.write("dir/b.txt", "beta");

    ucmd.args(&["-cf", "release.tar.gz", "-z", "a.txt", "dir"])
        .succeeds();

    // Auto-deduce from compressed archive name `release.tar.gz` -> `release/`.
    at.mkdir("out_auto");
    new_ucmd!()
        .current_dir(at.plus_as_string("out_auto"))
        .args(&["-xf", "../release.tar.gz", "--one-top-level"])
        .succeeds();
    assert_eq!(at.read("out_auto/release/a.txt"), "alpha");
    assert_eq!(at.read("out_auto/release/dir/b.txt"), "beta");

    // Explicit nested directory with trailing slash and verbose output (original member names).
    at.mkdir("out_custom");
    new_ucmd!()
        .current_dir(at.plus_as_string("out_custom"))
        .args(&["-xvf", "../release.tar.gz", "--one-top-level=sub/custom/"])
        .succeeds()
        .stdout_contains("a.txt")
        .stdout_does_not_contain("sub/custom/a.txt");
    assert_eq!(at.read("out_custom/sub/custom/a.txt"), "alpha");
    assert_eq!(at.read("out_custom/sub/custom/dir/b.txt"), "beta");
}

#[test]
fn test_extract_one_top_level_avoids_double_nesting_per_member() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.mkdir_all("src/foo");
    at.write("src/foo/inside.txt", "in");
    at.mkdir_all("src/foo_extra");
    at.write("src/foo_extra/other.txt", "other");
    at.write("src/loose.txt", "loose");

    // Create archive with `./foo/inside.txt`, `foo_extra/other.txt`, and `loose.txt`.
    ucmd.current_dir(at.plus_as_string("src"))
        .args(&["-cf", "../foo.tar", "./foo", "foo_extra", "loose.txt"])
        .succeeds();

    at.mkdir("out");
    new_ucmd!()
        .current_dir(at.plus_as_string("out"))
        .args(&["-xf", "../foo.tar", "--one-top-level"])
        .succeeds();

    // `./foo/inside.txt` already starts with `foo`, so it is not nested under `foo/foo/`.
    assert_eq!(at.read("out/foo/inside.txt"), "in");
    assert!(!at.dir_exists("out/foo/foo"));
    // `foo_extra/` is a different component name, and `loose.txt` has no `foo/` prefix.
    assert_eq!(at.read("out/foo/foo_extra/other.txt"), "other");
    assert_eq!(at.read("out/foo/loose.txt"), "loose");
}

#[test]
fn test_extract_one_top_level_empty_dot_and_empty_archive() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.write("a.txt", "alpha");
    ucmd.args(&["-cf", "plain", "a.txt"]).succeeds();

    // Explicit `--one-top-level=` or `--one-top-level=.` extracts into `.`, even without a suffix.
    at.mkdir("out_empty");
    new_ucmd!()
        .current_dir(at.plus_as_string("out_empty"))
        .args(&["-xf", "../plain", "--one-top-level="])
        .succeeds();
    assert_eq!(at.read("out_empty/a.txt"), "alpha");

    at.mkdir("out_dot");
    new_ucmd!()
        .current_dir(at.plus_as_string("out_dot"))
        .args(&["-xf", "../plain", "--one-top-level=."])
        .succeeds();
    assert_eq!(at.read("out_dot/a.txt"), "alpha");

    // An empty archive does not create the top-level directory.
    at.write("empty_list", "");
    new_ucmd!()
        .current_dir(at.as_string())
        .args(&["-cf", "empty.tar", "-T", "empty_list"])
        .succeeds();
    at.mkdir("out_empty_arch");
    new_ucmd!()
        .current_dir(at.plus_as_string("out_empty_arch"))
        .args(&["-xf", "../empty.tar", "--one-top-level=should_not_exist"])
        .succeeds();
    assert!(!at.dir_exists("out_empty_arch/should_not_exist"));
}

#[test]
fn test_extract_one_top_level_errors_and_conflicts() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.write("a.txt", "alpha");
    ucmd.args(&["-cf", "plain", "a.txt"]).succeeds();
    new_ucmd!()
        .current_dir(at.as_string())
        .args(&["-cf", "ok.tar", "a.txt"])
        .succeeds();

    // Cannot deduce from plain name, stdin `-`, or `.tar` (even with -c / -t).
    for args in [
        &["-xf", "plain", "--one-top-level"][..],
        &["-xf", "-", "--one-top-level"][..],
        &["-tf", "plain", "--one-top-level"][..],
        &["-cf", "plain2", "--one-top-level", "a.txt"][..],
    ] {
        new_ucmd!()
            .current_dir(at.as_string())
            .args(args)
            .fails()
            .code_is(2)
            .stderr_contains("Cannot deduce top-level directory name")
            .stderr_does_not_contain("not recoverable");
    }

    // Conflicts with -P / --absolute-names.
    new_ucmd!()
        .current_dir(at.as_string())
        .args(&["-xPf", "ok.tar", "--one-top-level=custom"])
        .fails()
        .code_is(2)
        .stderr_contains("cannot be used with");

    // Extracting into an existing regular file fails with exit 2.
    at.mkdir("out_file");
    at.write("out_file/custom", "blocker");
    new_ucmd!()
        .current_dir(at.plus_as_string("out_file"))
        .args(&["-xf", "../ok.tar", "--one-top-level=custom"])
        .fails()
        .code_is(2);
}

#[cfg(unix)]
#[test]
fn test_extract_one_top_level_preserves_read_only_dir() {
    use std::os::unix::fs::PermissionsExt;

    let (at, mut ucmd) = at_and_ucmd!();
    at.mkdir_all("src/ro");
    at.write("src/ro/file.txt", "secret");
    std::fs::set_permissions(at.plus("src/ro"), std::fs::Permissions::from_mode(0o555)).unwrap();

    ucmd.current_dir(at.plus_as_string("src"))
        .args(&["-cf", "../ro.tar", "ro"])
        .succeeds();
    std::fs::set_permissions(at.plus("src/ro"), std::fs::Permissions::from_mode(0o755)).unwrap();

    at.mkdir("out");
    new_ucmd!()
        .current_dir(at.plus_as_string("out"))
        .args(&["-xf", "../ro.tar", "--one-top-level=wrapped"])
        .succeeds();

    assert_eq!(at.read("out/wrapped/ro/file.txt"), "secret");
    let mode = std::fs::metadata(at.plus("out/wrapped/ro"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o555);
    std::fs::set_permissions(
        at.plus("out/wrapped/ro"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
}

#[cfg(unix)]
#[test]
fn test_extract_one_top_level_refuses_symlink_escape() {
    use std::os::unix::fs::symlink;

    let (at, _ucmd) = at_and_ucmd!();
    at.mkdir("outside");

    // Archive containing a symlink named after the top-level directory (`evil -> outside`)
    // followed by a regular file `x` that would otherwise unpack into `evil/x`.
    let mut tar_bytes = Vec::new();
    {
        let mut builder = tar_rs_crate::Builder::new(&mut tar_bytes);

        let mut link_hdr = tar_rs_crate::Header::new_gnu();
        link_hdr.set_entry_type(tar_rs_crate::EntryType::Symlink);
        link_hdr.set_mode(0o777);
        link_hdr.set_size(0);
        link_hdr.set_cksum();
        builder
            .append_link(&mut link_hdr, "evil", at.plus("outside"))
            .unwrap();

        let data = b"escaped";
        let mut file_hdr = tar_rs_crate::Header::new_gnu();
        file_hdr.set_mode(0o644);
        file_hdr.set_size(data.len() as u64);
        file_hdr.set_cksum();
        builder.append_data(&mut file_hdr, "x", &data[..]).unwrap();

        builder.finish().unwrap();
    }
    at.write_bytes("evil.tar", &tar_bytes);

    at.mkdir("ext");
    new_ucmd!()
        .current_dir(at.plus_as_string("ext"))
        .args(&["-xf", "../evil.tar", "--one-top-level"])
        .fails()
        .code_is(2);
    assert!(!at.file_exists("outside/x"));

    // Also refuse when `--one-top-level=evil/` has a trailing slash.
    at.mkdir("ext_slash");
    new_ucmd!()
        .current_dir(at.plus_as_string("ext_slash"))
        .args(&["-xf", "../evil.tar", "--one-top-level=evil/"])
        .fails()
        .code_is(2);
    assert!(!at.file_exists("outside/x"));

    // Also refuse a pre-existing symlink at the top-level directory.
    at.write("ok.txt", "safe");
    new_ucmd!()
        .current_dir(at.as_string())
        .args(&["-cf", "ok.tar", "ok.txt"])
        .succeeds();
    at.mkdir("ext_pre");
    symlink(at.plus("outside"), at.plus("ext_pre/ok")).unwrap();
    new_ucmd!()
        .current_dir(at.plus_as_string("ext_pre"))
        .args(&["-xf", "../ok.tar", "--one-top-level"])
        .fails()
        .code_is(2);
    assert!(!at.file_exists("outside/ok.txt"));
}

#[cfg(unix)]
#[test]
fn test_extract_one_top_level_mixed_hard_links() {
    use std::os::unix::fs::MetadataExt;

    let (at, _ucmd) = at_and_ucmd!();

    // Case 1: `foo/a` (already under `foo`) and `b` hard-linked to `foo/a`.
    let mut tar_a = Vec::new();
    {
        let mut builder = tar_rs_crate::Builder::new(&mut tar_a);

        let data = b"shared-a";
        let mut file_hdr = tar_rs_crate::Header::new_gnu();
        file_hdr.set_mode(0o644);
        file_hdr.set_size(data.len() as u64);
        file_hdr.set_cksum();
        builder
            .append_data(&mut file_hdr, "foo/a", &data[..])
            .unwrap();

        let mut link_hdr = tar_rs_crate::Header::new_gnu();
        link_hdr.set_entry_type(tar_rs_crate::EntryType::Link);
        link_hdr.set_mode(0o644);
        link_hdr.set_size(0);
        link_hdr.set_cksum();
        builder.append_link(&mut link_hdr, "b", "foo/a").unwrap();

        builder.finish().unwrap();
    }
    at.write_bytes("foo.tar", &tar_a);

    at.mkdir("ext1");
    new_ucmd!()
        .current_dir(at.plus_as_string("ext1"))
        .args(&["-xf", "../foo.tar", "--one-top-level"])
        .succeeds();
    assert_eq!(at.read("ext1/foo/a"), "shared-a");
    assert_eq!(at.read("ext1/foo/b"), "shared-a");
    let meta_a = std::fs::metadata(at.plus("ext1/foo/a")).unwrap();
    let meta_b = std::fs::metadata(at.plus("ext1/foo/b")).unwrap();
    assert_eq!((meta_a.dev(), meta_a.ino()), (meta_b.dev(), meta_b.ino()));

    // Case 2: `a` (placed under `foo/a`) and `foo/b` hard-linked to `a`.
    let mut tar_b = Vec::new();
    {
        let mut builder = tar_rs_crate::Builder::new(&mut tar_b);

        let data = b"shared-b";
        let mut file_hdr = tar_rs_crate::Header::new_gnu();
        file_hdr.set_mode(0o644);
        file_hdr.set_size(data.len() as u64);
        file_hdr.set_cksum();
        builder.append_data(&mut file_hdr, "a", &data[..]).unwrap();

        let mut link_hdr = tar_rs_crate::Header::new_gnu();
        link_hdr.set_entry_type(tar_rs_crate::EntryType::Link);
        link_hdr.set_mode(0o644);
        link_hdr.set_size(0);
        link_hdr.set_cksum();
        builder.append_link(&mut link_hdr, "foo/b", "a").unwrap();

        builder.finish().unwrap();
    }
    at.write_bytes("mixed2.tar", &tar_b);

    at.mkdir("ext2");
    new_ucmd!()
        .current_dir(at.plus_as_string("ext2"))
        .args(&["-xf", "../mixed2.tar", "--one-top-level=foo"])
        .succeeds();
    assert_eq!(at.read("ext2/foo/a"), "shared-b");
    assert_eq!(at.read("ext2/foo/b"), "shared-b");
    let meta_a2 = std::fs::metadata(at.plus("ext2/foo/a")).unwrap();
    let meta_b2 = std::fs::metadata(at.plus("ext2/foo/b")).unwrap();
    assert_eq!(
        (meta_a2.dev(), meta_a2.ino()),
        (meta_b2.dev(), meta_b2.ino())
    );
}
