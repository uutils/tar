// This file is part of the uutils tar package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

pub mod compression;
pub mod errors;
pub mod operations;

use crate::errors::TarError;
use clap::{arg, crate_version, ArgAction, ArgMatches, Command};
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

/// The `--mtime` and `--clamp-mtime` options, read the way GNU tar reads them.
fn mtime_option(matches: &ArgMatches) -> UResult<operations::create::MtimeChange> {
    use operations::create::MtimeChange;

    let clamp = matches.get_flag("clamp-mtime");
    match matches.get_one::<PathBuf>("mtime") {
        Some(value) => {
            let time = parse_mtime(value)?;
            Ok(if clamp {
                MtimeChange::Clamp(time)
            } else {
                MtimeChange::Set(time)
            })
        }
        None if clamp => Err(usage_error(
            2,
            "--clamp-mtime needs a date specified using --mtime",
        )),
        None => Ok(MtimeChange::Keep),
    }
}

/// The time of a `--mtime` value: `@N`, the mtime of a file whose name starts
/// with `/` or `.`, or a date string.
fn parse_mtime(value: &Path) -> UResult<u64> {
    let text = value.to_string_lossy();
    // GNU tar reads "" as midnight today, which is not supported yet.
    if text.is_empty() {
        return Err(unknown_date_format(&text));
    }
    if let Some(epoch) = text.strip_prefix('@') {
        return parse_epoch(epoch).ok_or_else(|| unknown_date_format(&text));
    }
    if text.starts_with(['/', '.']) {
        return file_mtime(value);
    }
    let seconds = parse_datetime::parse_datetime(&*text)
        .map_err(|_| unknown_date_format(&text))?
        .unix_epoch_second();
    u64::try_from(seconds).map_err(|_| before_epoch(&text))
}

/// The `N` of an `@N` value, read as GNU tar reads it.
fn parse_epoch(text: &str) -> Option<u64> {
    let text = text.trim_start();
    let text = text.strip_prefix('+').unwrap_or(text);
    let (whole, fraction) = match text.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (text, None),
    };
    let all_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !all_digits(whole) || fraction.is_some_and(|f| !all_digits(f)) {
        return None;
    }
    whole.parse().ok()
}

/// The mtime of the file `path`, in whole seconds.
fn file_mtime(path: &Path) -> UResult<u64> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(source) => {
            errors::report_recoverable(&TarError::CannotStat {
                path: path.to_path_buf(),
                source,
            })?;
            return Err(usage_error(2, "Date sample file not found"));
        }
    };
    let modified = metadata.modified().map_err(TarError::Io)?;
    let since_epoch = modified
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| before_epoch(&path.display().to_string()))?;
    Ok(since_epoch.as_secs())
}

/// The error for a time before 1970, which tar cannot write yet (GNU tar can).
fn before_epoch(name: &str) -> Box<dyn uucore::error::UError> {
    usage_error(2, format!("{name}: mtime before 1970 is not supported"))
}

/// The error for a `--mtime` value that is not a time.
fn unknown_date_format(text: &str) -> Box<dyn uucore::error::UError> {
    usage_error(2, format!("unknown date format '{text}'"))
}

