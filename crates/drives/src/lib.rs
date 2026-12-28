//! Other local drives (D:, E:, ...): which drives there are, and a scan of
//! a whole drive for the disks page.
//!
//! The cleaning rules stay about the system drive. For any other drive
//! diskmate shows what takes up its space: a usage summary, the biggest
//! files, and the drive's directory tree for the space map.
//!
//! - [`list`] returns every drive letter with its [`DriveKind`]. Network
//!   and optical drives are listed but never touched (no volume query that
//!   could wake a disc or wait for a server) and cannot be scanned.
//! - [`default_selection`] is what a scan of "all drives" covers: the local
//!   fixed drives. Removable drives (USB sticks, SD cards) and RAM disks are
//!   scanned only when the user picks them.
//! - [`scan_drive`] reads a drive whole: from its NTFS master file table
//!   when a reader is given and can read it (administrator rights, NTFS),
//!   by walking its folders otherwise. It then finds the biggest files and,
//!   with a [`SnapshotStore`](diskmate_growth::SnapshotStore), leaves a
//!   growth snapshot under the drive's letter, so each drive's growth is
//!   tracked on its own.
//!
//! ```no_run
//! use diskmate_drives::{default_selection, list, scan_drive, ScanRequest};
//! use diskmate_scan::CancelToken;
//!
//! let drives = list();
//! for letter in default_selection(&drives) {
//!     let drive = drives.iter().find(|d| d.letter == letter).unwrap();
//!     let report =
//!         scan_drive(drive, &ScanRequest::default(), None, None, &CancelToken::new(), |_| {})
//!             .unwrap();
//!     println!("{}: {} files", drive.name(), report.summary.scanned.files);
//! }
//! ```

mod list;
mod report;

pub use list::{default_selection, describe, list, DriveInfo, DriveKind};
pub use report::{
    scan_drive, DriveReport, DriveScanError, MftReader, ScanRequest, Stage, Summary, TopFolder,
};
