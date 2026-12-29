// This file is part of the uutils tar package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

use super::*;
use std::ffi::OsString;
use std::fs;
use tempfile::tempdir;

// --- is_posix_keystring ---

#[test]
fn test_keystring_create() {
    assert!(is_posix_keystring("c"));
    assert!(is_posix_keystring("cf"));
    assert!(is_posix_keystring("cvf"));
    assert!(is_posix_keystring("cv"));
}

#[test]
fn test_keystring_extract() {
    assert!(is_posix_keystring("x"));
    assert!(is_posix_keystring("xf"));
    assert!(is_posix_keystring("xvf"));
}

#[test]
fn test_keystring_rejects_dash_prefix() {
    assert!(!is_posix_keystring("-c"));
    assert!(!is_posix_keystring("-cf"));
    assert!(!is_posix_keystring("-xvf"));
}

#[test]
fn test_keystring_rejects_no_function_letter() {
    // modifier-only strings are not valid keystrings
    assert!(!is_posix_keystring("f"));
    assert!(!is_posix_keystring("vf"));
    assert!(!is_posix_keystring("v"));
}

#[test]
fn test_keystring_rejects_invalid_chars() {
    assert!(!is_posix_keystring("c1")); // digits not allowed
    assert!(!is_posix_keystring("archive.tar")); // typical filename
}

#[test]
fn test_keystring_accepts_gzip_modifier() {
    assert!(is_posix_keystring("czf"));
    assert!(is_posix_keystring("zcf"));
}

#[test]
fn test_keystring_rejects_empty() {
    assert!(!is_posix_keystring(""));
}

// --- expand_posix_keystring ---

fn osvec(v: &[&str]) -> Vec<std::ffi::OsString> {
    v.iter().map(std::ffi::OsString::from).collect()
}

#[test]
fn test_expand_cf() {
    let input = osvec(&["tar", "cf", "archive.tar", "file.txt"]);
    let expected = osvec(&["tar", "-c", "-f", "archive.tar", "file.txt"]);
    assert_eq!(expand_posix_keystring(input), expected);
}

#[test]
fn test_expand_cvf() {
    let input = osvec(&["tar", "cvf", "archive.tar", "file.txt"]);
    let expected = osvec(&["tar", "-c", "-v", "-f", "archive.tar", "file.txt"]);
    assert_eq!(expand_posix_keystring(input), expected);
}

#[test]
fn test_expand_xf() {
    let input = osvec(&["tar", "xf", "archive.tar"]);
    let expected = osvec(&["tar", "-x", "-f", "archive.tar"]);
    assert_eq!(expand_posix_keystring(input), expected);
}

#[test]
fn test_expand_xvf() {
    let input = osvec(&["tar", "xvf", "archive.tar"]);
    let expected = osvec(&["tar", "-x", "-v", "-f", "archive.tar"]);
    assert_eq!(expand_posix_keystring(input), expected);
}

#[test]
fn test_expand_preserves_dash_prefix_args() {
    // When args already use '-' prefixes, no expansion should occur
    let input = osvec(&["tar", "-cvf", "archive.tar", "file.txt"]);
    assert_eq!(expand_posix_keystring(input.clone()), input);
}

#[test]
fn test_expand_f_before_files() {
    // 'f' consumes only the archive name; remaining args are files
    let input = osvec(&["tar", "cf", "archive.tar", "a.txt", "b.txt"]);
    let expected = osvec(&["tar", "-c", "-f", "archive.tar", "a.txt", "b.txt"]);
    assert_eq!(expand_posix_keystring(input), expected);
}

#[test]
fn test_expand_function_letter_only() {
    // No 'f' modifier: no archive consumed from file operands
    let input = osvec(&["tar", "c", "file.txt"]);
    let expected = osvec(&["tar", "-c", "file.txt"]);
    assert_eq!(expand_posix_keystring(input), expected);
}

#[test]
fn test_expand_cbf() {
    let input = osvec(&["tar", "cbf", "20", "archive.tar", "file.txt"]);
    let expected = osvec(&["tar", "-c", "-b", "20", "-f", "archive.tar", "file.txt"]);
    assert_eq!(expand_posix_keystring(input), expected);
}

