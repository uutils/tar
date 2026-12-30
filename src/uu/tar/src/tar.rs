// This file is part of the uutils tar package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

pub mod compression;
pub mod errors;
pub mod operations;

use crate::errors::TarError;
use clap::{arg, crate_version, ArgAction, ArgMatches, Command};
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, IsTerminal, Read};
use std::path::{Path, PathBuf};
use uucore::error::UResult;
use uucore::format_usage;

const ABOUT: &str = "an archiving utility";
const USAGE: &str = "tar key [FILE...]\n       tar {-c|-t|-x} [-v] -f ARCHIVE [FILE...]";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CompressionMode {
    Auto,
    None,
    Gzip,
    Zstd,
}

/// Determines whether a string looks like a POSIX tar keystring.
///
/// A valid keystring must not start with '-', must contain at least one
/// function letter (c, x, t, u, r), and every character must be a
/// recognised key character.
fn is_posix_keystring(s: &str) -> bool {
    if s.is_empty() || s.starts_with('-') {
        return false;
    }
    let valid_chars = "cxturvwfblmoz";
    // function letters: c=create, x=extract, t=list, u=update, r=append
    // modifier letters: v=verbose, w=interactive, f=file, b=blocking-factor,
    //                   l=one-file-system, m=modification-time, o=no-same-owner,
    //                   z=gzip
    s.chars().all(|c| valid_chars.contains(c)) && s.chars().any(|c| "cxtur".contains(c))
}

/// Expands a POSIX tar keystring at `args[1]` into flag-style arguments
/// suitable for clap.
///
/// Per the POSIX spec the key operand is a function letter optionally
/// followed by modifier letters.  Modifier letters `f` and `b` consume
/// the leading file operands (in the order they appear in the key).
/// GNU tar is more permissive and accepts non-standard ordering (for
/// example `fcv`/`vcf`), so we intentionally accept that compatibility mode.
// Keep argv as `OsString` so non-UTF-8/path-native arguments are preserved.
fn expand_posix_keystring(args: Vec<std::ffi::OsString>) -> Vec<std::ffi::OsString> {
    // Only expand when args[1] is valid UTF-8 and looks like a keystring
    let key = match args.get(1).and_then(|s| s.to_str()) {
        Some(s) if is_posix_keystring(s) => s.to_string(),
        _ => return args,
    };

    // args[2..] are the raw file operands (archive name, blocking factor, files)
    let file_operands = &args[2..];
    let mut result: Vec<std::ffi::OsString> = vec![args[0].clone()];
    let mut file_idx = 0; // how many file operands have been consumed

    for c in key.chars() {
        match c {
            'f' => {
                // Next file operand is the archive name
                result.push(std::ffi::OsString::from("-f"));
                if file_idx < file_operands.len() {
                    result.push(file_operands[file_idx].clone());
                    file_idx += 1;
                }
            }
            'b' => {
                // Preserve parity with dash-style parsing by forwarding '-b'
                // and its operand (when present). Since '-b' is currently
                // unsupported, clap will report it as an unknown argument.
                result.push(std::ffi::OsString::from("-b"));
                if file_idx < file_operands.len() {
                    result.push(file_operands[file_idx].clone());
                    file_idx += 1;
                }
            }
            other => {
                result.push(std::ffi::OsString::from(format!("-{other}")));
            }
        }
    }

    // Any remaining file operands are the files to archive/extract
    result.extend_from_slice(&file_operands[file_idx..]);
    result
}

/// Returns true when clap rejected a value because it was missing (for example
/// `tar -cf` with nothing after `-f`). `--file` is the only option taking a
/// value, and explicitly empty values (`-f ""` or an empty file operand) are
/// accepted by the parsers, so an empty invalid value can only mean this.
fn is_missing_value(err: &clap::Error) -> bool {
    use clap::error::{ContextKind, ContextValue};
    matches!(
        err.get(ContextKind::InvalidValue),
        Some(ContextValue::String(value)) if value.is_empty()
    )
}

/// Parses a path value without rejecting the empty string, so that an empty
/// name fails later with "Cannot open" / "Cannot stat" like GNU tar instead
/// of a usage error.
fn path_value_parser() -> impl clap::builder::TypedValueParser<Value = PathBuf> {
    clap::builder::TypedValueParser::map(clap::builder::OsStringValueParser::new(), PathBuf::from)
}

