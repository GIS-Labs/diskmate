//! Small system queries: free space, elevation, console text decoding.

use std::io;
use std::path::Path;

/// Bytes available to the current user on the volume that holds `path`.
/// `path` does not have to exist; its nearest existing ancestor is used.
pub fn available_space(path: &Path) -> io::Result<u64> {
    let existing = path
        .ancestors()
        .find(|p| p.exists())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no existing ancestor"))?;
    Ok(platform::disk_space(existing)?.0)
}

/// Bytes available to the current user and total size of the volume that
/// holds `path`, as `(available, total)`. Same lookup as
/// [`available_space`].
pub fn disk_space(path: &Path) -> io::Result<(u64, u64)> {
    let existing = path
        .ancestors()
        .find(|p| p.exists())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no existing ancestor"))?;
    platform::disk_space(existing)
}

/// Whether diskmate runs with administrator rights.
pub fn is_elevated() -> bool {
    platform::is_elevated()
}

/// The Windows system directory (`C:\Windows\System32`), as Windows itself
/// reports it. Programs that ship with Windows are started from here by full
/// path, never looked up in the current directory or on `PATH`.
pub fn system_dir() -> Option<std::path::PathBuf> {
    platform::system_dir()
}

/// Full path of a program that ships with Windows, such as `cmd.exe`, in
/// the system directory. Always start these by full path:
/// `Command::new("cmd.exe")` looks in the program's own folder first,
/// which is user-writable for a portable diskmate, so a planted
/// `cmd.exe` there would run instead (with administrator rights in the
/// elevated helper). Outside Windows, where there is no system directory,
/// the bare name is returned.
pub fn system_program(name: &str) -> std::path::PathBuf {
    match system_dir() {
        Some(dir) => dir.join(name),
        None => std::path::PathBuf::from(name),
    }
}

/// The 8.3 short form of an existing path, if the volume keeps short names.
pub(crate) fn short_path(path: &Path) -> Option<std::path::PathBuf> {
    platform::short_path(path)
}

/// Turns console program output into text: UTF-8 when it is valid UTF-8,
/// otherwise the OEM code page (what DISM and diskpart print on a Chinese
/// system).
pub(crate) fn decode_console(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => platform::decode_oem(bytes)
            .unwrap_or_else(|| String::from_utf8_lossy(bytes).into_owned()),
    }
}

