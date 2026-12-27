//! Fast scan of a whole NTFS volume from its master file table (MFT).
//!
//! Instead of listing every directory, [`scan`] reads the volume's MFT in
//! large sequential chunks and builds the same [`DirTree`] the directory
//! walk ([`crate::scan`]) builds, with the same rules:
//!
//! - Logical size is the length of the unnamed data stream; on-disk size is
//!   the length, or for compressed, sparse and cloud placeholder files the
//!   bytes actually stored, rounded up to whole clusters.
//! - Symbolic links, junctions and mount points are neither followed nor
//!   sized.
//! - A file with several hard links counts once, in the deepest directory
//!   holding all its links.
//! - NTFS metadata files (`$MFT`, `$LogFile`, `$Extend\...`), which no
//!   directory listing shows, are left out.
//!
//! Differences that remain: the MFT also shows what the walk cannot read
//! (for example `System Volume Information`, which only SYSTEM may list),
//! and files Windows compressed (`compact /exe`) count with their
//! compressed size.
//!
//! Reading the MFT needs administrator rights (the volume is opened
//! directly) and only works for NTFS volumes, scanned from their root. The
//! app falls back to the walk whenever [`scan`] fails.

mod build;
mod record;

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::{CancelToken, Progress, ScanOptions, ScanOutput, Skipped};

/// Why the MFT could not be read; the walk is used instead.
#[derive(Debug)]
pub enum MftError {
    /// The root is not the root of a drive (`C:\`).
    NotADriveRoot(PathBuf),
    /// Opening the volume needs administrator rights.
    NeedsAdmin,
    /// The volume is not NTFS.
    NotNtfs,
    /// The MFT has a layout this reader does not handle, or is damaged.
    Unsupported(String),
    /// Reading the volume failed.
    Io(std::io::Error),
    /// Only available on Windows.
    NotWindows,
    /// The scan was cancelled through its [`CancelToken`].
    Cancelled,
}

impl fmt::Display for MftError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MftError::NotADriveRoot(path) => {
                write!(f, "{} is not the root of a drive", path.display())
            }
            MftError::NeedsAdmin => f.write_str("reading the MFT needs administrator rights"),
            MftError::NotNtfs => f.write_str("the volume is not NTFS"),
            MftError::Unsupported(why) => write!(f, "cannot read the MFT: {why}"),
            MftError::Io(err) => write!(f, "reading the volume failed: {err}"),
            MftError::NotWindows => f.write_str("the MFT can only be read on Windows"),
            MftError::Cancelled => f.write_str("scan cancelled"),
        }
    }
}

impl std::error::Error for MftError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            MftError::Io(err) => Some(err),
            _ => None,
        }
    }
}

/// The drive letter of `root` if it is a drive root such as `C:\`.
pub fn drive_letter(root: &Path) -> Option<char> {
    let text = root.to_str()?;
    let mut chars = text.chars();
    let letter = chars.next().filter(char::is_ascii_alphabetic)?;
    match chars.as_str() {
        ":\\" | ":/" => Some(letter.to_ascii_uppercase()),
        _ => None,
    }
}

/// Scans the NTFS volume whose root is `options.root` from its MFT.
///
/// Blocks until the scan finishes. `on_progress` is called at most once per
/// [`ScanOptions::progress_interval`] while the MFT is read, and once more
/// at the end. [`ScanOptions::threads`] is ignored: the reading is
/// sequential.
pub fn scan(
    options: &ScanOptions,
    cancel: &CancelToken,
    mut on_progress: impl FnMut(&Progress),
) -> Result<ScanOutput, MftError> {
    let started = Instant::now();
    let letter =
        drive_letter(&options.root).ok_or_else(|| MftError::NotADriveRoot(options.root.clone()))?;
    let mut records = build::Records::default();
    let mut progress = Progress {
        dirs: 1,
        current_dir: options.root.clone(),
        ..Progress::default()
    };
    let mut last_report = Instant::now();
    let cluster_size = volume::read(letter, cancel, |number, buf| {
        match record::parse(buf) {
            Ok(Some(record)) => records.add(number, record),
            Ok(None) => {}
            Err(_) => records.add_damaged(),
        }
        if last_report.elapsed() >= options.progress_interval {
            progress.files = records.files;
            progress.dirs = records.dirs;
            progress.logical = records.logical;
            on_progress(&progress);
            last_report = Instant::now();
        }
    })?;
    if cancel.is_cancelled() {
        return Err(MftError::Cancelled);
    }
    let damaged = records.damaged;
    let tree = records.into_tree(&options.root, &options.exclude_dirs, cluster_size);
    let total = tree.node(tree.root()).total;
    progress.files = total.files;
    progress.dirs = tree.len() as u64;
    progress.logical = total.logical;
    progress.allocated = total.allocated;
    on_progress(&progress);
    let skipped = if damaged > 0 {
        vec![Skipped {
            path: options.root.clone(),
            reason: format!("{damaged} MFT records could not be read"),
        }]
    } else {
        Vec::new()
    };
    Ok(ScanOutput {
        tree,
        skipped,
        elapsed: started.elapsed(),
    })
}

#[cfg(windows)]
mod volume {
    #![allow(unsafe_code)]

    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::windows::fs::FileExt;
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::Ioctl::{FSCTL_GET_NTFS_VOLUME_DATA, NTFS_VOLUME_DATA_BUFFER};
    use windows_sys::Win32::System::IO::DeviceIoControl;

