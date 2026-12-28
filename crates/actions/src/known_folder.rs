//! Windows known folders (Downloads, Desktop, Documents, ...): where they
//! are and changing their location, the way Explorer's "Properties >
//! Location > Move" does.
//!
//! Everything that asks Windows goes through the [`KnownFolders`] trait, so
//! that tests can use a stand-in and never move the real folders of the
//! account they run under. [`SystemKnownFolders`] is the real thing.

use std::io;
use std::path::{Component, Path, PathBuf, Prefix};

/// The folders diskmate can move to another drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum KnownFolder {
    Downloads,
    Desktop,
    Documents,
    Pictures,
    Videos,
    Music,
}

impl KnownFolder {
    /// All of them, in the order the app lists them.
    pub const ALL: [KnownFolder; 6] = [
        KnownFolder::Downloads,
        KnownFolder::Desktop,
        KnownFolder::Documents,
        KnownFolder::Pictures,
        KnownFolder::Videos,
        KnownFolder::Music,
    ];

    /// Stable key, used in the journal: `downloads`, `desktop`, ...
    pub fn key(self) -> &'static str {
        match self {
            KnownFolder::Downloads => "downloads",
            KnownFolder::Desktop => "desktop",
            KnownFolder::Documents => "documents",
            KnownFolder::Pictures => "pictures",
            KnownFolder::Videos => "videos",
            KnownFolder::Music => "music",
        }
    }

    /// The folder with this [`key`](KnownFolder::key).
    pub fn from_key(key: &str) -> Option<KnownFolder> {
        KnownFolder::ALL.into_iter().find(|f| f.key() == key)
    }
}

/// What kind of drive a path is on. Folders may only be moved to a
/// [`DriveKind::Fixed`] drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DriveKind {
    /// A local fixed drive other than the system drive. External USB hard
    /// disks usually report themselves as fixed, too.
    Fixed,
    /// The drive Windows is installed on (normally `C:`).
    System,
    /// A removable drive (USB stick, memory card).
    Removable,
    /// A network share or mapped network drive.
    Network,
    /// A CD/DVD drive.
    Optical,
    /// A RAM disk; its contents are lost at shutdown.
    RamDisk,
    /// The drive does not exist or its kind is unknown.
    Unknown,
}

/// Access to the known folders and the drives they can move to. Use
/// [`SystemKnownFolders`] in the app; tests use a stand-in.
pub trait KnownFolders {
    /// Where the folder is right now.
    fn location(&self, folder: KnownFolder) -> io::Result<PathBuf>;
    /// Points Windows (and every program that asks it) at `path`. The
    /// files are not moved; the caller does that.
    fn set_location(&self, folder: KnownFolder, path: &Path) -> io::Result<()>;
    /// What kind of drive `path` is on.
    fn drive_kind(&self, path: &Path) -> DriveKind;
    /// Bytes available to the current user on the drive of `path` (which
    /// does not have to exist yet).
    fn free_space(&self, path: &Path) -> io::Result<u64>;
}

/// The real known folders of the current user, through the Windows shell
/// (`SHGetKnownFolderPath` / `SHSetKnownFolderPath`). Outside Windows every
/// call fails with [`io::ErrorKind::Unsupported`].
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemKnownFolders;

impl KnownFolders for SystemKnownFolders {
    fn location(&self, folder: KnownFolder) -> io::Result<PathBuf> {
        platform::location(folder)
    }

    fn set_location(&self, folder: KnownFolder, path: &Path) -> io::Result<()> {
        platform::set_location(folder, path)
    }

    fn drive_kind(&self, path: &Path) -> DriveKind {
        let Some(letter) = drive_letter(path) else {
            // UNC paths (`\\server\share`) are network shares.
            return if path.is_absolute() {
                DriveKind::Network
            } else {
                DriveKind::Unknown
            };
        };
        if system_drive_letter() == Some(letter) {
            return DriveKind::System;
        }
        platform::drive_kind(letter)
    }