/// Builds a usage error with the given exit status. Like GNU tar, it is not
/// followed by "Error is not recoverable": recording the code first tells the
/// binary that this is not a fatal runtime error.
fn usage_error(code: i32, msg: impl Into<String>) -> Box<dyn uucore::error::UError> {
    TarError::Usage {
        code,
        message: msg.into(),
    }
    .into_uerror()
}

/// Decodes a backslash escape sequence starting right after `\` (matching GNU
/// tar's `TAR_OPTIONS` word-splitting rules for both unquoted and double-quoted
/// text).
fn unescape_tar_option_backslash(bytes: &[u8], idx: &mut usize, out: &mut Vec<u8>) {
    let b = bytes[*idx];
    *idx += 1;
    match b {
        b'a' => out.push(0x07),
        b'b' => out.push(0x08),
        b'f' => out.push(0x0c),
        b'n' => out.push(b'\n'),
        b'r' => out.push(b'\r'),
        b't' => out.push(b'\t'),
        b'v' => out.push(0x0b),
        b'x' => {
            let start = *idx;
            let mut val: u8 = 0;
            for _ in 0..2 {
                if let Some(digit) = bytes.get(*idx).and_then(|&c| (c as char).to_digit(16)) {
                    val = val * 16 + digit as u8;
                    *idx += 1;
                } else {
                    break;
                }
            }
            if *idx == start {
                out.push(b'\\');
                out.push(b'x');
            } else {
                out.push(val);
            }
        }
        b'0'..=b'7' => {
            let mut val: u16 = u16::from(b - b'0');
            for _ in 0..2 {
                if let Some(&d @ b'0'..=b'7') = bytes.get(*idx) {
                    val = val * 8 + u16::from(d - b'0');
                    *idx += 1;
                } else {
                    break;
                }
            }
            out.push((val & 0xFF) as u8);
        }
        other => out.push(other),
    }
}

fn read_single_quoted(bytes: &[u8], i: &mut usize, token: &mut Vec<u8>) -> Result<(), TarError> {
    *i += 1;
    while *i < bytes.len() {
        if bytes[*i] == b'\'' {
            *i += 1;
            return Ok(());
        }
        token.push(bytes[*i]);
        *i += 1;
    }
    Err(TarError::TarOptionsMissingClosingQuote)
}

fn read_double_quoted(bytes: &[u8], i: &mut usize, token: &mut Vec<u8>) -> Result<(), TarError> {
    *i += 1;
    while *i < bytes.len() {
        match bytes[*i] {
            b'"' => {
                *i += 1;
                return Ok(());
            }
            b'\\' => {
                *i += 1;
                if *i >= bytes.len() {
                    return Err(TarError::TarOptionsMissingClosingQuote);
                }
                unescape_tar_option_backslash(bytes, i, token);
            }
            other => {
                token.push(other);
                *i += 1;
            }
        }
    }
    Err(TarError::TarOptionsMissingClosingQuote)
}

/// Splits the value of `TAR_OPTIONS` into argument tokens.
///
/// Words are separated by ASCII space, tab, or newline. Single quotes preserve
/// bytes literally, double quotes preserve delimiters while interpreting
/// backslash escapes, and unquoted backslashes escape the following character
/// (or are dropped at end of input). An unclosed quote returns an error.
fn split_tar_options(raw: &OsStr) -> Result<Vec<OsString>, TarError> {
    let bytes = uucore::os_str_as_bytes_lossy(raw);
    let mut tokens = Vec::new();
    let mut i = 0;

    while i < bytes.len() {
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }

        let mut token = Vec::new();
        while i < bytes.len() {
            match bytes[i] {
                b' ' | b'\t' | b'\n' => break,
                b'\'' => read_single_quoted(&bytes, &mut i, &mut token)?,
                b'"' => read_double_quoted(&bytes, &mut i, &mut token)?,
                b'\\' => {
                    i += 1;
                    if i < bytes.len() {
                        unescape_tar_option_backslash(&bytes, &mut i, &mut token);
                    }
                }
                other => {
                    token.push(other);
                    i += 1;
                }
            }
        }

        let os_token = uucore::os_string_from_vec(token).map_err(|err| TarError::Usage {
            code: err.code(),
            message: err.to_string(),
        })?;
        tokens.push(os_token);
    }

    Ok(tokens)
}

enum ParsedTarOptions {
    Empty,
    ExitEarly,
    Matches(ArgMatches),
}