    use super::record::{self, Extent};
    use super::MftError;
    use crate::CancelToken;

    /// Bytes read from the volume at a time.
    const CHUNK: u64 = 4 << 20;

    /// Reads every record of the MFT of drive `letter` and passes it to
    /// `on_record` with its record number. Returns the cluster size.
    pub(super) fn read(
        letter: char,
        cancel: &CancelToken,
        mut on_record: impl FnMut(u64, &mut [u8]),
    ) -> Result<u64, MftError> {
        let volume = OpenOptions::new()
            .read(true)
            .open(format!(r"\\.\{letter}:"))
            .map_err(|err| match err.kind() {
                io::ErrorKind::PermissionDenied => MftError::NeedsAdmin,
                _ => MftError::Io(err),
            })?;
        let data = volume_data(&volume)?;
        let cluster = u64::from(data.BytesPerCluster);
        let record_size = u64::from(data.BytesPerFileRecordSegment);
        if cluster == 0
            || !(256..=65536).contains(&record_size)
            || !CHUNK.is_multiple_of(record_size)
        {
            return Err(MftError::Unsupported(format!(
                "cluster size {cluster}, record size {record_size}"
            )));
        }
        let start = u64::try_from(data.MftStartLcn)
            .map_err(|_| MftError::Unsupported("negative MFT start".into()))?;

        // Record 0 describes where the rest of the MFT lies. Read a whole
        // cluster (or record, if larger) so the read stays sector-aligned.
        let mut first = vec![0u8; cluster.max(record_size) as usize];
        volume
            .seek_read(&mut first, start * cluster)
            .map_err(MftError::Io)?;
        let (extents, size) = record::mft_extents(&mut first[..record_size as usize])
            .map_err(|err| MftError::Unsupported(err.to_string()))?;
        let valid = u64::try_from(data.MftValidDataLength).unwrap_or(size);
        let total = size.min(valid);

        let mut buf = vec![0u8; CHUNK as usize];
        let mut offset_in_mft = 0u64;
        for Extent { lcn, clusters } in extents {
            let Some(lcn) = lcn else {
                return Err(MftError::Unsupported("sparse run in $MFT".into()));
            };
            let mut done = 0u64;
            let len = clusters * cluster;
            if !len.is_multiple_of(record_size) {
                // Records split across extents (clusters smaller than
                // records); not handled.
                return Err(MftError::Unsupported(format!(
                    "MFT extent of {len} bytes, records of {record_size}"
                )));
            }
            while done < len && offset_in_mft < total {
                if cancel.is_cancelled() {
                    return Err(MftError::Cancelled);
                }
                let want = (len - done).min(CHUNK);
                let chunk = &mut buf[..want as usize];
                read_exact_at(&volume, chunk, lcn * cluster + done)?;
                for (i, rec) in chunk.chunks_exact_mut(record_size as usize).enumerate() {
                    let at = offset_in_mft + i as u64 * record_size;
                    if at >= total {
                        break;
                    }
                    on_record(at / record_size, rec);
                }
                done += want;
                offset_in_mft += want;
            }
        }
        Ok(cluster)
    }

    fn read_exact_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> Result<(), MftError> {
        while !buf.is_empty() {
            let n = file.seek_read(buf, offset).map_err(MftError::Io)?;
            if n == 0 {
                return Err(MftError::Io(io::ErrorKind::UnexpectedEof.into()));
            }
            buf = &mut buf[n..];
            offset += n as u64;
        }
        Ok(())
    }

    /// Asks NTFS for the volume's geometry; fails on other file systems.
    fn volume_data(volume: &File) -> Result<NTFS_VOLUME_DATA_BUFFER, MftError> {
        // SAFETY: an all-zero NTFS_VOLUME_DATA_BUFFER is valid.
        let mut data: NTFS_VOLUME_DATA_BUFFER = unsafe { std::mem::zeroed() };
        let mut returned = 0u32;
        // SAFETY: the handle is open for the call; the output buffer is a
        // live local of the size passed; no input, synchronous call.
        let ok = unsafe {
            DeviceIoControl(
                volume.as_raw_handle() as HANDLE,
                FSCTL_GET_NTFS_VOLUME_DATA,
                std::ptr::null(),
                0,
                (&mut data as *mut NTFS_VOLUME_DATA_BUFFER).cast(),
                std::mem::size_of::<NTFS_VOLUME_DATA_BUFFER>() as u32,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(MftError::NotNtfs);
        }
        Ok(data)
    }
}

#[cfg(not(windows))]
mod volume {
    use super::MftError;
    use crate::CancelToken;

    pub(super) fn read(
        _letter: char,
        _cancel: &CancelToken,
        _on_record: impl FnMut(u64, &mut [u8]),
    ) -> Result<u64, MftError> {
        Err(MftError::NotWindows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_drive_roots_qualify() {
        assert_eq!(drive_letter(Path::new(r"C:\")), Some('C'));
        assert_eq!(drive_letter(Path::new("d:/")), Some('D'));
        for path in [r"C:", r"C:\Users", r"\\server\share\", "/", r"1:\", ""] {
            assert_eq!(drive_letter(Path::new(path)), None, "{path}");
        }
    }

    #[test]
    fn other_roots_are_refused_before_touching_the_disk() {
        let err = scan(
            &ScanOptions::new(r"C:\Windows"),
            &CancelToken::new(),
            |_| {},
        )
        .unwrap_err();
        assert!(matches!(err, MftError::NotADriveRoot(_)), "{err}");
    }
}
