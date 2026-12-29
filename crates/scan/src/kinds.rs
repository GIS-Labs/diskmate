//! File types, told apart by extension, and the space each type takes in
//! a directory (for the space map's colours).
//!
//! Kept compact: a scan of a system drive has hundreds of thousands of
//! directories, so a directory's own files are summed per type in KiB in
//! one `u32` each (36 bytes per directory).

use std::ffi::OsStr;

/// Number of [`FileKind`]s.
pub const KIND_COUNT: usize = 9;

/// What a file is, from its extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum FileKind {
    Video = 0,
    Image = 1,
    Audio = 2,
    /// Compressed archives and disk images.
    Archive = 3,
    /// Setup programs and installer packages.
    Installer = 4,
    /// Programs and libraries.
    Program = 5,
    /// Caches, temporary files, logs and dumps.
    Cache = 6,
    Document = 7,
    Other = 8,
}

impl FileKind {
    /// All kinds, in [`FileKind::index`] order.
    pub const ALL: [FileKind; KIND_COUNT] = [
        FileKind::Video,
        FileKind::Image,
        FileKind::Audio,
        FileKind::Archive,
        FileKind::Installer,
        FileKind::Program,
        FileKind::Cache,
        FileKind::Document,
        FileKind::Other,
    ];

    /// Position in [`FileKind::ALL`].
    pub fn index(self) -> usize {
        self as usize
    }

    /// The kind at `index`, if there is one.
    pub fn from_index(index: usize) -> Option<FileKind> {
        Self::ALL.get(index).copied()
    }

    /// The kind of a file called `name`.
    pub fn of_name(name: &OsStr) -> FileKind {
        match name.to_str() {
            Some(name) => Self::of_str(name),
            None => Self::of_str(&name.to_string_lossy()),
        }
    }

    /// The kind of a file called `name`, given as UTF-16 (as NTFS stores
    /// it).
    pub fn of_utf16(name: &[u16]) -> FileKind {
        let Some(dot) = name.iter().rposition(|&c| c == u16::from(b'.')) else {
            return FileKind::Other;
        };
        let ext = &name[dot + 1..];
        // Extensions we know are short and ASCII.
        let mut buf = [0u8; 8];
        if ext.is_empty() || ext.len() > buf.len() {
            return FileKind::Other;
        }
        for (slot, &c) in buf.iter_mut().zip(ext) {
            match u8::try_from(c) {
                Ok(b) if b.is_ascii() => *slot = b.to_ascii_lowercase(),
                _ => return FileKind::Other,
            }
        }
        std::str::from_utf8(&buf[..ext.len()]).map_or(FileKind::Other, Self::of_extension)
    }

    fn of_str(name: &str) -> FileKind {
        let Some((_, ext)) = name.rsplit_once('.') else {
            return FileKind::Other;
        };
        if ext.is_empty() || ext.len() > 8 {
            return FileKind::Other;
        }
        Self::of_extension(&ext.to_ascii_lowercase())
    }

    /// The kind of a lower-case extension without the dot.
    pub fn of_extension(ext: &str) -> FileKind {
        match ext {
            "mp4" | "mkv" | "mov" | "avi" | "wmv" | "flv" | "webm" | "m4v" | "mpg" | "mpeg"
            | "ts" | "m2ts" | "mts" | "3gp" | "vob" | "rmvb" | "rm" | "f4v" => FileKind::Video,
            "jpg" | "jpeg" | "png" | "gif" | "bmp" | "webp" | "heic" | "heif" | "tif" | "tiff"
            | "raw" | "cr2" | "cr3" | "nef" | "arw" | "dng" | "psd" | "svg" | "ico" | "avif" => {
                FileKind::Image
            }
            "mp3" | "wav" | "flac" | "aac" | "m4a" | "ogg" | "wma" | "opus" | "aiff" | "ape"
            | "mid" | "midi" => FileKind::Audio,
            "zip" | "7z" | "rar" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "lz4" | "cab"
            | "iso" | "img" | "vhd" | "vhdx" | "vmdk" | "wim" | "esd" | "jar" | "nupkg" | "whl"
            | "crx" => FileKind::Archive,
            "msi" | "msix" | "msixbundle" | "appx" | "appxbundle" | "msp" | "msu" => {
                FileKind::Installer
            }
            "exe" | "dll" | "sys" | "ocx" | "drv" | "efi" | "so" | "node" | "pyd" | "lib"
            | "pdb" | "obj" | "o" | "a" | "bin" | "com" | "winmd" | "mui" | "pak" | "asar"
            | "wasm" | "jsc" => FileKind::Program,
            "tmp" | "temp" | "cache" | "log" | "etl" | "dmp" | "mdmp" | "hdmp" | "old" | "bak"
            | "part" | "crdownload" | "partial" | "download" | "blob" | "chk" | "evtx" | "pf" => {
                FileKind::Cache
            }
            "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt" | "ods" | "odp"
            | "rtf" | "txt" | "md" | "csv" | "epub" | "pages" | "key" | "numbers" | "wps"
            | "et" | "dps" | "one" | "pst" | "ost" | "eml" | "msg" => FileKind::Document,
            _ => FileKind::Other,
        }
    }
}