fn parse_clap_matches(
    args: Vec<OsString>,
    from_tar_options: bool,
) -> Result<Option<ArgMatches>, TarError> {
    match uu_app().try_get_matches_from(args) {
        Ok(matches) => Ok(Some(matches)),
        Err(err) => {
            let kind = err.kind();
            match kind {
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion => {
                    let _ = err.print();
                    Ok(None)
                }
                _ => {
                    let code = match kind {
                        clap::error::ErrorKind::ArgumentConflict => 2,
                        clap::error::ErrorKind::UnknownArgument
                        | clap::error::ErrorKind::MissingRequiredArgument
                        | clap::error::ErrorKind::TooFewValues
                        | clap::error::ErrorKind::TooManyValues
                        | clap::error::ErrorKind::WrongNumberOfValues => 64,
                        // `-f` with no archive name: GNU tar reports
                        // "option requires an argument" and exits 64.
                        clap::error::ErrorKind::InvalidValue if is_missing_value(&err) => 64,
                        clap::error::ErrorKind::InvalidValue
                        | clap::error::ErrorKind::ValueValidation => 2,
                        _ => 2,
                    };
                    let message = if from_tar_options {
                        format!(
                            "{}\n{}: error parsing TAR_OPTIONS",
                            err.to_string().trim_end_matches('\n'),
                            uucore::util_name()
                        )
                    } else {
                        err.to_string()
                    };
                    Err(TarError::Usage { code, message })
                }
            }
        }
    }
}

fn parse_tar_options(program: &OsStr, raw: &OsStr) -> Result<ParsedTarOptions, TarError> {
    let tokens = split_tar_options(raw)?;
    if tokens.is_empty() {
        return Ok(ParsedTarOptions::Empty);
    }

    let mut env_args = Vec::with_capacity(tokens.len() + 1);
    env_args.push(program.to_os_string());
    env_args.extend(tokens);

    let Some(matches) = parse_clap_matches(env_args, true)? else {
        return Ok(ParsedTarOptions::ExitEarly);
    };

    // GNU tar rejects positional operands and -T/--files-from inside TAR_OPTIONS.
    if matches.contains_id("files") || matches.contains_id("files-from") {
        return Err(TarError::TarOptionsNonOptionArguments);
    }

    Ok(ParsedTarOptions::Matches(matches))
}

fn explicit_compression(matches: &ArgMatches) -> Option<CompressionMode> {
    if matches.get_flag("gzip") {
        Some(CompressionMode::Gzip)
    } else if matches.get_flag("zstd") {
        Some(CompressionMode::Zstd)
    } else {
        None
    }
}

#[derive(Clone, Copy)]
enum Operation {
    Create,
    Extract,
    List,
}

struct ResolvedOptions<'a> {
    operation: Operation,
    archive_path: Option<&'a PathBuf>,
    verbose: bool,
    allow_absolute: bool,
    recursive: bool,
    explicit_compression: Option<CompressionMode>,
}

fn resolve_options<'a>(
    env_matches: Option<&'a ArgMatches>,
    matches: &'a ArgMatches,
) -> Result<ResolvedOptions<'a>, TarError> {
    let env_flag = |id: &str| env_matches.is_some_and(|m| m.get_flag(id));
    let create = env_flag("create") || matches.get_flag("create");
    let extract = env_flag("extract") || matches.get_flag("extract");
    let list = env_flag("list") || matches.get_flag("list");

    let operation = match (create, extract, list) {
        (true, false, false) => Operation::Create,
        (false, true, false) => Operation::Extract,
        (false, false, true) => Operation::List,
        (false, false, false) => return Err(TarError::NoOperationSpecified),
        _ => return Err(TarError::MultipleOperations),
    };

    let env_file = env_matches.and_then(|m| m.get_one::<PathBuf>("file"));
    let cli_file = matches.get_one::<PathBuf>("file");
    let archive_path = match (env_file, cli_file) {
        (Some(_), Some(_)) => return Err(TarError::MultipleArchiveFiles),
        (Some(path), None) | (None, Some(path)) => Some(path),
        (None, None) => None,
    };

    Ok(ResolvedOptions {
        operation,
        archive_path,
        verbose: env_flag("verbose") || matches.get_flag("verbose"),
        allow_absolute: env_flag("absolute-names") || matches.get_flag("absolute-names"),
        recursive: !(env_flag("no-recursion") || matches.get_flag("no-recursion")),
        explicit_compression: explicit_compression(matches)
            .or_else(|| env_matches.and_then(explicit_compression)),
    })
}

