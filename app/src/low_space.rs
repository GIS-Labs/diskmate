//! The low-space check: when to notify that the system drive is nearly
//! full. Only free space is read (one cheap system call per drive); nothing
//! is scanned.
//!
//! One notification per low-space episode: after notifying, diskmate stays
//! quiet until the drive has climbed back above the threshold by
//! [`RESET_MARGIN`], so a drive hovering around the threshold does not
//! notify again every time a temporary file comes and goes.

use std::path::PathBuf;
use std::time::Duration;

/// How often free space is read.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(10 * 60);

/// One GB as diskmate displays sizes (1024³ bytes, like Explorer).
pub const GB: u64 = 1024 * 1024 * 1024;

/// How far above the threshold free space must climb before the next drop
/// below it notifies again.
pub const RESET_MARGIN: u64 = GB;

/// Whether the current low-space episode has been notified.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Alert {
    notified: bool,
}

impl Alert {
    /// Feeds one reading of the system drive's free space. Returns `true`
    /// when a notification should be shown now. `threshold_gb == 0` turns
    /// the notification off.
    pub fn update(&mut self, free: u64, threshold_gb: u64) -> bool {
        if threshold_gb == 0 {
            self.notified = false;
            return false;
        }
        let threshold = threshold_gb.saturating_mul(GB);
        if free < threshold {
            let notify = !self.notified;
            self.notified = true;
            notify
        } else {
            if free >= threshold.saturating_add(RESET_MARGIN) {
                self.notified = false;
            }
            false
        }
    }

    /// Forgets the current episode, so that the next reading below the
    /// threshold notifies. Used when the threshold changes.
    pub fn reset(&mut self) {
        self.notified = false;
    }
}

/// Free and total space of one drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveSpace {
    /// Root of the drive, e.g. `C:\`.
    pub root: PathBuf,
    /// Bytes available to the user.
    pub free: u64,
    /// Size of the drive in bytes.
    pub total: u64,
}

impl DriveSpace {
    /// The drive letter with its colon, e.g. `C:`.
    pub fn name(&self) -> String {
        let root = self.root.display().to_string();
        root.trim_end_matches(['\\', '/']).to_string()
    }
}

/// Free space of every local fixed drive, in drive-letter order. Removable,
/// network and optical drives are skipped so that the check never wakes a
/// disc drive or waits for a network share.
pub fn fixed_drives() -> Vec<DriveSpace> {
    crate::tray::fixed_drive_roots()
        .into_iter()
        .filter_map(|root| match diskmate_actions::disk_space(&root) {
            Ok((free, total)) => Some(DriveSpace { root, free, total }),
            Err(err) => {
                tracing::debug!(root = %root.display(), %err, "cannot read free space");
                None
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: u64 = 20; // threshold in GB

    #[test]
    fn notifies_when_free_space_drops_below_the_threshold() {
        let mut alert = Alert::default();
        assert!(!alert.update(25 * GB, T));
        assert!(
            !alert.update(20 * GB, T),
            "exactly the threshold is not low"
        );
        assert!(alert.update(20 * GB - 1, T));
    }

    #[test]
    fn notifies_only_once_per_episode() {
        let mut alert = Alert::default();
        assert!(alert.update(10 * GB, T));
        assert!(!alert.update(9 * GB, T));
        assert!(!alert.update(5 * GB, T));
        assert!(!alert.update(19 * GB, T));
    }

    #[test]
    fn climbing_back_resets_the_alert() {
        let mut alert = Alert::default();
        assert!(alert.update(10 * GB, T));
        assert!(!alert.update(T * GB + RESET_MARGIN, T));
        assert!(alert.update(10 * GB, T), "a new episode notifies again");
    }

    #[test]
    fn hovering_around_the_threshold_does_not_notify_again() {
        let mut alert = Alert::default();
        assert!(alert.update(19 * GB, T));
        // Above the threshold, but not by the margin.
        assert!(!alert.update(20 * GB + GB / 2, T));
        assert!(!alert.update(19 * GB, T));
    }

    #[test]
    fn zero_threshold_turns_the_alert_off() {
        let mut alert = Alert::default();
        assert!(!alert.update(1, 0));
        assert!(!alert.update(0, 0));
        // Turning it back on while low notifies.
        assert!(alert.update(1, T));
    }

    #[test]
    fn reset_notifies_again_in_the_same_episode() {
        let mut alert = Alert::default();
        assert!(alert.update(10 * GB, T));
        alert.reset();
        assert!(alert.update(10 * GB, 30));
    }

    #[test]
    fn huge_thresholds_do_not_overflow() {
        let mut alert = Alert::default();
        assert!(alert.update(u64::MAX - 1, u64::MAX));
        assert!(!alert.update(u64::MAX, u64::MAX));
    }

    #[test]
    fn drive_names_drop_the_backslash() {
        let drive = DriveSpace {
            root: PathBuf::from("C:\\"),
            free: 0,
            total: 0,
        };
        assert_eq!(drive.name(), "C:");
    }
}