#[test]
fn test_uumain_dispatches_zstd_create_list_extract() {
    let tempdir = tempdir().unwrap();
    let _guard = crate::operations::TestDirGuard::enter(tempdir.path());
    fs::write("file.txt", "hello").unwrap();

    let create_args = vec![
        OsString::from("test-bin"),
        OsString::from("tar"),
        OsString::from("--zstd"),
        OsString::from("-cf"),
        OsString::from("archive.tar.zst"),
        OsString::from("file.txt"),
    ];
    assert_eq!(uumain(create_args.into_iter()), 0);

    let list_args = vec![
        OsString::from("test-bin"),
        OsString::from("tar"),
        OsString::from("--zstd"),
        OsString::from("-tf"),
        OsString::from("archive.tar.zst"),
    ];
    assert_eq!(uumain(list_args.into_iter()), 0);

    fs::remove_file("file.txt").unwrap();
    let extract_args = vec![
        OsString::from("test-bin"),
        OsString::from("tar"),
        OsString::from("--zstd"),
        OsString::from("-xf"),
        OsString::from("archive.tar.zst"),
    ];
    let result = uumain(extract_args.into_iter());

    assert_eq!(result, 0);
    assert_eq!(
        fs::read_to_string(tempdir.path().join("file.txt")).unwrap(),
        "hello"
    );
}

// --- --one-top-level ---

#[test]
fn test_deduce_top_level_dir_suffixes() {
    for (input, expected) in [
        ("loose.tar", Some("loose")),
        ("loose.tar.gz", Some("loose")),
        ("loose.tgz", Some("loose")),
        ("loose.taz", Some("loose")),
        ("loose.taZ", Some("loose")),
        ("loose.tar.Z", Some("loose")),
        ("loose.tar.bz2", Some("loose")),
        ("loose.tbz", Some("loose")),
        ("loose.tbz2", Some("loose")),
        ("loose.tz2", Some("loose")),
        ("loose.tar.xz", Some("loose")),
        ("loose.txz", Some("loose")),
        ("loose.tar.zst", Some("loose")),
        ("loose.tzst", Some("loose")),
        ("loose.tar.lz", Some("loose")),
        ("loose.tlz", Some("loose")),
        ("loose.tar.lzma", Some("loose")),
        ("loose.tar.lzo", Some("loose")),
        ("arch.gz", Some("arch")),
        ("arch.zst", Some("arch")),
        ("sub/dir/nested.tar.gz", Some("nested")),
        ("multi.dot.tar.bz2", Some("multi.dot")),
        ("g.tar.gz.tar", Some("g.tar.gz")),
        ("h.tar.tar", Some("h.tar")),
        ("-", None),
        ("plain", None),
        (".tar", None),
        (".tar.gz", None),
        ("foo.tZ", None),
        ("foo.tzo", None),
        ("foo.tar.lz4", None),
        ("foo.tar.zstd", None),
        ("foo.tar.gz.bak", None),
    ] {
        assert_eq!(
            deduce_top_level_dir(Path::new(input)),
            expected.map(PathBuf::from),
            "input: {input}"
        );
    }
}

#[test]
fn test_one_top_level_cli_parsing_overrides() {
    let m = uu_app()
        .try_get_matches_from([
            "tar",
            "-xf",
            "a.tar",
            "--one-top-level=first",
            "--one-top-level=second",
        ])
        .unwrap();
    assert_eq!(
        m.get_one::<PathBuf>("one-top-level"),
        Some(&PathBuf::from("second"))
    );

    // Later bare --one-top-level overrides an earlier explicit directory back to auto-deduce.
    let m = uu_app()
        .try_get_matches_from([
            "tar",
            "-xf",
            "a.tar",
            "--one-top-level=first",
            "--one-top-level",
        ])
        .unwrap();
    assert!(m.value_source("one-top-level").is_some());
    assert_eq!(m.get_one::<PathBuf>("one-top-level"), None);

    // Explicit empty --one-top-level= is distinguished from bare --one-top-level.
    let m = uu_app()
        .try_get_matches_from(["tar", "-xf", "plain", "--one-top-level="])
        .unwrap();
    assert_eq!(m.get_one::<PathBuf>("one-top-level"), Some(&PathBuf::new()));
    assert_eq!(resolve_one_top_level(&m).unwrap(), None);

    // Space-separated argument is not consumed by --one-top-level.
    let m = uu_app()
        .try_get_matches_from(["tar", "-xf", "a.tar", "--one-top-level", "member.txt"])
        .unwrap();
    assert_eq!(m.get_one::<PathBuf>("one-top-level"), None);
    let files: Vec<&PathBuf> = m.get_many::<PathBuf>("files").unwrap().collect();
    assert_eq!(files, vec![&PathBuf::from("member.txt")]);
}