fn require_archive_path(archive_path: Option<&PathBuf>) -> UResult<&PathBuf> {
    archive_path.ok_or_else(|| usage_error(64, "option requires an argument -- 'f'"))
}

#[uucore::main]
pub fn uumain(args: impl uucore::Args) -> UResult<()> {
    // Collect args - the test framework may add util_name as args[1], so skip it if present
    let args_vec: Vec<_> = args.collect();
    let util_name = uucore::util_name();

    // Skip duplicate util name if present (can be "tar" or "tarapp")
    let args_to_parse = if args_vec.len() > 1
        && (args_vec[1] == util_name || args_vec[1] == "tar" || args_vec[1] == "tarapp")
    {
        let mut result = vec![args_vec[0].clone()];
        result.extend_from_slice(&args_vec[2..]);
        result
    } else {
        args_vec
    };

    // Parse TAR_OPTIONS independently so `--`, trailing missing option values,
    // and non-option arguments stay scoped to the environment variable while
    // CLI POSIX keystring expansion still applies to the command line.
    let env_matches = if let Some(raw) = env::var_os("TAR_OPTIONS") {
        let program = args_to_parse
            .first()
            .map(OsString::as_os_str)
            .unwrap_or_else(|| OsStr::new("tar"));
        match parse_tar_options(program, &raw).map_err(TarError::into_uerror)? {
            ParsedTarOptions::Empty => None,
            ParsedTarOptions::ExitEarly => return Ok(()),
            ParsedTarOptions::Matches(m) => Some(m),
        }
    } else {
        None
    };

    // Support POSIX keystring syntax: `tar cvf archive.tar files…`
    // where the first operand is a key rather than a flag-prefixed option.
    let args_to_parse = expand_posix_keystring(args_to_parse);

    let Some(matches) = parse_clap_matches(args_to_parse, false).map_err(TarError::into_uerror)?
    else {
        return Ok(());
    };

    let resolved =
        resolve_options(env_matches.as_ref(), &matches).map_err(TarError::into_uerror)?;

    match resolved.operation {
        Operation::Extract => {
            if matches.contains_id("files-from") {
                return Err(TarError::FilesFromConflict { mode: "--extract" }.into_uerror());
            }
            let archive_path = require_archive_path(resolved.archive_path)?;
            let compression = resolved
                .explicit_compression
                .unwrap_or(CompressionMode::Auto);
            if archive_path == Path::new("-") {
                operations::extract::extract_archive(io::stdin(), resolved.verbose, compression)
            } else {
                let file = File::open(archive_path)
                    .map_err(|e| TarError::from_io_error(e, archive_path))?;
                operations::extract::extract_archive(file, resolved.verbose, compression)
            }
        }
        Operation::Create => {
            let archive_path = require_archive_path(resolved.archive_path)?;
            let files = files_to_archive(&matches)?;
            let files: Vec<&Path> = files.iter().map(PathBuf::as_path).collect();

            // An empty -T list still makes an (empty) archive, like GNU tar.
            if files.is_empty() && !matches.contains_id("files-from") {
                return Err(usage_error(
                    2,
                    "Cowardly refusing to create an empty archive",
                ));
            }

            let options = operations::create::CreateOptions {
                allow_absolute: resolved.allow_absolute,
                verbose: resolved.verbose,
                recursive: resolved.recursive,
                compression: resolved
                    .explicit_compression
                    .unwrap_or(CompressionMode::None),
            };
            if archive_path == Path::new("-") {
                if io::stdout().is_terminal() {
                    Err(TarError::RefuseWriteArchiveToTerminal.into())
                } else {
                    let output = io::stdout().lock();
                    let status_output = io::stderr();
                    operations::create::create_archive(output, status_output, &files, &options)
                }
            } else {
                let output =
                    File::create(archive_path).map_err(|e| TarError::CannotCreateArchive {
                        path: archive_path.clone(),
                        source: e,
                    })?;
                let status_output = io::stdout().lock();
                operations::create::create_archive(output, status_output, &files, &options)
            }
        }
        Operation::List => {
            if matches.contains_id("files-from") {
                return Err(TarError::FilesFromConflict { mode: "--list" }.into_uerror());
            }
            let archive_path = require_archive_path(resolved.archive_path)?;
            let compression = resolved
                .explicit_compression
                .unwrap_or(CompressionMode::Auto);
            if archive_path == Path::new("-") {
                operations::list::list_archive(
                    io::stdin(),
                    archive_path,
                    resolved.verbose,
                    compression,
                )
            } else {
                let file = File::open(archive_path)
                    .map_err(|e| TarError::from_io_error(e, archive_path))?;
                operations::list::list_archive(file, archive_path, resolved.verbose, compression)
            }
        }
    }
}