    fn free_space(&self, path: &Path) -> io::Result<u64> {
        crate::sys::available_space(path)
    }
}

/// Upper-case drive letter of `C:\...` or `\\?\C:\...`.
pub(crate) fn drive_letter(path: &Path) -> Option<char> {
    match path.components().next() {
        Some(Component::Prefix(p)) => match p.kind() {
            Prefix::Disk(l) | Prefix::VerbatimDisk(l) => Some(char::from(l).to_ascii_uppercase()),
            _ => None,
        },
        _ => None,
    }
}

/// The drive letter Windows is installed on.
fn system_drive_letter() -> Option<char> {
    let from_env = std::env::var_os("SystemDrive")
        .and_then(|d| d.to_string_lossy().chars().next())
        .filter(char::is_ascii_alphabetic);
    from_env
        .or_else(|| crate::sys::system_dir().and_then(|d| drive_letter(&d)))
        .map(|l| l.to_ascii_uppercase())
}

/// Suggested new location for a folder currently at `current` when moved to
/// `drive` (`D:\`): `D:\<user>\<folder name>`, e.g. `C:\Users\me\Downloads`
/// → `D:\me\Downloads`. Without a user folder above it, `D:\<folder name>`.
pub fn suggested_destination(current: &Path, drive: &Path) -> Option<PathBuf> {
    let name = current.file_name()?;
    let user = current
        .parent()
        .filter(|p| {
            p.parent()
                .and_then(Path::file_name)
                .is_some_and(|n| n.eq_ignore_ascii_case("Users"))
        })
        .and_then(Path::file_name);
    Some(match user {
        Some(user) => drive.join(user).join(name),
        None => drive.join(name),
    })
}

#[cfg(windows)]
mod platform {
    #![allow(unsafe_code)]

