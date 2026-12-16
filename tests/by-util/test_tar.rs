// This file is part of the uutils tar package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

use std::io::{Cursor, Read, Write};
use std::path::{self, PathBuf};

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

/// One entry of a `tar -tvf` listing.
#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
struct ListedEntry {
    /// The type and permissions, such as `drwxr-x---`
    mode: String,
    /// `owner/group`: names, or numeric IDs for an entry without names
    owner: String,
    size: u64,
    /// The mtime to the minute
    mtime: String,
    /// The member name, then ` -> target` for a symlink
    name: String,
}

/// The entries that `tar -tvf` lists for `archive` in UTC, sorted by name.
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

/// `secs` after the epoch as [`list_verbose`] shows it: to the minute, in UTC.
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

/// The error names the socket, not the directory holding it.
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

/// Without --sparse, GNU tar archives a sparse file as a regular file.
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

    let (at, mut ucmd) = at_and_ucmd!();
    at.mkdir("out");

    let mut tar_bytes = Vec::new();
    {
        let mut builder = TarRsBuilder::new(&mut tar_bytes);
        let mut header = TarRsHeader::new_gnu();
        header.set_entry_type(tar_rs_crate::EntryType::Directory);
        header.set_mode(0o555);
        header.set_size(0);
        builder
            .append_data(&mut header, "locked/", std::io::empty())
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
        .succeeds();

    assert_eq!(at.read("out/locked/f"), "x");
    let mode = at.metadata("out/locked").permissions().mode();
    // Restore write permission so the test directory can be cleaned up
    at.set_mode("out/locked", 0o755);
    assert_eq!(mode & 0o777, 0o555);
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

// --owner and --group: expected values were checked with GNU tar 1.35 (LANG=C)

/// The (uid, gid, user name, group name) of each entry of an uncompressed archive.
fn entry_owners(archive: Vec<u8>) -> Vec<(u64, u64, String, String)> {
    let mut archive = TarRsArchive::new(Cursor::new(archive));
    archive
        .entries()
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let header = entry.header();
            (
                header.uid().unwrap(),
                header.gid().unwrap(),
                header.username().unwrap().unwrap_or("").to_string(),
                header.groupname().unwrap().unwrap_or("").to_string(),
            )
        })
        .collect()
}

#[test]
fn test_owner_and_group_name_with_id() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.write("file.txt", "data");

    ucmd.args(&[
        "-cf",
        "archive.tar",
        "--owner=nosuchuser:7",
        "--group=nosuchgroup:9",
        "file.txt",
    ])
    .succeeds()
    .no_output();

    assert_eq!(
        entry_owners(at.read_bytes("archive.tar")),
        [(7, 9, "nosuchuser".into(), "nosuchgroup".into())]
    );
}

#[test]
fn test_owner_and_group_space_separated_as_dpkg_deb() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.write("file.txt", "data");

    ucmd.args(&[
        "-cf",
        "archive.tar",
        "--owner",
        "root:0",
        "--group",
        "root:0",
        "file.txt",
    ])
    .succeeds()
    .no_output();

    assert_eq!(
        entry_owners(at.read_bytes("archive.tar")),
        [(0, 0, "root".into(), "root".into())]
    );
}

// Reads the file's own uid/gid, which only Unix has.
#[cfg(unix)]
#[test]
fn test_owner_name_looks_up_id() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.write("file.txt", "data");
    let file_gid = u64::from(std::os::unix::fs::MetadataExt::gid(
        &at.metadata("file.txt"),
    ));

    ucmd.args(&["-cf", "archive.tar", "--owner=root", "file.txt"])
        .succeeds();

    // "root" is uid 0 on every Unix system; the group is left as the file's own.
    let owners = entry_owners(at.read_bytes("archive.tar"));
    assert_eq!(owners.len(), 1);
    assert_eq!((owners[0].0, owners[0].2.as_str()), (0, "root"));
    assert_eq!(owners[0].1, file_gid);
}

