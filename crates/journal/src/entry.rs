//! What one journal record holds.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// What kind of action an entry records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    /// Moved to the recycle bin. Can be undone.
    Recycle,
    /// Deleted for good. Cannot be undone.
    DeletePermanently,
    /// Ran a cleanup command. Cannot be undone.
    Command { run: String },
    /// Moved a folder to `destination` and left a junction. Can be undone.
    Migrate {
        destination: PathBuf,
        /// Programs that must be closed before moving the folder back.
        #[serde(default)]
        processes: Vec<String>,
    },
    /// Compacted a virtual disk. Nothing to undo.
    CompactVdisk,
    /// Moved a Windows known folder (Downloads, Documents, ...) from the
    /// entry's path to `destination` and pointed Windows at it. Can be
    /// undone.
    RelocateKnownFolder {
        /// [`diskmate_actions::KnownFolder::key`]: `downloads`, ...
        folder: String,
        destination: PathBuf,
        /// Whether the originals went to the recycle bin (otherwise they
        /// were deleted once the copy was verified).
        #[serde(default)]
        recycled_originals: bool,
        /// Programs that must be closed before moving the folder back.
        #[serde(default)]
        processes: Vec<String>,
    },
}

impl Action {
    /// Whether this kind of action can be undone at all.
    pub fn undoable(&self) -> bool {
        matches!(
            self,
            Action::Recycle | Action::Migrate { .. } | Action::RelocateKnownFolder { .. }
        )
    }
}

/// How the action went.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Status {
    /// Started and not finished yet.
    Running,
    /// Finished. Parts may still have been skipped; see [`Details`].
    Succeeded,
    /// Failed with an error.
    Failed { error: String },
    /// Started by a diskmate process that ended (crashed or was killed)
    /// before the action finished. Never written to disk: a `Running`
    /// entry of another process is reported like this.
    Interrupted,
}

/// Whether and how the entry can be undone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Undo {
    /// Cannot be undone; `reason` says why (permanent deletion, command,
    /// failed or interrupted action, ...).
    Unavailable { reason: String },
    /// Can be undone.
    Available,
    /// An undo is running (or was interrupted, when the entry is read by
    /// another process).
    Running { pid: u32 },
    /// Undone at this time (Unix milliseconds).
    Done { at: u64 },
}

/// A path the action could not handle, with the reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedPath {
    pub path: PathBuf,
    pub reason: String,
}

/// What the action did, filled in when it finished.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Details {
    /// Bytes freed on the drive of the entry's paths.
    pub freed: u64,
    /// Original paths of the items in the recycle bin (for [`Action::Recycle`]).
    /// Paths restored by an undo are removed from this list.
    pub recycled: Vec<PathBuf>,
    /// Paths left in place because another program had them open.
    pub skipped_in_use: Vec<PathBuf>,
    /// Paths that could not be handled.
    pub failed: Vec<FailedPath>,
    /// Paths that did not exist when the action ran.
    pub missing: Vec<PathBuf>,
    /// Folder left behind that the user may delete (a migration's renamed
    /// source or a moved known folder's originals, or the destination after
    /// moving it back).
    pub leftover: Option<PathBuf>,
    /// Exit code of a command; `None` when it timed out or was no command.
    pub exit_code: Option<i32>,
    /// Whether a command ran past its timeout.
    pub timed_out: bool,
}

/// One operation in the journal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Unique id, also the file name (`<id>.json`). Sorts by start time.
    pub id: String,
    /// Process that started the action.
    pub pid: u32,
    /// Start time, Unix milliseconds.
    pub started_at: u64,
    /// End time, Unix milliseconds; `None` while running.
    pub finished_at: Option<u64>,
    /// Id of the rule the action came from, if any.
    pub rule: Option<String>,
    pub action: Action,
    /// Paths the action works on (for a migration: the source folder).
    pub paths: Vec<PathBuf>,
    /// Bytes the preview expected to free.
    pub size: u64,
    pub status: Status,
    #[serde(default)]
    pub details: Details,
    pub undo: Undo,
    /// Why the last undo attempt did not (fully) work.
    #[serde(default)]
    pub undo_error: Option<String>,
}

impl Entry {
    /// Whether the app should offer an undo button for this entry.
    pub fn can_undo(&self) -> bool {
        self.undo == Undo::Available
    }

    /// Whether the action (or an undo of it) was cut short by a crash.
    /// The paths of such an entry should be checked by hand.
    pub fn interrupted(&self) -> bool {
        self.status == Status::Interrupted
            || matches!(self.undo, Undo::Running { pid } if pid != std::process::id())
    }
}