/// Space on disk by file kind, in KiB (each file rounded up), saturating
/// at 4 TiB per kind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KindSizes(pub [u32; KIND_COUNT]);

impl KindSizes {
    /// Counts a file of `kind` taking `bytes` on disk.
    pub fn add(&mut self, kind: FileKind, bytes: u64) {
        let kib = u32::try_from(bytes.div_ceil(1024)).unwrap_or(u32::MAX);
        let slot = &mut self.0[kind.index()];
        *slot = slot.saturating_add(kib);
    }

    /// Adds every kind of `other`.
    pub fn merge(&mut self, other: &KindSizes) {
        for (a, b) in self.0.iter_mut().zip(other.0) {
            *a = a.saturating_add(b);
        }
    }

    /// Bytes (as counted, in whole KiB) of `kind`.
    pub fn bytes(&self, kind: FileKind) -> u64 {
        u64::from(self.0[kind.index()]) * 1024
    }

    /// Whether no file was counted.
    pub fn is_empty(&self) -> bool {
        self.0.iter().all(|&k| k == 0)
    }

    /// The kind that takes the most space, if any file was counted. Ties go
    /// to the kind listed first.
    pub fn dominant(&self) -> Option<FileKind> {
        let mut best: Option<(FileKind, u32)> = None;
        for kind in FileKind::ALL {
            let v = self.0[kind.index()];
            if v > 0 && best.is_none_or(|(_, b)| v > b) {
                best = Some((kind, v));
            }
        }
        best.map(|(k, _)| k)
    }

    /// The kinds that take space, largest first.
    pub fn ranked(&self) -> Vec<(FileKind, u64)> {
        let mut out: Vec<(FileKind, u64)> = FileKind::ALL
            .iter()
            .map(|&k| (k, self.bytes(k)))
            .filter(|&(_, b)| b > 0)
            .collect();
        out.sort_by_key(|&(k, b)| (std::cmp::Reverse(b), k));
        out
    }

    /// Non-empty kinds as `(index, KiB)`, for sending over a pipe.
    pub fn to_pairs(&self) -> Vec<(u8, u32)> {
        self.0
            .iter()
            .enumerate()
            .filter(|(_, &k)| k > 0)
            .map(|(i, &k)| (i as u8, k))
            .collect()
    }

    /// Back from [`KindSizes::to_pairs`]; unknown kinds are ignored.
    pub fn from_pairs(pairs: &[(u8, u32)]) -> KindSizes {
        let mut out = KindSizes::default();
        for &(i, k) in pairs {
            if let Some(slot) = out.0.get_mut(usize::from(i)) {
                *slot = slot.saturating_add(k);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_come_from_the_extension() {
        assert_eq!(FileKind::of_name(OsStr::new("clip.MP4")), FileKind::Video);
        assert_eq!(FileKind::of_name(OsStr::new("a.b.jpeg")), FileKind::Image);
        assert_eq!(
            FileKind::of_name(OsStr::new("setup.msi")),
            FileKind::Installer
        );
        assert_eq!(FileKind::of_name(OsStr::new("x.dll")), FileKind::Program);
        assert_eq!(FileKind::of_name(OsStr::new("y.tmp")), FileKind::Cache);
        assert_eq!(FileKind::of_name(OsStr::new("Makefile")), FileKind::Other);
        assert_eq!(FileKind::of_name(OsStr::new("trailing.")), FileKind::Other);
        assert_eq!(
            FileKind::of_name(OsStr::new("报告.docx")),
            FileKind::Document
        );
        let utf16: Vec<u16> = "Movie.MKV".encode_utf16().collect();
        assert_eq!(FileKind::of_utf16(&utf16), FileKind::Video);
        let utf16: Vec<u16> = "照片.png".encode_utf16().collect();
        assert_eq!(FileKind::of_utf16(&utf16), FileKind::Image);
        let utf16: Vec<u16> = "a.文档".encode_utf16().collect();
        assert_eq!(FileKind::of_utf16(&utf16), FileKind::Other);
        for (i, kind) in FileKind::ALL.iter().enumerate() {
            assert_eq!(kind.index(), i);
            assert_eq!(FileKind::from_index(i), Some(*kind));
        }
    }

    #[test]
    fn sizes_add_up_by_kind() {
        let mut s = KindSizes::default();
        assert!(s.is_empty());
        assert_eq!(s.dominant(), None);
        s.add(FileKind::Video, 4096);
        s.add(FileKind::Image, 1);
        s.add(FileKind::Image, 8192);
        assert_eq!(s.bytes(FileKind::Image), 9 * 1024);
        assert_eq!(s.dominant(), Some(FileKind::Image));
        let mut t = KindSizes::default();
        t.add(FileKind::Video, u64::MAX);
        t.merge(&s);
        assert_eq!(t.0[FileKind::Video.index()], u32::MAX);
        assert_eq!(
            s.ranked(),
            vec![(FileKind::Image, 9 * 1024), (FileKind::Video, 4096)]
        );
        assert_eq!(KindSizes::from_pairs(&s.to_pairs()), s);
    }
}