/// Builds a usage error with the given exit status. Like GNU tar, it is not
/// followed by "Error is not recoverable": recording the code first tells the
/// binary that this is not a fatal runtime error.
fn usage_error(code: i32, msg: impl Into<String>) -> Box<dyn uucore::error::UError> {
    uucore::error::set_exit_code(code);
    uucore::error::USimpleError::new(code, msg)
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

    // Support POSIX keystring syntax: `tar cvf archive.tar files…`
    // where the first operand is a key rather than a flag-prefixed option.
    let args_to_parse = expand_posix_keystring(args_to_parse);

    let matches = match uu_app().try_get_matches_from(args_to_parse) {
        Ok(matches) => matches,
        Err(err) => {
            let kind = err.kind();
            match kind {
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion => {
                    let _ = err.print();
                    return Ok(());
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
                    return Err(usage_error(code, err.to_string()));
                }
            }
        }
    };

    let verbose = matches.get_flag("verbose");
    let allow_absolute = matches.get_flag("absolute-names");
    let recursive = !matches.get_flag("no-recursion");
    let explicit_compression = if matches.get_flag("gzip") {
        Some(CompressionMode::Gzip)
    } else if matches.get_flag("zstd") {
        Some(CompressionMode::Zstd)
    } else {
        None
    };
    let mtime = mtime_option(&matches)?;

    // Handle extract operation
    if matches.get_flag("extract") {
        let archive_path = matches.get_one::<PathBuf>("file").ok_or_else(|| {
            uucore::error::USimpleError::new(64, "option requires an argument -- 'f'")
        })?;

        let compression = explicit_compression.unwrap_or(CompressionMode::Auto);
        return if archive_path == Path::new("-") {
            operations::extract::extract_archive(io::stdin(), verbose, compression)
        } else {
            let file =
                File::open(archive_path).map_err(|e| TarError::from_io_error(e, archive_path))?;
            operations::extract::extract_archive(file, verbose, compression)
        };
    }

    // Handle create operation
    if matches.get_flag("create") {
        let archive_path = matches.get_one::<PathBuf>("file").ok_or_else(|| {
            uucore::error::USimpleError::new(64, "option requires an argument -- 'f'")
        })?;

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
            allow_absolute,
            verbose,
            recursive,
            compression: explicit_compression.unwrap_or(CompressionMode::None),
            mtime,
        };
        let output_is_stdout = archive_path == Path::new("-");
        return if output_is_stdout {
            if io::stdout().is_terminal() {
                Err(TarError::RefuseWriteArchiveToTerminal.into())
            } else {
                let output = io::stdout().lock();
                let status_output = io::stderr();
                operations::create::create_archive(output, status_output, &files, &options)
            }
        } else {
            let output = File::create(archive_path).map_err(|e| TarError::CannotCreateArchive {
                path: archive_path.clone(),
                source: e,
            })?;
            let status_output = io::stdout().lock();
            operations::create::create_archive(output, status_output, &files, &options)
        };
    }

    // Handle list operation
    if matches.get_flag("list") {
        let archive_path = matches.get_one::<PathBuf>("file").ok_or_else(|| {
            uucore::error::USimpleError::new(64, "option requires an argument -- 'f'")
        })?;

        let compression = explicit_compression.unwrap_or(CompressionMode::Auto);
        return if archive_path == Path::new("-") {
            operations::list::list_archive(io::stdin(), archive_path, verbose, compression)
        } else {
            let file =
                File::open(archive_path).map_err(|e| TarError::from_io_error(e, archive_path))?;
            operations::list::list_archive(file, archive_path, verbose, compression)
        };
    }

    // If no operation specified, show error
    Err(usage_error(
        2,
        "You must specify one of the '-c', '-x', or '-t' options",
    ))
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
            arg!(-c --create "Create a new archive").conflicts_with_all(["extract", "list"]),
            // arg!(-d --diff "Find differences between archive and file system").alias("compare"),
            // arg!(-r --append "Append files to end of archive"),
            arg!(-t --list "List contents of archive").conflicts_with_all(["create", "extract"]),
            // arg!(-u --update "Only append files newer than copy in archive"),
            arg!(-x --extract "Extract files from archive")
                .alias("get")
                .conflicts_with_all(["create", "list"]),
            // Archive file
            arg!(-f --file <ARCHIVE> "Use archive file or device ARCHIVE")
                .value_parser(path_value_parser()),
            arg!(
                -P --"absolute-names"
                "Don't strip leading '/'s from file names"
            ),
            // Compression options
            arg!(-z --gzip "Filter through gzip").conflicts_with("zstd"),
            // arg!(-j --bzip2 "Filter through bzip2"),
            // arg!(-J --xz "Filter through xz"),
            arg!(--zstd "Filter through zstd").conflicts_with("gzip"),
            // Common options
            arg!(-v --verbose "Verbosely list files processed"),
            arg!(--"no-recursion" "Avoid descending automatically in directories"),
            arg!(--mtime <VALUE> "Use DATE-OR-FILE as the mtime of every archived entry")
                .value_name("DATE-OR-FILE")
                .value_parser(path_value_parser()),
            arg!(--"clamp-mtime" "Only lower the mtimes newer than --mtime to that time"),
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