/// The files to archive: the operands, with the names read from each
/// -T/--files-from list put where the option was given.
fn files_to_archive(matches: &ArgMatches) -> UResult<Vec<PathBuf>> {
    let mut files: Vec<(usize, PathBuf)> = Vec::new();
    if let (Some(indices), Some(operands)) = (
        matches.indices_of("files"),
        matches.get_many::<PathBuf>("files"),
    ) {
        files.extend(indices.zip(operands.cloned()));
    }
    if let (Some(indices), Some(lists)) = (
        matches.indices_of("files-from"),
        matches.get_many::<PathBuf>("files-from"),
    ) {
        for (index, list) in indices.zip(lists) {
            files.extend(read_file_list(list)?.into_iter().map(|name| (index, name)));
        }
    }
    // The sort is stable, so the names of a list keep their order.
    files.sort_by_key(|(index, _)| *index);
    Ok(files.into_iter().map(|(_, name)| name).collect())
}

/// Reads the file names listed one per line in `list`, or in standard input
/// for `-`. Blank lines are skipped, and the other lines are taken as they
/// are, spaces included.
fn read_file_list(list: &Path) -> UResult<Vec<PathBuf>> {
    let content = if list == Path::new("-") {
        let mut content = Vec::new();
        io::stdin().read_to_end(&mut content).map(|_| content)
    } else {
        fs::read(list)
    }
    .map_err(|source| match source.kind() {
        io::ErrorKind::NotFound => TarError::CannotStat {
            path: list.to_path_buf(),
            source,
        },
        _ => TarError::from_io_error(source, list),
    })?;
    content
        .split(|&byte| byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| Ok(PathBuf::from(uucore::os_str_from_bytes(line)?.into_owned())))
        .collect()
}

#[allow(clippy::cognitive_complexity)]
pub fn uu_app() -> Command {
    Command::new("tar (uutils)")
        .version(crate_version!())
        .about(ABOUT)
        .override_usage(format_usage(USAGE))
        .infer_long_args(true)
        .disable_help_flag(true)
        .args([
            // Main operation modes
            arg!(-c --create "Create a new archive")
                .overrides_with("create")
                .conflicts_with_all(["extract", "list"]),
            // arg!(-d --diff "Find differences between archive and file system").alias("compare"),
            // arg!(-r --append "Append files to end of archive"),
            arg!(-t --list "List contents of archive")
                .overrides_with("list")
                .conflicts_with_all(["create", "extract"]),
            // arg!(-u --update "Only append files newer than copy in archive"),
            arg!(-x --extract "Extract files from archive")
                .alias("get")
                .overrides_with("extract")
                .conflicts_with_all(["create", "list"]),
            // Archive file
            arg!(-f --file <ARCHIVE> "Use archive file or device ARCHIVE")
                .value_parser(path_value_parser()),
            arg!(
                -P --"absolute-names"
                "Don't strip leading '/'s from file names"
            )
            .overrides_with("absolute-names"),
            // Compression options
            arg!(-z --gzip "Filter through gzip")
                .overrides_with("gzip")
                .conflicts_with("zstd"),
            // arg!(-j --bzip2 "Filter through bzip2"),
            // arg!(-J --xz "Filter through xz"),
            arg!(--zstd "Filter through zstd")
                .overrides_with("zstd")
                .conflicts_with("gzip"),
            // Common options
            arg!(-v --verbose "Verbosely list files processed").overrides_with("verbose"),
            arg!(--"no-recursion" "Avoid descending automatically in directories")
                .overrides_with("no-recursion"),
            // Member selection for -x/-t is not supported yet, so refuse it there.
            arg!(-T --"files-from" <FILE> "Get names to archive from FILE, one per line")
                .conflicts_with_all(["extract", "list"])
                .action(ArgAction::Append)
                .value_parser(clap::value_parser!(PathBuf)),
            // arg!(-h --dereference "Follow symlinks"),
            // arg!(-p --"preserve-permissions" "Extract information about file permissions"),
            // Help
            arg!(--help "Print help information").action(ArgAction::Help),
            // Files to process
            arg!([files]... "Files to archive or extract")
                .action(ArgAction::Append)
                .value_parser(path_value_parser()),
        ])
}

#[cfg(test)]
#[path = "tar_tests.rs"]
mod tests;