// The name of uid 0 comes from the Unix user database, so only Unix has it.
#[cfg(unix)]
#[test]
fn test_owner_id_looks_up_name() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.write("file.txt", "data");

    ucmd.args(&["-cf", "archive.tar", "--owner=0", "file.txt"])
        .succeeds();

    let owners = entry_owners(at.read_bytes("archive.tar"));
    assert_eq!((owners[0].0, owners[0].2.as_str()), (0, "root"));
}

// Without the Unix user database an ID keeps its number and has no name.
#[cfg(not(unix))]
#[test]
fn test_owner_id_has_no_name_without_unix_database() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.write("file.txt", "data");

    ucmd.args(&["-cf", "archive.tar", "--owner=0", "file.txt"])
        .succeeds();

    let owners = entry_owners(at.read_bytes("archive.tar"));
    assert_eq!((owners[0].0, owners[0].2.as_str()), (0, ""));
}

// Reads the file's own uid/gid, which only Unix has.
#[cfg(unix)]
#[test]
fn test_owner_unknown_name_keeps_file_id() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.write("file.txt", "data");
    let file_uid = u64::from(std::os::unix::fs::MetadataExt::uid(
        &at.metadata("file.txt"),
    ));

    ucmd.args(&["-cf", "archive.tar", "--owner=nosuchuser_zz", "file.txt"])
        .succeeds();

    let owners = entry_owners(at.read_bytes("archive.tar"));
    assert_eq!(owners[0].0, file_uid);
    assert_eq!(owners[0].2, "nosuchuser_zz");
}

// Reads the file's own uid/gid, which only Unix has.
#[cfg(unix)]
#[test]
fn test_owner_plus_sign_is_a_name_not_an_id() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.write("file.txt", "data");
    let file_uid = u64::from(std::os::unix::fs::MetadataExt::uid(
        &at.metadata("file.txt"),
    ));

    // Without a colon, only digits are an ID: "+5" is a name that does not exist.
    ucmd.args(&["-cf", "archive.tar", "--owner=+5", "file.txt"])
        .succeeds();

    let owners = entry_owners(at.read_bytes("archive.tar"));
    assert_eq!((owners[0].0, owners[0].2.as_str()), (file_uid, "+5"));
}

// Reads the file's own uid/gid, which only Unix has.
#[cfg(unix)]
#[test]
fn test_owner_value_may_start_with_hyphen() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.write("file.txt", "data");
    let file_uid = u64::from(std::os::unix::fs::MetadataExt::uid(
        &at.metadata("file.txt"),
    ));

    ucmd.args(&["-cf", "archive.tar", "--owner", "-1", "file.txt"])
        .succeeds();

    let owners = entry_owners(at.read_bytes("archive.tar"));
    assert_eq!((owners[0].0, owners[0].2.as_str()), (file_uid, "-1"));
}

#[test]
fn test_owner_repeated_value_keeps_name_of_earlier_value() {
    // As GNU tar: a later value that gives only an ID keeps the earlier name.
    for (values, expected) in [
        (["--owner=nosuchuser:7", "--owner=:5"], (5, "nosuchuser")),
        (["--owner=nosuchuser:7", "--owner=other:5"], (5, "other")),
    ] {
        let (at, mut ucmd) = at_and_ucmd!();
        at.write("file.txt", "data");

        ucmd.args(&["-cf", "archive.tar", values[0], values[1], "file.txt"])
            .succeeds();

        let owners = entry_owners(at.read_bytes("archive.tar"));
        assert_eq!((owners[0].0, owners[0].2.as_str()), expected, "{values:?}");
    }
}

#[test]
fn test_owner_numeric_id_above_32_bits_is_base_256() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.write("file.txt", "data");

    // 2^31 does not fit in the octal uid field, so GNU tar writes it in base 256.
    ucmd.args(&["-cf", "archive.tar", "--owner=:2147483648", "file.txt"])
        .succeeds();

    let archive = at.read_bytes("archive.tar");
    assert_eq!(
        &archive[108..116],
        b"\x80\x00\x00\x00\x80\x00\x00\x00",
        "uid field"
    );
    assert_eq!(entry_owners(archive)[0].2, "");
}

