//! Errors reported while loading rule files.

use std::path::PathBuf;

/// A problem with one rule file. Loading never panics; every problem ends up
/// as one of these, naming the file it came from.
#[derive(Debug, thiserror::Error)]
pub enum RuleError {
    /// The file or directory could not be read.
    #[error("{}: cannot read: {source}", .path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// The file is not valid TOML, or its fields have the wrong names or
    /// types. The message includes the line and column.
    #[error("{origin}: {message}")]
    Parse { origin: String, message: String },

    /// The file parsed, but a field has a value that is not allowed.
    #[error("{origin}: rule `{id}`: {message}")]
    Invalid {
        origin: String,
        id: String,
        message: String,
    },

    /// Two rule files use the same `id`.
    #[error("{origin}: rule `{id}` is already defined in {first}")]
    DuplicateId {
        origin: String,
        id: String,
        first: String,
    },
}
