// This file is part of the uutils tar package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

use super::*;
use std::ffi::OsString;
use std::fs;
use tempfile::tempdir;

// --- expand_old_options ---

fn osvec(v: &[&str]) -> Vec<std::ffi::OsString> {
    v.iter().map(std::ffi::OsString::from).collect()
}

#[test]
fn test_expand_cf() {
    let input = osvec(&["tar", "cf", "archive.tar", "file.txt"]);
    let expected = osvec(&["tar", "-c", "-f", "archive.tar", "file.txt"]);
    assert_eq!(expand_old_options(input).unwrap(), expected);
}

#[test]
fn test_expand_cvf() {
    let input = osvec(&["tar", "cvf", "archive.tar", "file.txt"]);
    let expected = osvec(&["tar", "-c", "-v", "-f", "archive.tar", "file.txt"]);
    assert_eq!(expand_old_options(input).unwrap(), expected);
}

#[test]
fn test_expand_xf() {
    let input = osvec(&["tar", "xf", "archive.tar"]);
    let expected = osvec(&["tar", "-x", "-f", "archive.tar"]);
    assert_eq!(expand_old_options(input).unwrap(), expected);
}

#[test]
fn test_expand_xvf() {
    let input = osvec(&["tar", "xvf", "archive.tar"]);
    let expected = osvec(&["tar", "-x", "-v", "-f", "archive.tar"]);
    assert_eq!(expand_old_options(input).unwrap(), expected);
}

#[test]
fn test_expand_preserves_dash_prefix_and_empty_args() {
    for args in [
        &["tar"][..],
        &["tar", ""],
        &["tar", "-cvf", "archive.tar", "file.txt"],
        &["tar", "--", "cf", "archive.tar", "file.txt"],
    ] {
        let input = osvec(args);
        assert_eq!(expand_old_options(input.clone()).unwrap(), input);
    }
}

#[test]
fn test_expand_f_before_files() {
    let input = osvec(&["tar", "cf", "archive.tar", "a.txt", "b.txt"]);
    let expected = osvec(&["tar", "-c", "-f", "archive.tar", "a.txt", "b.txt"]);
    assert_eq!(expand_old_options(input).unwrap(), expected);
}

#[test]
fn test_expand_function_letter_only() {
    let input = osvec(&["tar", "c", "file.txt"]);
    let expected = osvec(&["tar", "-c", "file.txt"]);
    assert_eq!(expand_old_options(input).unwrap(), expected);
}

#[test]
fn test_expand_cbf() {
    let input = osvec(&["tar", "cbf", "20", "archive.tar", "file.txt"]);
    let expected = osvec(&["tar", "-c", "-b", "20", "-f", "archive.tar", "file.txt"]);
    assert_eq!(expand_old_options(input).unwrap(), expected);
}

#[test]
fn test_expand_cfvt_and_cftv_and_ctf() {
    assert_eq!(
        expand_old_options(osvec(&["tar", "cfvT", "archive.tar", "list"])).unwrap(),
        osvec(&["tar", "-c", "-f", "archive.tar", "-v", "-T", "list"])
    );
    assert_eq!(
        expand_old_options(osvec(&["tar", "cfTv", "archive.tar", "list"])).unwrap(),
        osvec(&["tar", "-c", "-f", "archive.tar", "-T", "list", "-v"])
    );
    assert_eq!(
        expand_old_options(osvec(&["tar", "cTf", "list", "archive.tar"])).unwrap(),
        osvec(&["tar", "-c", "-T", "list", "-f", "archive.tar"])
    );
}

#[test]
fn test_expand_gnu_short_options_with_and_without_args() {
    assert_eq!(
        expand_old_options(osvec(&["tar", "cfvP", "archive.tar", "/abs"])).unwrap(),
        osvec(&["tar", "-c", "-f", "archive.tar", "-v", "-P", "/abs"])
    );
    assert_eq!(
        expand_old_options(osvec(&["tar", "cfghpW", "archive.tar", "snap", "f"])).unwrap(),
        osvec(&[
            "tar",
            "-c",
            "-f",
            "archive.tar",
            "-g",
            "snap",
            "-h",
            "-p",
            "-W",
            "f"
        ])
    );
    assert_eq!(
        expand_old_options(osvec(&["tar", "cfV", "archive.tar", "label", "f"])).unwrap(),
        osvec(&["tar", "-c", "-f", "archive.tar", "-V", "label", "f"])
    );
}

#[test]
fn test_expand_dash_inside_key_and_hyphen_operand() {
    assert_eq!(
        expand_old_options(osvec(&["tar", "cf-", "archive.tar", "-file"])).unwrap(),
        osvec(&["tar", "-c", "-f", "archive.tar", "--", "-file"])
    );
    assert_eq!(
        expand_old_options(osvec(&["tar", "cf", "--verbose", "file.txt"])).unwrap(),
        osvec(&["tar", "-c", "-f--verbose", "file.txt"])
    );
    assert_eq!(
        expand_old_options(osvec(&["tar", "cf", "-", "file.txt"])).unwrap(),
        osvec(&["tar", "-c", "-f", "-", "file.txt"])
    );
}

#[test]
fn test_expand_missing_operand_errors() {
    assert_eq!(expand_old_options(osvec(&["tar", "cf"])), Err('f'));
    assert_eq!(
        expand_old_options(osvec(&["tar", "cfvT", "archive.tar"])),
        Err('T')
    );
    assert_eq!(expand_old_options(osvec(&["tar", "cbf"])), Err('b'));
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
