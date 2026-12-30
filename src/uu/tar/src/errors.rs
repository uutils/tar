// This file is part of the uutils tar package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

use std::io;
use std::io::Write;
use std::path::PathBuf;
use thiserror::Error;
use uucore::error::{set_exit_code, strip_errno, UError, UResult};

/// Error types for tar operations
#[derive(Debug, Error)]
pub enum TarError {
    /// I/O error occurred while reading/writing
    #[error("{0}")]
    Io(#[from] io::Error),

    /// Cannot read entries from archive
    #[error("Cannot read archive entries: {0}")]
    CannotReadEntries(io::Error),

    /// Cannot read an individual archive entry
    #[error("Cannot read archive entry: {0}")]
    CannotReadEntry(io::Error),

    /// Cannot read the path of an archive entry
    #[error("Cannot read entry path: {0}")]
    CannotReadEntryPath(io::Error),

    /// Invalid archive format or unsupported compression stream
    #[error("{0}")]
    InvalidArchive(String),

    /// File or directory not found
    #[error("{path}: Cannot open: No such file or directory")]
    FileNotFound { path: PathBuf },

    /// A file operand to archive cannot be stat'ed (missing, permission denied, ...)
    #[error("{path}: Cannot stat: {}", io_error_message(.source))]
    CannotStat { path: PathBuf, source: io::Error },

    /// Permission denied when accessing file
    #[error("{path}: Cannot open: Permission denied")]
    PermissionDenied { path: PathBuf },

    /// Cannot create archive file
    #[error("Cannot create archive '{path}': {source}")]
    CannotCreateArchive { path: PathBuf, source: io::Error },

    /// Cannot add a directory to the archive
    #[error("Cannot add directory '{path}': {source}")]
    CannotAddDirectory { path: PathBuf, source: io::Error },

    /// Cannot add a file to the archive
    #[error("Cannot add file '{path}': {source}")]
    CannotAddFile { path: PathBuf, source: io::Error },

    /// A socket, which a tar archive cannot hold
    #[error("{path}: socket can not be archived")]
    CannotArchiveSocket { path: PathBuf },

    /// A file that is not a regular file, directory, symlink, FIFO or device
    #[error("{path} has unknown file type")]
    UnknownFileType { path: PathBuf },

    /// A file was modified while its data was archived
    #[error("{path}: file changed as we read it")]
    FileChanged { path: PathBuf },

    /// A file lost its last `missing` bytes while its data was archived
    #[error("{path}: File shrank by {missing} byte{}; padding with zeros", if *.missing == 1 { "" } else { "s" })]
    FileShrank { path: PathBuf, missing: u64 },

    /// Cannot extract an archive entry
    #[error("Cannot extract '{path}': {source}")]
    CannotExtract { path: PathBuf, source: io::Error },

    /// General tar operation error
    #[error("{0}")]
    TarOperationError(String),

    /// Cannot finalize the archive
    #[error("Cannot finalize archive: {0}")]
    CannotFinalizeArchive(io::Error),

    /// Refusing to write archive contents to terminal
    #[error("Refusing to write archive contents to terminal (missing -f option?)")]
    RefuseWriteArchiveToTerminal,

    /// A member name with a `..` component, which is not extracted
    #[error("{path}: Member name contains '..'")]
    MemberNameContainsDotDot { path: PathBuf },

    /// Errors that were reported earlier and recovered from
    #[error("Exiting with failure status due to previous errors")]
    PreviousErrors,

    /// `TAR_OPTIONS` contains an unclosed quote
    #[error("cannot split TAR_OPTIONS: missing closing quote")]
    TarOptionsMissingClosingQuote,

    /// `TAR_OPTIONS` contains positional operands or `-T`/`--files-from`
    #[error("non-option arguments in TAR_OPTIONS")]
    TarOptionsNonOptionArguments,

    /// Neither `-c`, `-x`, nor `-t` was specified
    #[error("You must specify one of the '-c', '-x', or '-t' options")]
    NoOperationSpecified,

    /// More than one of `-c`, `-t`, `-x` was specified
    #[error("You may not specify more than one '-c', '-t', or '-x' option")]
    MultipleOperations,

    /// Multiple `-f` archive files were given without `-M`
    #[error("Multiple archive files require '-M' option")]
    MultipleArchiveFiles,

    /// `-T`/`--files-from` was combined with an unsupported operation
    #[error("the argument '{mode}' cannot be used with '--files-from <FILE>'")]
    FilesFromConflict { mode: &'static str },

    /// Command-line or `TAR_OPTIONS` usage error with its exit status
    #[error("{message}")]
    Usage { code: i32, message: String },
}

impl TarError {
    /// Create a TarError from an io::Error with file path context
    pub fn from_io_error(err: io::Error, path: &std::path::Path) -> Self {
        match err.kind() {
            io::ErrorKind::NotFound => TarError::FileNotFound {
                path: path.to_path_buf(),
            },
            io::ErrorKind::PermissionDenied => TarError::PermissionDenied {
                path: path.to_path_buf(),
            },
            _ => TarError::Io(err),
        }
    }

    /// Converts this error into a boxed `UError`, pre-setting the exit code for
    /// usage errors so `tarapp` does not print "Error is not recoverable".
    pub fn into_uerror(self) -> Box<dyn UError> {
        if self.is_usage_error() {
            set_exit_code(self.code());
        }
        Box::new(self)
    }

    fn is_usage_error(&self) -> bool {
        matches!(
            self,
            Self::Usage { .. }
                | Self::TarOptionsNonOptionArguments
                | Self::NoOperationSpecified
                | Self::MultipleOperations
                | Self::MultipleArchiveFiles
                | Self::FilesFromConflict { .. }
        )
    }
}

/// The message for an I/O error, without the "(os error N)" suffix. A missing
/// file reads "No such file or directory" on every platform, like GNU tar
/// (Windows would otherwise say "The system cannot find the file specified").
fn io_error_message(err: &io::Error) -> String {
    match err.kind() {
        io::ErrorKind::NotFound => "No such file or directory".to_string(),
        _ => strip_errno(err),
    }
}

/// Reports an error that tar recovers from: the operation carries on, and has to
/// end with [`finish_after_previous_errors`].
pub fn report_recoverable(err: &TarError) -> Result<(), TarError> {
    writeln!(io::stderr(), "{}: {err}", uucore::util_name())?;
    Ok(())
}

/// Reports a file that changed while it was archived, for exit status 1.
pub fn report_file_change(err: &TarError) -> Result<(), TarError> {
    report_recoverable(err)?;
    set_exit_code(1);
    Ok(())
}

/// Ends an operation that reported recoverable errors with exit status 2, like
/// GNU tar. The status is set right before returning `Ok`, which is how `tarapp`
/// tells these errors apart from fatal ones.
pub fn finish_after_previous_errors() -> UResult<()> {
    report_recoverable(&TarError::PreviousErrors)?;
    set_exit_code(2);
    Ok(())
}

impl UError for TarError {
    /// Returns the exit code for this error type
    fn code(&self) -> i32 {
        match self {
            Self::Usage { code, .. } => *code,
            _ => 2,
        }
    }
}
