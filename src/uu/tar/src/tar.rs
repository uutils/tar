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

/// Short options that consume the next command-line operand when used in an
/// old-style option cluster (for example `tar cfvT archive list`).
fn old_option_takes_arg(c: char) -> bool {
    matches!(
        c,
        'b' | 'f' | 'g' | 'C' | 'F' | 'H' | 'I' | 'K' | 'L' | 'N' | 'T' | 'V' | 'X'
    )
}

/// Expands GNU/POSIX old-style options at `args[1]` into dash-prefixed flags
/// suitable for clap.
///
/// Like GNU tar, any non-empty `args[1]` that does not start with `-` is
/// treated as a cluster of short option letters whose argument-taking options
/// consume the following operands in order.
// Keep argv as `OsString` so non-UTF-8/path-native arguments are preserved.
fn expand_old_options(args: Vec<std::ffi::OsString>) -> Result<Vec<std::ffi::OsString>, char> {
    let key = match args.get(1).and_then(|s| s.to_str()) {
        Some(s) if !s.is_empty() && !s.starts_with('-') => s,
        _ => return Ok(args),
    };

    let file_operands = &args[2..];
    let mut result: Vec<std::ffi::OsString> = vec![args[0].clone()];
    let mut file_idx = 0;

    for c in key.chars() {
        if c == '-' {
            result.push(std::ffi::OsString::from("--"));
            continue;
        }
        if old_option_takes_arg(c) {
            let Some(arg) = file_operands.get(file_idx) else {
                return Err(c);
            };
            file_idx += 1;
            let bytes = arg.as_encoded_bytes();
            if bytes.len() > 1 && bytes.starts_with(b"-") {
                let mut combined = std::ffi::OsString::from(format!("-{c}"));
                combined.push(arg);
                result.push(combined);
            } else {
                result.push(std::ffi::OsString::from(format!("-{c}")));
                result.push(arg.clone());
            }
        } else {
            result.push(std::ffi::OsString::from(format!("-{c}")));
        }
    }

    result.extend_from_slice(&file_operands[file_idx..]);
    Ok(result)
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

    // Support GNU/POSIX old-style options: `tar cvf archive.tar files…`
    // where the first operand is an option cluster without a leading `-`.
    let args_to_parse = expand_old_options(args_to_parse)
        .map_err(|c| usage_error(2, format!("Old option '{c}' requires an argument.")))?;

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