#[test]
fn test_owner_colon_id_allows_leading_space_and_plus() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.write("file.txt", "data");

    ucmd.args(&["-cf", "archive.tar", "--owner=root: +7", "file.txt"])
        .succeeds();

    let owners = entry_owners(at.read_bytes("archive.tar"));
    assert_eq!((owners[0].0, owners[0].2.as_str()), (7, "root"));
}

#[test]
fn test_owner_name_is_cut_to_31_bytes() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.write("file.txt", "data");
    let long_name = "a".repeat(40);

    ucmd.args(&[
        "-cf",
        "archive.tar",
        &format!("--owner={long_name}:7"),
        "file.txt",
    ])
    .succeeds();

    let owners = entry_owners(at.read_bytes("archive.tar"));
    assert_eq!(
        (owners[0].0, owners[0].2.as_str()),
        (7, "a".repeat(31).as_str())
    );
}

// Reads the file's own uid, which only Unix has.
#[cfg(unix)]
#[test]
fn test_owner_empty_value_keeps_file_id_and_clears_name() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.write("file.txt", "data");
    let file_uid = u64::from(std::os::unix::fs::MetadataExt::uid(
        &at.metadata("file.txt"),
    ));

    ucmd.args(&["-cf", "archive.tar", "--owner=", "file.txt"])
        .succeeds();

    let owners = entry_owners(at.read_bytes("archive.tar"));
    assert_eq!((owners[0].0, owners[0].2.as_str()), (file_uid, ""));
}

#[test]
fn test_owner_applies_to_directories_and_symlinks() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.mkdir("dir");
    at.write("dir/inner", "data");
    at.symlink_file("inner", "dir/link");

    ucmd.args(&["-cf", "archive.tar", "--owner=nosuchuser:7", "dir"])
        .succeeds();

    let owners = entry_owners(at.read_bytes("archive.tar"));
    assert_eq!(owners.len(), 3, "{owners:?}");
    for (uid, _, name, _) in owners {
        assert_eq!((uid, name.as_str()), (7, "nosuchuser"));
    }
}

#[test]
fn test_owner_and_group_invalid_id_is_fatal_and_writes_no_archive() {
    for (option, message) in [
        ("--owner=root:abc", "abc: Invalid owner or group ID"),
        (
            "--owner=root:4294967296",
            "4294967296: Invalid owner or group ID",
        ),
        ("--owner=root:", ": Invalid owner or group ID"),
        ("--owner=:", ": Invalid owner or group ID"),
        ("--owner=a:b:7", r"b\:7: Invalid owner or group ID"),
        ("--owner=root:a\\b", r"a\\b: Invalid owner or group ID"),
        ("--owner=root:+", "+: Invalid owner or group ID"),
        ("--group=:abc", "abc: Invalid owner or group ID"),
        ("--group=root:-1", "-1: Invalid owner or group ID"),
    ] {
        let (at, mut ucmd) = at_and_ucmd!();
        at.write("file.txt", "data");

        ucmd.args(&["-cf", "archive.tar", option, "file.txt"])
            .fails()
            .code_is(2)
            .stderr_contains(message);
        assert!(
            !at.file_exists("archive.tar"),
            "{option} created an archive"
        );
    }
}

#[test]
fn test_owner_invalid_id_is_checked_in_every_mode() {
    new_ucmd!()
        .args(&["-t", "--owner=root:abc", "-f", "missing.tar"])
        .fails()
        .code_is(2)
        .stderr_contains("abc: Invalid owner or group ID")
        .stderr_does_not_contain("Cannot open");
}

#[test]
fn test_owner_without_value_is_usage_error() {
    let (at, mut ucmd) = at_and_ucmd!();
    at.write("file.txt", "data");

    ucmd.args(&["-cf", "archive.tar", "--owner"])
        .fails()
        .code_is(64)
        .stderr_contains("a value is required for '--owner")
        .stderr_does_not_contain("unexpected argument");
    assert!(!at.file_exists("archive.tar"));
}