    use std::ffi::OsString;
    use std::io;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};

    use windows_sys::core::{GUID, PWSTR};
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows_sys::Win32::System::Com::{
        CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED,
    };
    use windows_sys::Win32::UI::Shell::{
        FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music,
        FOLDERID_Pictures, FOLDERID_Videos, SHChangeNotify, SHGetKnownFolderPath,
        SHSetKnownFolderPath, KF_FLAG_DONT_VERIFY, SHCNE_UPDATEDIR, SHCNF_PATHW,
    };

    use super::{DriveKind, KnownFolder};

    fn id(folder: KnownFolder) -> GUID {
        match folder {
            KnownFolder::Downloads => FOLDERID_Downloads,
            KnownFolder::Desktop => FOLDERID_Desktop,
            KnownFolder::Documents => FOLDERID_Documents,
            KnownFolder::Pictures => FOLDERID_Pictures,
            KnownFolder::Videos => FOLDERID_Videos,
            KnownFolder::Music => FOLDERID_Music,
        }
    }

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    /// An `HRESULT` as an I/O error; Win32 errors keep their code, so
    /// `ErrorKind` and the message come out right.
    fn hresult_error(hr: i32) -> io::Error {
        // HRESULT_FROM_WIN32: 0x8007xxxx.
        if (hr as u32) & 0xFFFF_0000 == 0x8007_0000 {
            io::Error::from_raw_os_error((hr as u32 & 0xFFFF) as i32)
        } else {
            io::Error::other(format!("HRESULT 0x{:08X}", hr as u32))
        }
    }

    pub(super) fn location(folder: KnownFolder) -> io::Result<PathBuf> {
        let id = id(folder);
        let mut out: PWSTR = std::ptr::null_mut();
        // SAFETY: `id` and `out` are live locals; the shell allocates the
        // string, which is freed below whatever the result.
        let hr = unsafe {
            SHGetKnownFolderPath(
                &id,
                KF_FLAG_DONT_VERIFY as u32,
                std::ptr::null_mut(),
                &mut out,
            )
        };
        let result = if hr < 0 || out.is_null() {
            Err(hresult_error(hr))
        } else {
            // SAFETY: on success `out` is a NUL-terminated wide string.
            let text = unsafe {
                let len = (0..).take_while(|&i| *out.add(i) != 0).count();
                OsString::from_wide(std::slice::from_raw_parts(out, len))
            };
            Ok(PathBuf::from(text))
        };
        // SAFETY: `out` was allocated by the shell with CoTaskMemAlloc (or
        // is null, which CoTaskMemFree accepts).
        unsafe { CoTaskMemFree(out as *const _) };
        result
    }

    pub(super) fn set_location(folder: KnownFolder, path: &Path) -> io::Result<()> {
        let id = id(folder);
        let path_w = wide(path);
        // The shell uses COM underneath; initialise it for this thread when
        // nobody has. A thread that already runs COM in another mode answers
        // RPC_E_CHANGED_MODE, which is fine: COM is usable there.
        // SAFETY: no preconditions.
        let com = unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
        // SAFETY: `id` and `path_w` (NUL-terminated) outlive the call.
        let hr = unsafe { SHSetKnownFolderPath(&id, 0, std::ptr::null_mut(), path_w.as_ptr()) };
        if com >= 0 {
            // SAFETY: balances the successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        }
        if hr < 0 {
            return Err(hresult_error(hr));
        }
        // Let Explorer windows showing the folder refresh.
        // SAFETY: `path_w` is NUL-terminated and outlives the call.
        unsafe {
            SHChangeNotify(
                SHCNE_UPDATEDIR as i32,
                SHCNF_PATHW,
                path_w.as_ptr() as *const _,
                std::ptr::null(),
            )
        };
        Ok(())
    }

    pub(super) fn drive_kind(letter: char) -> DriveKind {
        const DRIVE_REMOVABLE: u32 = 2;
        const DRIVE_FIXED: u32 = 3;
        const DRIVE_REMOTE: u32 = 4;
        const DRIVE_CDROM: u32 = 5;
        const DRIVE_RAMDISK: u32 = 6;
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
}

#[cfg(not(windows))]
mod platform {
    use std::io;
    use std::path::{Path, PathBuf};

    use super::{DriveKind, KnownFolder};

    fn unsupported() -> io::Error {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "known folders exist only on Windows",
        )
    }

    pub(super) fn location(_folder: KnownFolder) -> io::Result<PathBuf> {
        Err(unsupported())
    }

    pub(super) fn set_location(_folder: KnownFolder, _path: &Path) -> io::Result<()> {
        Err(unsupported())
    }

    pub(super) fn drive_kind(_letter: char) -> DriveKind {
        DriveKind::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_round_trip() {
        for folder in KnownFolder::ALL {
            assert_eq!(KnownFolder::from_key(folder.key()), Some(folder));
        }
        assert_eq!(KnownFolder::from_key("startup"), None);
    }

    #[cfg(windows)]
    #[test]
    fn suggested_destination_keeps_the_user_name() {
        assert_eq!(
            suggested_destination(Path::new(r"C:\Users\me\Downloads"), Path::new(r"D:\")),
            Some(PathBuf::from(r"D:\me\Downloads"))
        );
        assert_eq!(
            suggested_destination(Path::new(r"E:\stuff\Videos"), Path::new(r"D:\")),
            Some(PathBuf::from(r"D:\Videos"))
        );
    }

    #[cfg(windows)]
    #[test]
    fn drive_kinds() {
        let real = SystemKnownFolders;
        let system = system_drive_letter().unwrap();
        assert_eq!(
            real.drive_kind(Path::new(&format!(r"{system}:\Users"))),
            DriveKind::System
        );
        assert_eq!(
            real.drive_kind(Path::new(r"\\server\share\x")),
            DriveKind::Network
        );
        assert_eq!(drive_letter(Path::new(r"\\?\d:\x")), Some('D'));
    }

    /// Reads (never changes) the real locations.
    #[cfg(windows)]
    #[test]
    fn real_locations_are_absolute() {
        for folder in KnownFolder::ALL {
            let path = SystemKnownFolders.location(folder).unwrap();
            assert!(path.is_absolute(), "{folder:?}: {}", path.display());
        }
    }
}
