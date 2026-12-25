//! Logical and on-disk size of a file.

use std::fs::Metadata;
use std::path::Path;

/// Computes file sizes for one volume.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Sizer {
    /// Allocation unit of the volume, in bytes.
    #[cfg_attr(not(windows), allow(dead_code))]
    cluster_size: u64,
}

impl Sizer {
    /// Creates a sizer for the volume that holds `root`.
    pub(crate) fn for_volume_of(root: &Path) -> Self {
        Sizer {
            cluster_size: platform::cluster_size(root).unwrap_or(4096).max(1),
        }
    }

    /// Returns `(logical, allocated)` sizes of a regular file.
    pub(crate) fn sizes(&self, path: &Path, metadata: &Metadata) -> (u64, u64) {
        let logical = metadata.len();
        (logical, platform::allocated(self, path, metadata, logical))
    }
}

#[cfg(windows)]
mod platform {
    #![allow(unsafe_code)]

    use std::ffi::OsStr;
    use std::fs::Metadata;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::MetadataExt;
    use std::path::Path;

    use windows_sys::Win32::Foundation::{GetLastError, NO_ERROR};
    use windows_sys::Win32::Storage::FileSystem::{
        GetCompressedFileSizeW, GetDiskFreeSpaceW, GetVolumePathNameW, FILE_ATTRIBUTE_COMPRESSED,
        FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
        FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_SPARSE_FILE, INVALID_FILE_SIZE,
    };

    use super::Sizer;

    /// Attributes for which the length says little about the space used:
    /// compressed and sparse files, and cloud placeholders (OneDrive) whose
    /// data may not be on the disk at all.
    const NOT_FULLY_ALLOCATED: u32 = FILE_ATTRIBUTE_COMPRESSED
        | FILE_ATTRIBUTE_SPARSE_FILE
        | FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_RECALL_ON_OPEN
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;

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

    pub(super) fn allocated(sizer: &Sizer, path: &Path, metadata: &Metadata, logical: u64) -> u64 {
        let bytes = if metadata.file_attributes() & NOT_FULLY_ALLOCATED != 0 {
            compressed_size(path).unwrap_or(logical)
        } else {
            logical
        };
        bytes.div_ceil(sizer.cluster_size) * sizer.cluster_size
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
    use std::fs::Metadata;
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;

    use super::Sizer;

    pub(super) fn cluster_size(_root: &Path) -> Option<u64> {
        None
    }

    pub(super) fn allocated(_: &Sizer, _: &Path, metadata: &Metadata, _: u64) -> u64 {
        metadata.blocks() * 512
    }
}