#[cfg(windows)]
mod platform {
    #![allow(unsafe_code)]

    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows_sys::Win32::Globalization::MultiByteToWideChar;
    use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetShortPathNameW};
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    use windows_sys::Win32::UI::Shell::IsUserAnAdmin;

    const CP_OEMCP: u32 = 1;

    pub(super) fn disk_space(path: &Path) -> io::Result<(u64, u64)> {
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let (mut available, mut total, mut free) = (0u64, 0u64, 0u64);
        // SAFETY: `wide` is NUL-terminated and the out-pointers point to
        // live locals.
        let ok =
            unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, &mut total, &mut free) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((available, total))
    }

    pub(super) fn short_path(path: &Path) -> Option<std::path::PathBuf> {
        use std::os::windows::ffi::OsStringExt;
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: `wide` is NUL-terminated; a null buffer of length 0 asks
        // for the required length.
        let needed = unsafe { GetShortPathNameW(wide.as_ptr(), std::ptr::null_mut(), 0) };
        if needed == 0 {
            return None;
        }
        let mut buf = vec![0u16; needed as usize];
        // SAFETY: `buf` is writable for `needed` elements.
        let len = unsafe { GetShortPathNameW(wide.as_ptr(), buf.as_mut_ptr(), needed) };
        if len == 0 || len >= needed {
            return None;
        }
        buf.truncate(len as usize);
        Some(std::ffi::OsString::from_wide(&buf).into())
    }

    pub(super) fn system_dir() -> Option<std::path::PathBuf> {
        use std::os::windows::ffi::OsStringExt;
        let mut buf = vec![0u16; 260];
        loop {
            let size = u32::try_from(buf.len()).ok()?;
            // SAFETY: `buf` is writable for `size` elements.
            let len = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), size) };
            if len == 0 {
                return None;
            }
            if len < size {
                buf.truncate(len as usize);
                return Some(std::ffi::OsString::from_wide(&buf).into());
            }
            // Too small: `len` is the size needed, including the NUL.
            buf.resize(len as usize, 0);
        }
    }

    pub(super) fn is_elevated() -> bool {
        // SAFETY: no preconditions.
        unsafe { IsUserAnAdmin() != 0 }
    }

    pub(super) fn decode_oem(bytes: &[u8]) -> Option<String> {
        if bytes.is_empty() {
            return Some(String::new());
        }
        let len = i32::try_from(bytes.len()).ok()?;
        // SAFETY: the input pointer and length describe `bytes`; a null
        // output buffer asks for the required length.
        let needed = unsafe {
            MultiByteToWideChar(CP_OEMCP, 0, bytes.as_ptr(), len, std::ptr::null_mut(), 0)
        };
        if needed <= 0 {
            return None;
        }
        let mut wide = vec![0u16; needed as usize];
        // SAFETY: `wide` is writable for `needed` elements.
        let written = unsafe {
            MultiByteToWideChar(CP_OEMCP, 0, bytes.as_ptr(), len, wide.as_mut_ptr(), needed)
        };
        if written <= 0 {
            return None;
        }
        wide.truncate(written as usize);
        Some(String::from_utf16_lossy(&wide))
    }
}

#[cfg(not(windows))]
mod platform {
    use std::io;
    use std::path::Path;

    pub(super) fn disk_space(_path: &Path) -> io::Result<(u64, u64)> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "free space is only checked on Windows",
        ))
    }

    pub(super) fn short_path(_path: &Path) -> Option<std::path::PathBuf> {
        None
    }

    pub(super) fn system_dir() -> Option<std::path::PathBuf> {
        None
    }

    pub(super) fn is_elevated() -> bool {
        false
    }

    pub(super) fn decode_oem(_bytes: &[u8]) -> Option<String> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_output_is_kept() {
        assert_eq!(decode_console("清理 ok".as_bytes()), "清理 ok");
    }

    #[cfg(windows)]
    #[test]
    fn system_dir_is_an_absolute_system32() {
        let dir = system_dir().unwrap();
        assert!(dir.is_absolute(), "{}", dir.display());
        assert!(dir.join("cmd.exe").is_file(), "{}", dir.display());
        assert!(dir
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("System32")));
    }

    /// Every Windows program diskmate starts itself comes from System32 by
    /// full path, never from diskmate's own folder or `PATH`.
    #[cfg(windows)]
    #[test]
    fn windows_programs_are_started_from_the_system_directory() {
        let system = system_dir().unwrap();
        for name in ["cmd.exe", "taskkill.exe", "tasklist.exe", "diskpart.exe"] {
            let path = system_program(name);
            assert!(path.is_absolute(), "{}", path.display());
            assert_eq!(path.parent(), Some(system.as_path()), "{}", path.display());
            assert!(path.is_file(), "{}", path.display());
        }
        // The command line and the virtual disk script go through them.
        assert_eq!(
            std::path::Path::new(crate::command::shell("x").get_program()),
            system_program("cmd.exe")
        );
        assert_eq!(
            std::path::Path::new(crate::vdisk::diskpart("x").0.get_program()),
            system_program("diskpart.exe")
        );
    }

    #[cfg(windows)]
    #[test]
    fn free_space_of_a_missing_path_uses_its_ancestor() {
        let dir = tempfile::tempdir().unwrap();
        let space = available_space(&dir.path().join("not/yet")).unwrap();
        assert!(space > 0);
    }
}
