//! Errors returned by actions.

use std::io;
use std::path::PathBuf;

use crate::DriveKind;

/// Why an action was refused or failed. Each variant says what state the
/// files were left in where that matters; a failed migration, for example,
/// always leaves the source directory in place.
#[derive(Debug, thiserror::Error)]
pub enum ActionError {
    /// The path is protected by a forbidden rule. Nothing was touched.
    #[error("{} is protected by forbidden rule `{rule}`", .path.display())]
    Forbidden { path: PathBuf, rule: String },

    /// The path can never be acted on (relative, contains `..`, a drive or
    /// share root). Nothing was touched.
    #[error("refusing to touch {}: {reason}", .path.display())]
    UnsafePath { path: PathBuf, reason: &'static str },

    /// Permanent deletion was requested without a confirmation for this
    /// plan. Nothing was touched.
    #[error("permanent deletion was not confirmed for this plan")]
    NotConfirmed,

    /// Programs that use the files are running; the user has to close them
    /// first. Nothing was touched.
    #[error("close these programs first: {}", .0.join(", "))]
    ProcessesRunning(Vec<String>),

    /// Administrator rights are needed; the app should offer to restart as
    /// administrator.
    #[error("administrator rights are needed; restart diskmate as administrator")]
    NeedsAdmin,

    /// The destination drive does not have enough free space. Nothing was
    /// touched.
    #[error(
        "not enough free space at {}: {needed} bytes needed, {available} available",
        .path.display()
    )]
    NotEnoughSpace {
        path: PathBuf,
        needed: u64,
        available: u64,
    },

    /// A file or directory is open in another program.
    #[error("{} is in use by another program", .path.display())]
    InUse { path: PathBuf },

    /// The request does not make sense (missing source, destination not
    /// empty, ...). Nothing was touched.
    #[error("{0}")]
    Invalid(String),

    /// The copy made during a migration does not match the source. The copy
    /// was removed and the source left in place.
    #[error(
        "copy does not match the source: {expected_files} files / {expected_bytes} bytes \
         expected, {actual_files} files / {actual_bytes} bytes copied"
    )]
    VerifyFailed {
        expected_files: u64,
        expected_bytes: u64,
        actual_files: u64,
        actual_bytes: u64,
    },

    /// The user cancelled. Whatever had been copied was removed again;
    /// nothing else changed.
    #[error("cancelled; nothing was changed")]
    Cancelled,

    /// The destination is on a drive a folder may not be moved to (the
    /// system drive, a network, removable or optical drive). Nothing was
    /// touched.
    #[error("{} is on a {drive:?} drive; choose a folder on another local fixed drive", .path.display())]
    UnsuitableDrive { path: PathBuf, drive: DriveKind },

    /// An external tool (diskpart, ...) reported a failure.
    #[error("{tool} failed: {message}")]
    ToolFailed { tool: &'static str, message: String },

    /// A file system operation failed.
    #[error("{op} {}: {source}", .path.display())]
    Io {
        op: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

impl ActionError {
    pub(crate) fn io(op: &'static str, path: impl Into<PathBuf>, source: io::Error) -> Self {
        ActionError::Io {
            op,
            path: path.into(),
            source,
        }
    }
}
