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

// --- split_tar_options ---

#[test]
fn test_split_tar_options_whitespace_and_empty() {
    assert_eq!(
        split_tar_options(OsStr::new("")).unwrap(),
        Vec::<OsString>::new()
    );
    assert_eq!(
        split_tar_options(OsStr::new("   \t\n  ")).unwrap(),
        Vec::<OsString>::new()
    );
    assert_eq!(
        split_tar_options(OsStr::new("  -v \t -f\nout.tar  ")).unwrap(),
        osvec(&["-v", "-f", "out.tar"])
    );
    // Only space, tab, and newline are delimiters (CR is kept inside the token).
    assert_eq!(
        split_tar_options(OsStr::new("-f\ra.tar")).unwrap(),
        osvec(&["-f\ra.tar"])
    );
}

#[test]
fn test_split_tar_options_quotes_and_escapes() {
    assert_eq!(
        split_tar_options(OsStr::new(r#"-f a\ b.tar"#)).unwrap(),
        osvec(&["-f", "a b.tar"])
    );
    assert_eq!(
        split_tar_options(OsStr::new(r#"-f 'single name\n\\'"#)).unwrap(),
        osvec(&["-f", r#"single name\n\\"#])
    );
    assert_eq!(
        split_tar_options(OsStr::new(r#"-f "double name\t\"\\""#)).unwrap(),
        osvec(&["-f", "double name\t\"\\"])
    );
    assert_eq!(
        split_tar_options(OsStr::new(r#"-f "" -v ''"#)).unwrap(),
        osvec(&["-f", "", "-v", ""])
    );
    assert_eq!(
        split_tar_options(OsStr::new(r#"-f \x41\102\0101\x\y\a\b\f\r\v"#)).unwrap(),
        osvec(&["-f", "AB\x081\\xy\x07\x08\x0c\r\x0b"])
    );
    assert_eq!(
        split_tar_options(OsStr::new(r#"-f trail\"#)).unwrap(),
        osvec(&["-f", "trail"])
    );
    assert_eq!(
        split_tar_options(OsStr::new(r#"--file="foo bar.tar""#)).unwrap(),
        osvec(&["--file=foo bar.tar"])
    );
}

#[test]
fn test_split_tar_options_unclosed_quote_errors() {
    for raw in [r#"-f "unclosed"#, "-f 'unclosed", r#"-f "escaped\""#] {
        let err = split_tar_options(OsStr::new(raw)).unwrap_err();
        assert!(
            err.to_string().contains("missing closing quote"),
            "unexpected error for {raw:?}: {err}"
        );
    }
}

#[cfg(unix)]
#[test]
fn test_split_tar_options_preserves_non_utf8_bytes() {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};

    let raw = OsStr::from_bytes(b"-f \xff\xfe.tar");
    let tokens = split_tar_options(raw).unwrap();
    assert_eq!(
        tokens,
        vec![
            OsString::from("-f"),
            OsString::from_vec(b"\xff\xfe.tar".to_vec())
        ]
    );
}

#[test]
fn test_parse_tar_options_rejects_non_option_args() {
    for raw in [
        "a.txt",
        "cvf out.tar",
        "-- a.txt",
        "-T list.txt",
        "--files-from=list.txt",
    ] {
        let err = parse_tar_options(OsStr::new("tar"), OsStr::new(raw))
            .err()
            .unwrap();
        assert!(
            matches!(
                err,
                ParseError::Usage { code: 2, ref msg }
                    if msg.contains("non-option arguments in TAR_OPTIONS")
            ),
            "unexpected error for {raw:?}"
        );
    }
}

#[test]
fn test_parse_tar_options_allows_bare_double_dash() {
    let parsed = parse_tar_options(OsStr::new("tar"), OsStr::new("--")).unwrap();
    assert!(matches!(parsed, ParsedTarOptions::Matches(_)));
}
