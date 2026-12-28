//! Which drives there are.

use std::path::PathBuf;

/// What kind of drive a letter stands for, as Windows reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DriveKind {
    /// A local fixed disk. External USB hard disks often report themselves
    /// as fixed, too.
    Fixed,
    /// A removable drive: USB stick, SD card.
    Removable,
    /// A network share mapped to a letter.
    Network,
    /// A CD, DVD or Blu-ray drive.
    Optical,
    /// A RAM disk.
    RamDisk,
    /// Windows does not say, or the letter has no volume.
    Unknown,
}

impl DriveKind {
    /// Whether diskmate scans drives of this kind at all. Network shares
    /// would take ages and load the server; optical drives are read-only
    /// and slow to spin up.
    pub fn can_scan(self) -> bool {
        matches!(
            self,
            DriveKind::Fixed | DriveKind::Removable | DriveKind::RamDisk
        )
    }

    /// Whether a scan of "all drives" includes drives of this kind without
    /// the user picking them. Only local fixed disks.
    pub fn scanned_by_default(self) -> bool {
        self == DriveKind::Fixed
    }
}

/// One drive letter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveInfo {
    /// Upper-case drive letter.
    pub letter: char,
    /// Where scanning starts, normally `D:\`. (Tests point it elsewhere.)
    pub root: PathBuf,
    pub kind: DriveKind,
    /// The drive Windows is installed on; the cleaning rules are about it.
    pub system: bool,
    /// Volume label, when the volume was queried and has one.
    pub label: Option<String>,
    /// File system name (`NTFS`, `exFAT`, `FAT32`, `ReFS`), when queried.
    pub file_system: Option<String>,
    /// Size of the drive in bytes, when queried.
    pub total: Option<u64>,
    /// Bytes available to the user, when queried.
    pub free: Option<u64>,
}

impl DriveInfo {
    /// A drive letter of the given kind, nothing queried yet.
    pub fn new(letter: char, kind: DriveKind) -> DriveInfo {
        let letter = letter.to_ascii_uppercase();
        DriveInfo {
            letter,
            root: PathBuf::from(format!("{letter}:\\")),
            kind,
            system: Some(letter) == system_letter(),
            label: None,
            file_system: None,
            total: None,
            free: None,
        }
    }

    /// The letter with its colon, e.g. `D:`.
    pub fn name(&self) -> String {
        format!("{}:", self.letter)
    }

    /// Whether the volume is NTFS, so its master file table can be read.
    pub fn is_ntfs(&self) -> bool {
        self.file_system
            .as_deref()
            .is_some_and(|fs| fs.eq_ignore_ascii_case("NTFS"))
    }

    /// Bytes in use (size minus free), when both are known.
    pub fn used(&self) -> Option<u64> {
        Some(self.total?.saturating_sub(self.free?))
    }
}

/// Every drive letter in use, in letter order, with its kind. Local drives
/// (fixed, removable, RAM disks) also get their label, file system and
/// space; network and optical drives are not queried. A removable drive
/// without media keeps those fields empty.
pub fn list() -> Vec<DriveInfo> {
    platform::letters()
        .into_iter()
        .map(|letter| describe(DriveInfo::new(letter, platform::kind(letter))))
        .collect()
}

/// Fills in label, file system and space of a local drive. Network and
/// optical drives come back unchanged.
pub fn describe(mut drive: DriveInfo) -> DriveInfo {
    if !drive.kind.can_scan() {
        return drive;
    }
    if let Some((label, file_system)) = platform::volume(&drive.root) {
        drive.label = Some(label).filter(|l| !l.is_empty());
        drive.file_system = Some(file_system).filter(|f| !f.is_empty());
    }
    if let Some((free, total)) = platform::space(&drive.root) {
        drive.free = Some(free);
        drive.total = Some(total);
    }
    drive
}

/// Letters of the drives a scan of "all drives" covers: the local fixed
/// drives that have a file system. Removable drives and RAM disks are left
/// for the user to pick.
pub fn default_selection(drives: &[DriveInfo]) -> Vec<char> {
    drives
        .iter()
        .filter(|d| d.kind.scanned_by_default() && d.file_system.is_some())
        .map(|d| d.letter)
        .collect()
}

/// Letter of the drive Windows is installed on.
fn system_letter() -> Option<char> {
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
    drive
        .chars()
        .next()
        .filter(char::is_ascii_alphabetic)
        .map(|c| c.to_ascii_uppercase())
}

#[cfg(windows)]
mod platform {
    #![allow(unsafe_code)]

    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::Path;

