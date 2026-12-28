//! Growth tracking: which folders on a drive keep getting bigger.
//!
//! After a scan that read a whole drive, the app turns the drive's
//! [`DirTree`](diskmate_scan::DirTree) into a [`Snapshot`]: the size of
//! every folder down to [`Limits::max_depth`] levels that is at least
//! [`Limits::min_bytes`] big. That is a few thousand folders instead of the
//! drive's hundreds of thousands, enough to tell what grew.
//!
//! A [`SnapshotStore`] keeps the snapshots in a directory,
//! `%LOCALAPPDATA%\diskmate\snapshots\` in the app, one JSON file per scan
//! and drive, and deletes the oldest beyond [`SnapshotStore::keep`] (10 by
//! default) for each drive.
//!
//! [`compare`] takes two snapshots of a drive and returns the folders that
//! grew the most, the big folders that appeared, and how much the drive as a
//! whole grew.
//!
//! **Format.** Every file names its format and [`FORMAT_VERSION`]. Files of
//! another version, and damaged ones, are skipped when snapshots are listed
//! for comparison; they never stop the app.
//!
//! ```no_run
//! use diskmate_growth::{compare, CompareOptions, Limits, Snapshot, SnapshotStore};
//!
//! fn after_scan(tree: &diskmate_scan::DirTree) -> Result<(), diskmate_growth::Error> {
//!     let store = SnapshotStore::new("C:/Users/me/AppData/Local/diskmate/snapshots", 10);
//!     let now = std::time::SystemTime::now();
//!     store.save(&Snapshot::from_tree(tree, 'C', now, Limits::default()))?;
//!     if let Some((older, newer)) = store.latest_pair('C')? {
//!         let growth = compare(&older, &newer, &CompareOptions::default());
//!         for folder in &growth.top {
//!             println!("{} +{} bytes", folder.path, folder.delta());
//!         }
//!     }
//!     Ok(())
//! }
//! ```

mod compare;
mod snapshot;
mod store;

use std::path::PathBuf;

pub use compare::{compare, Change, CompareOptions, FolderChange, Growth};
pub use snapshot::{Folder, Limits, Size, Snapshot, FORMAT_VERSION};
pub use store::{SnapshotStore, Stored, DEFAULT_KEEP};

/// Result type of this crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Why a snapshot could not be read or written.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Reading, writing or deleting a file failed.
    #[error("cannot {op} {}: {source}", .path.display())]
    Io {
        op: &'static str,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// The file is not a snapshot diskmate can read: not JSON, truncated,
    /// or with inconsistent contents.
    #[error("snapshot {} is damaged: {reason}", .path.display())]
    Damaged { path: PathBuf, reason: String },

    /// The file was written in another format version.
    #[error("snapshot {} has format version {version}, expected {FORMAT_VERSION}", .path.display())]
    Unsupported { path: PathBuf, version: u32 },
}

pub(crate) fn io_err(
    op: &'static str,
    path: &std::path::Path,
) -> impl FnOnce(std::io::Error) -> Error {
    let path = path.to_path_buf();
    move |source| Error::Io { op, path, source }
}
