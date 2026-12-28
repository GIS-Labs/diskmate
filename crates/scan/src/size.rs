//! Logical and on-disk size of a file, and its hard links.

use std::io;
use std::path::Path;

/// Identifies a file on its volume, whichever of its hard links it is
/// reached through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct FileId {
    pub(crate) volume: u64,
    pub(crate) index: u64,
}

/// What the scan needs to know about a regular file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileInfo {
    pub(crate) logical: u64,
    pub(crate) allocated: u64,
    /// Number of hard links (names) the file has on its volume.
    pub(crate) links: u32,
    /// `None` when it could not be read; the file then counts as having a
    /// single link.
    pub(crate) id: Option<FileId>,
}

/// Rounds `bytes` up to whole clusters.
pub(crate) fn round_up(bytes: u64, cluster_size: u64) -> u64 {
    let cluster_size = cluster_size.max(1);
    bytes.div_ceil(cluster_size) * cluster_size
}

/// Computes file sizes for one volume.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Sizer {
    /// Allocation unit of the volume, in bytes.
    cluster_size: u64,
}

impl Sizer {
    /// Creates a sizer for the volume that holds `root`.
    pub(crate) fn for_volume_of(root: &Path) -> Self {
        Sizer {
            cluster_size: platform::cluster_size(root).unwrap_or(4096).max(1),
        }
    }

    /// The most a file of length `logical` can take on disk: its length
    /// rounded up to whole clusters.
    pub(crate) fn max_allocated(&self, logical: u64) -> u64 {
        let cluster_size = self.cluster_size.max(1);
        logical.div_ceil(cluster_size).saturating_mul(cluster_size)
    }

    /// Sizes and hard links of the regular file at `path`.
    pub(crate) fn file_info(&self, path: &Path) -> io::Result<FileInfo> {
        platform::file_info(self, path)
    }
}

#[cfg(windows)]
mod platform {
    #![allow(unsafe_code)]

    use std::ffi::OsStr;
    use std::fs::OpenOptions;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;

    use windows_sys::Win32::Foundation::{GetLastError, HANDLE, NO_ERROR};
    use windows_sys::Win32::Storage::FileSystem::{
        FileCompressionInfo, GetCompressedFileSizeW, GetDiskFreeSpaceW, GetFileInformationByHandle,
        GetFileInformationByHandleEx, GetVolumePathNameW, BY_HANDLE_FILE_INFORMATION,
        FILE_COMPRESSION_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        INVALID_FILE_SIZE,
    };

    use super::{round_up, FileId, FileInfo, Sizer};
    use crate::NOT_FULLY_ALLOCATED;

    fn wide(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    pub(super) fn cluster_size(root: &Path) -> Option<u64> {
        let root = wide(root.as_os_str());
        let mut volume = vec![0u16; 1024];
        // SAFETY: `root` is NUL-terminated and `volume` is writable for the
        // length we pass.
        let ok = unsafe { GetVolumePathNameW(root.as_ptr(), volume.as_mut_ptr(), 1024) };
        if ok == 0 {
            return None;
        }
        let (mut sectors_per_cluster, mut bytes_per_sector, mut free, mut total) = (0, 0, 0, 0);
        // SAFETY: `volume` was NUL-terminated by GetVolumePathNameW and all
        // out-pointers point to live locals.
        let ok = unsafe {
            GetDiskFreeSpaceW(
                volume.as_ptr(),
                &mut sectors_per_cluster,
                &mut bytes_per_sector,
                &mut free,
                &mut total,
            )
        };
        (ok != 0).then(|| u64::from(sectors_per_cluster) * u64::from(bytes_per_sector))
    }

    pub(super) fn file_info(sizer: &Sizer, path: &Path) -> io::Result<FileInfo> {
        let (attributes, logical, links, id, queried) = match by_handle(path) {
            Ok((info, queried)) => (
                info.dwFileAttributes,
                (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow),
                info.nNumberOfLinks.max(1),
                Some(FileId {
                    volume: u64::from(info.dwVolumeSerialNumber),
                    index: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
                }),
                queried,
            ),
            // Files that cannot be opened even for their attributes, such
            // as pagefile.sys: the standard library falls back to the
            // directory entry.
            Err(_) => {
                let metadata = std::fs::symlink_metadata(path)?;
                (metadata.file_attributes(), metadata.len(), 1, None, None)
            }
        };
        // Files Windows compressed (`compact /exe`, CompactOS) look like
        // ordinary files from outside; only the stored size shows it.
        let stored = match queried {
            Some(stored) => stored.min(logical),
            None if attributes & NOT_FULLY_ALLOCATED != 0 => {
                compressed_size(path).unwrap_or(logical)
            }
            None => logical,
        };
        Ok(FileInfo {
            logical,
            allocated: round_up(stored, sizer.cluster_size),
            links,
            id,
        })
    }

    /// Opens the file itself (not a link's target) without asking for any
    /// access and reads its attributes, size, link count and file index,
    /// and the bytes it stores (as `GetCompressedFileSize` reports them:
    /// less than the length for compressed and sparse files) if available.
    fn by_handle(path: &Path) -> io::Result<(BY_HANDLE_FILE_INFORMATION, Option<u64>)> {
        let file = OpenOptions::new()
            .access_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        // SAFETY: an all-zero BY_HANDLE_FILE_INFORMATION is valid.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the handle is open for the duration of the call and
        // `info` is a live local.
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle() as HANDLE, &mut info) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut compression = FILE_COMPRESSION_INFO::default();
        // SAFETY: as above; the buffer is a live local of the size passed.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle() as HANDLE,
                FileCompressionInfo,
                (&mut compression as *mut FILE_COMPRESSION_INFO).cast(),
                std::mem::size_of::<FILE_COMPRESSION_INFO>() as u32,
            )
        };
        let stored = (ok != 0)
            .then(|| u64::try_from(compression.CompressedFileSize).ok())
            .flatten();
        Ok((info, stored))
    }

    /// Bytes actually stored for a compressed, sparse or placeholder file.
    fn compressed_size(path: &Path) -> Option<u64> {
        let path = wide(path.as_os_str());
        let mut high = 0u32;
        // SAFETY: `path` is NUL-terminated and `high` is a live local.
        let low = unsafe { GetCompressedFileSizeW(path.as_ptr(), &mut high) };
        // SAFETY: no preconditions.
        if low == INVALID_FILE_SIZE && unsafe { GetLastError() } != NO_ERROR {
            return None;
        }
        Some((u64::from(high) << 32) | u64::from(low))
    }
}

#[cfg(unix)]
mod platform {
    use std::io;
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;

    use super::{FileId, FileInfo, Sizer};

    pub(super) fn cluster_size(_root: &Path) -> Option<u64> {
        None
    }

    pub(super) fn file_info(_: &Sizer, path: &Path) -> io::Result<FileInfo> {
        let metadata = std::fs::symlink_metadata(path)?;
        Ok(FileInfo {
            logical: metadata.len(),
            allocated: metadata.blocks() * 512,
            links: u32::try_from(metadata.nlink()).unwrap_or(u32::MAX).max(1),
            id: Some(FileId {
                volume: metadata.dev(),
                index: metadata.ino(),
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds_up_to_clusters() {
        assert_eq!(round_up(0, 4096), 0);
        assert_eq!(round_up(1, 4096), 4096);
        assert_eq!(round_up(4096, 4096), 4096);
        assert_eq!(round_up(4097, 4096), 8192);
        assert_eq!(round_up(7, 0), 7);
    }
}