    use windows_sys::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
    };
    use windows_sys::Win32::System::Diagnostics::Debug::{
        SetThreadErrorMode, SEM_FAILCRITICALERRORS,
    };

    use super::DriveKind;

    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    const DRIVE_REMOTE: u32 = 4;
    const DRIVE_CDROM: u32 = 5;
    const DRIVE_RAMDISK: u32 = 6;

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn text(buf: &[u16]) -> String {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        OsString::from_wide(&buf[..len])
            .to_string_lossy()
            .into_owned()
    }

    /// Turns off the "There is no disk in the drive" dialog for the
    /// current thread while `f` runs.
    fn quietly<T>(f: impl FnOnce() -> T) -> T {
        let mut old = 0;
        // SAFETY: `old` is a live local; the mode is a valid flag.
        let set = unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, &mut old) } != 0;
        let result = f();
        if set {
            // SAFETY: restores the mode read above; no out-parameter.
            unsafe { SetThreadErrorMode(old, std::ptr::null_mut()) };
        }
        result
    }

    pub(super) fn letters() -> Vec<char> {
        // SAFETY: no arguments.
        let mask = unsafe { GetLogicalDrives() };
        (0..26u8)
            .filter(|bit| mask & (1 << bit) != 0)
            .map(|bit| (b'A' + bit) as char)
            .collect()
    }

    pub(super) fn kind(letter: char) -> DriveKind {
        let root = wide(Path::new(&format!("{letter}:\\")));
        // SAFETY: `root` is NUL-terminated.
        match unsafe { GetDriveTypeW(root.as_ptr()) } {
            DRIVE_FIXED => DriveKind::Fixed,
            DRIVE_REMOVABLE => DriveKind::Removable,
            DRIVE_REMOTE => DriveKind::Network,
            DRIVE_CDROM => DriveKind::Optical,
            DRIVE_RAMDISK => DriveKind::RamDisk,
            _ => DriveKind::Unknown,
        }
    }

    /// Label and file system name.
    pub(super) fn volume(root: &Path) -> Option<(String, String)> {
        let root = wide(root);
        let mut label = [0u16; 261];
        let mut file_system = [0u16; 261];
        // SAFETY: `root` is NUL-terminated; both buffers are writable for
        // the lengths passed; unused out-parameters are null.
        let ok = quietly(|| unsafe {
            GetVolumeInformationW(
                root.as_ptr(),
                label.as_mut_ptr(),
                label.len() as u32,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                file_system.as_mut_ptr(),
                file_system.len() as u32,
            )
        });
        (ok != 0).then(|| (text(&label), text(&file_system)))
    }

    /// Bytes available to the user and size of the drive.
    pub(super) fn space(root: &Path) -> Option<(u64, u64)> {
        let root = wide(root);
        let (mut available, mut total, mut free) = (0u64, 0u64, 0u64);
        // SAFETY: `root` is NUL-terminated and the out-pointers point to
        // live locals.
        let ok = quietly(|| unsafe {
            GetDiskFreeSpaceExW(root.as_ptr(), &mut available, &mut total, &mut free)
        });
        (ok != 0).then_some((available, total))
    }
}

#[cfg(not(windows))]
mod platform {
    use std::path::Path;

    use super::DriveKind;

    pub(super) fn letters() -> Vec<char> {
        Vec::new()
    }

    pub(super) fn kind(_letter: char) -> DriveKind {
        DriveKind::Unknown
    }

    pub(super) fn volume(_root: &Path) -> Option<(String, String)> {
        None
    }

    pub(super) fn space(_root: &Path) -> Option<(u64, u64)> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drive(letter: char, kind: DriveKind, fs: Option<&str>) -> DriveInfo {
        DriveInfo {
            file_system: fs.map(str::to_string),
            ..DriveInfo::new(letter, kind)
        }
    }

    #[test]
    fn network_optical_and_unknown_drives_are_never_scanned() {
        for kind in [DriveKind::Network, DriveKind::Optical, DriveKind::Unknown] {
            assert!(!kind.can_scan(), "{kind:?}");
            assert!(!kind.scanned_by_default(), "{kind:?}");
        }
    }

    #[test]
    fn removable_drives_are_scanned_only_when_picked() {
        for kind in [DriveKind::Removable, DriveKind::RamDisk] {
            assert!(kind.can_scan(), "{kind:?}");
            assert!(!kind.scanned_by_default(), "{kind:?}");
        }
        assert!(DriveKind::Fixed.can_scan());
        assert!(DriveKind::Fixed.scanned_by_default());
    }

    #[test]
    fn default_selection_is_the_fixed_drives_with_a_file_system() {
        let drives = [
            drive('C', DriveKind::Fixed, Some("NTFS")),
            drive('D', DriveKind::Fixed, Some("exFAT")),
            drive('E', DriveKind::Removable, Some("FAT32")),
            drive('F', DriveKind::Optical, None),
            drive('G', DriveKind::Network, None),
            // A fixed letter with no readable volume (BitLocker locked).
            drive('H', DriveKind::Fixed, None),
        ];
        assert_eq!(default_selection(&drives), ['C', 'D']);
    }

    #[test]
    fn names_roots_and_used_space() {
        let mut d = DriveInfo::new('d', DriveKind::Fixed);
        assert_eq!(d.letter, 'D');
        assert_eq!(d.name(), "D:");
        assert_eq!(d.root, PathBuf::from("D:\\"));
        assert_eq!(d.used(), None);
        d.total = Some(100);
        d.free = Some(30);
        assert_eq!(d.used(), Some(70));
        assert!(!d.is_ntfs());
        d.file_system = Some("ntfs".into());
        assert!(d.is_ntfs());
    }

    #[test]
    fn describing_a_network_drive_touches_nothing() {
        let d = DriveInfo::new('Z', DriveKind::Network);
        assert_eq!(describe(d.clone()), d);
    }

    #[cfg(windows)]
    #[test]
    fn the_system_drive_is_listed_as_a_described_fixed_drive() {
        let drives = list();
        let system = drives
            .iter()
            .find(|d| d.system)
            .expect("system drive listed");
        assert_eq!(system.kind, DriveKind::Fixed);
        assert!(system.file_system.is_some());
        assert!(system.total.unwrap_or(0) > 0);
        assert!(default_selection(&drives).contains(&system.letter));
    }
}
