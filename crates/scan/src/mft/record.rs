//! Parsing NTFS file records (the entries of the master file table).
//!
//! Only what the scan needs is read: whether the record is in use and a
//! directory, its file attributes, its names (hard links) with their parent
//! directories, its reparse tag, and the sizes of its unnamed data stream
//! and of the `WofCompressedData` stream of files compressed by Windows
//! (`compact /exe`, CompactOS).
//!
//! Layouts follow the NTFS on-disk format as documented by the Linux
//! kernel's ntfs3 driver and the NTFS documentation of the Linux-NTFS
//! project.

use std::fmt;

/// Record number of the root directory.
pub(crate) const ROOT: u64 = 5;

/// Records below this number are NTFS metadata files ($MFT, $LogFile, ...)
/// that no directory listing shows; the root directory is the exception.
pub(crate) const FIRST_NORMAL: u64 = 16;

/// The update sequence array protects every 512 bytes of a record.
const SEQUENCE_STRIDE: usize = 512;

const FLAG_IN_USE: u16 = 0x0001;
const FLAG_DIRECTORY: u16 = 0x0002;

const ATTR_STANDARD_INFORMATION: u32 = 0x10;
const ATTR_FILE_NAME: u32 = 0x30;
const ATTR_DATA: u32 = 0x80;
const ATTR_REPARSE_POINT: u32 = 0xC0;
const ATTR_END: u32 = 0xFFFF_FFFF;

/// `$FILE_NAME` namespace of the 8.3 short name that duplicates a long name.
const NAMESPACE_DOS: u8 = 2;

/// `FILE_ATTRIBUTE_REPARSE_POINT`.
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// Name of the stream in which Windows keeps the data of files it
/// compressed (Windows Overlay Filter).
const WOF_STREAM: &str = "WofCompressedData";

/// The low 48 bits of a file reference are the record number.
const RECORD_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;

/// Why a record could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RecordError {
    /// The record header is not `FILE` (for example `BAAD`).
    BadMagic,
    /// A sector of the record was not written completely.
    TornWrite,
    /// An offset or length points outside the record.
    OutOfBounds(&'static str),
}

impl fmt::Display for RecordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RecordError::BadMagic => f.write_str("not a file record"),
            RecordError::TornWrite => f.write_str("incompletely written record"),
            RecordError::OutOfBounds(what) => write!(f, "{what} lies outside the record"),
        }
    }
}

/// One name (hard link) of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Name {
    /// Record number of the directory that holds the name.
    pub(crate) parent: u64,
    /// The name, UTF-16.
    pub(crate) name: Vec<u16>,
}

/// Sizes of a data stream.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Stream {
    /// Length of the stream ("Size" in Explorer).
    pub(crate) size: u64,
    /// Bytes actually stored for a compressed or sparse stream, which is what
    /// `GetCompressedFileSize` reports; the length for other streams.
    pub(crate) stored: u64,
}

/// What the scan uses of one file record. Attributes may be spread over a
/// base record and extension records; each of them parses into a `Record`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Record {
    /// Record number of the base record when this is an extension record.
    pub(crate) base: Option<u64>,
    pub(crate) is_dir: bool,
    /// File attributes from `$STANDARD_INFORMATION`.
    pub(crate) attributes: Option<u32>,
    /// Names other than 8.3 short names.
    pub(crate) names: Vec<Name>,
    pub(crate) reparse_tag: Option<u32>,
    /// The unnamed data stream (only from the attribute that starts at the
    /// stream's first cluster, which carries the sizes).
    pub(crate) data: Option<Stream>,
    /// The `WofCompressedData` stream.
    pub(crate) wof: Option<Stream>,
}

/// UTF-16 code units from little-endian bytes.
fn utf16_units(raw: &[u8]) -> Vec<u16> {
    raw.as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect()
}

pub(crate) fn u16_at(buf: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(buf.get(at..at + 2)?.try_into().ok()?))
}

pub(crate) fn u32_at(buf: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(buf.get(at..at + 4)?.try_into().ok()?))
}

pub(crate) fn u64_at(buf: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(buf.get(at..at + 8)?.try_into().ok()?))
}

/// Undoes the update sequence protection in place: the last two bytes of
/// every 512-byte block were replaced on disk by the sequence number and
/// are restored from the array. A block whose last bytes do not match the
/// sequence number was not written completely.
pub(crate) fn apply_fixups(buf: &mut [u8]) -> Result<(), RecordError> {
    let offset = u16_at(buf, 4).ok_or(RecordError::OutOfBounds("header"))? as usize;
    let count = u16_at(buf, 6).ok_or(RecordError::OutOfBounds("header"))? as usize;
    if count == 0 {
        return Err(RecordError::OutOfBounds("update sequence"));
    }
    let array_end = offset + 2 * count;
    if array_end > buf.len() || (count - 1) * SEQUENCE_STRIDE > buf.len() {
        return Err(RecordError::OutOfBounds("update sequence"));
    }
    let check = [buf[offset], buf[offset + 1]];
    for i in 1..count {
        let at = i * SEQUENCE_STRIDE - 2;
        if buf[at..at + 2] != check {
            return Err(RecordError::TornWrite);
        }
        let entry = offset + 2 * i;
        buf[at] = buf[entry];
        buf[at + 1] = buf[entry + 1];
    }
    Ok(())
}

/// One attribute of a record.
pub(crate) struct Attribute<'a> {
    pub(crate) kind: u32,
    /// The whole attribute, header included.
    pub(crate) bytes: &'a [u8],
}

impl<'a> Attribute<'a> {
    pub(crate) fn non_resident(&self) -> bool {
        self.bytes[8] != 0
    }

    fn flags(&self) -> u16 {
        u16_at(self.bytes, 12).unwrap_or(0)
    }

    /// The attribute's name (for example a stream name), UTF-16.
    pub(crate) fn name(&self) -> Result<Vec<u16>, RecordError> {
        let len = self.bytes[9] as usize;
        let offset = u16_at(self.bytes, 10).unwrap_or(0) as usize;
        let raw = self
            .bytes
            .get(offset..offset + 2 * len)
            .ok_or(RecordError::OutOfBounds("attribute name"))?;
        Ok(utf16_units(raw))
    }

    /// The value of a resident attribute.
    pub(crate) fn value(&self) -> Result<&'a [u8], RecordError> {
        let len = u32_at(self.bytes, 16).ok_or(RecordError::OutOfBounds("attribute"))? as usize;
        let offset = u16_at(self.bytes, 20).ok_or(RecordError::OutOfBounds("attribute"))? as usize;
        self.bytes
            .get(offset..offset + len)
            .ok_or(RecordError::OutOfBounds("attribute value"))
    }

    /// First cluster (VCN) a non-resident attribute describes.
    pub(crate) fn lowest_vcn(&self) -> u64 {
        u64_at(self.bytes, 16).unwrap_or(0)
    }

    /// Run list of a non-resident attribute.
    pub(crate) fn runs(&self) -> Result<&'a [u8], RecordError> {
        let offset = u16_at(self.bytes, 32).ok_or(RecordError::OutOfBounds("attribute"))? as usize;
        self.bytes
            .get(offset..)
            .ok_or(RecordError::OutOfBounds("run list"))
    }

    /// Sizes of a data stream.
    fn stream(&self) -> Result<Stream, RecordError> {
        if !self.non_resident() {
            let len = self.value()?.len() as u64;
            return Ok(Stream {
                size: len,
                stored: len,
            });
        }
        let size = u64_at(self.bytes, 48).ok_or(RecordError::OutOfBounds("attribute"))?;
        // Compressed and sparse attributes have a longer header with the
        // number of bytes actually allocated.
        const COMPRESSED: u16 = 0x0001;
        const SPARSE: u16 = 0x8000;
        let runs_offset = u16_at(self.bytes, 32).unwrap_or(0);
        let stored = if self.flags() & (COMPRESSED | SPARSE) != 0 && runs_offset >= 72 {
            u64_at(self.bytes, 64).ok_or(RecordError::OutOfBounds("attribute"))?
        } else {
            size
        };
        Ok(Stream { size, stored })
    }
}

/// Header fields of a record whose fixups have been applied.
struct Header {
    flags: u16,
    attributes_offset: usize,
    used: usize,
    base: u64,
}

fn header(buf: &[u8]) -> Result<Header, RecordError> {
    let bad = RecordError::OutOfBounds("header");
    Ok(Header {
        flags: u16_at(buf, 22).ok_or(bad.clone())?,
        attributes_offset: u16_at(buf, 20).ok_or(bad.clone())? as usize,
        used: (u32_at(buf, 24).ok_or(bad.clone())? as usize).min(buf.len()),
        base: u64_at(buf, 32).ok_or(bad)? & RECORD_MASK,
    })
}

/// The attributes of a record whose fixups have been applied.
pub(crate) fn attributes(buf: &[u8]) -> Result<Vec<Attribute<'_>>, RecordError> {
    let header = header(buf)?;
    let mut at = header.attributes_offset;
    let mut list = Vec::new();
    while at + 8 <= header.used {
        let kind = u32_at(buf, at).ok_or(RecordError::OutOfBounds("attribute"))?;
        if kind == ATTR_END {
            break;
        }
        let len = u32_at(buf, at + 4).ok_or(RecordError::OutOfBounds("attribute"))? as usize;
        if len < 24 || at + len > header.used {
            return Err(RecordError::OutOfBounds("attribute"));
        }
        list.push(Attribute {
            kind,
            bytes: &buf[at..at + len],
        });
        at += len;
    }
    Ok(list)
}

/// Parses one record. `buf` is the raw record as read from the disk; its
/// fixups are applied in place. Returns `None` for records not in use
/// (free records are often all zeros).
pub(crate) fn parse(buf: &mut [u8]) -> Result<Option<Record>, RecordError> {
    match buf.get(0..4) {
        Some(b"FILE") => {}
        Some([0, 0, 0, 0]) => return Ok(None),
        _ => return Err(RecordError::BadMagic),
    }
    // Free records are not parsed further, so damage in them does not
    // count as an error.
    if u16_at(buf, 22).unwrap_or(0) & FLAG_IN_USE == 0 {
        return Ok(None);
    }
    apply_fixups(buf)?;
    let header = header(buf)?;
    let mut record = Record {
        base: (header.base != 0).then_some(header.base),
        is_dir: header.flags & FLAG_DIRECTORY != 0,
        ..Record::default()
    };
    let mut name_reparse_tag = None;
    for attribute in attributes(buf)? {
        match attribute.kind {
            ATTR_STANDARD_INFORMATION if !attribute.non_resident() => {
                record.attributes = u32_at(attribute.value()?, 32);
            }
            ATTR_FILE_NAME if !attribute.non_resident() => {
                let value = attribute.value()?;
                let bad = RecordError::OutOfBounds("file name");
                let len = *value.get(64).ok_or(bad.clone())? as usize;
                let namespace = *value.get(65).ok_or(bad.clone())?;
                let raw = value.get(66..66 + 2 * len).ok_or(bad.clone())?;
                // The name's own copy of the file attributes; for reparse
                // points the reparse tag follows them.
                let flags = u32_at(value, 56).ok_or(bad.clone())?;
                if flags & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    name_reparse_tag = u32_at(value, 60);
                }
                if namespace == NAMESPACE_DOS {
                    continue;
                }
                record.names.push(Name {
                    parent: u64_at(value, 0).ok_or(bad)? & RECORD_MASK,
                    name: utf16_units(raw),
                });
            }
            ATTR_DATA => {
                // Only the first piece of a stream split over several
                // records carries its sizes.
                if attribute.non_resident() && attribute.lowest_vcn() != 0 {
                    continue;
                }
                let name = attribute.name()?;
                if name.is_empty() {
                    record.data = Some(attribute.stream()?);
                } else if String::from_utf16_lossy(&name) == WOF_STREAM {
                    record.wof = Some(attribute.stream()?);
                }
            }
            ATTR_REPARSE_POINT if !attribute.non_resident() => {
                record.reparse_tag = u32_at(attribute.value()?, 0);
            }
            _ => {}
        }
    }
    if record.reparse_tag.is_none() {
        record.reparse_tag = name_reparse_tag;
    }
    Ok(Some(record))
}

/// One contiguous piece of a non-resident stream.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Extent {
    /// First cluster on the volume; `None` for a sparse (unallocated) run.
    pub(crate) lcn: Option<u64>,
    pub(crate) clusters: u64,
}

/// Decodes a run list: a sequence of (length, offset) pairs, each
/// introduced by a byte whose low nibble is the size of the length and
/// whose high nibble is the size of the offset, relative to the previous
/// run's start. A zero byte ends the list; an offset of size zero marks a
/// sparse run.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn decode_runs(runs: &[u8]) -> Result<Vec<Extent>, RecordError> {
    let bad = RecordError::OutOfBounds("run list");
    let mut extents = Vec::new();
    let mut at = 0;
    let mut lcn: i64 = 0;
    loop {
        let head = *runs.get(at).ok_or(bad.clone())?;
        if head == 0 {
            break;
        }
        let len_size = (head & 0x0F) as usize;
        let off_size = (head >> 4) as usize;
        if len_size == 0 || len_size > 8 || off_size > 8 {
            return Err(bad);
        }
        let len_bytes = runs.get(at + 1..at + 1 + len_size).ok_or(bad.clone())?;
        let off_bytes = runs
            .get(at + 1 + len_size..at + 1 + len_size + off_size)
            .ok_or(bad.clone())?;
        let mut clusters = 0u64;
        for (i, b) in len_bytes.iter().enumerate() {
            clusters |= u64::from(*b) << (8 * i);
        }
        let extent_lcn = if off_size == 0 {
            None
        } else {
            let mut offset = 0i64;
            for (i, b) in off_bytes.iter().enumerate() {
                offset |= i64::from(*b) << (8 * i);
            }
            // Sign-extend.
            let shift = 64 - 8 * off_size as u32;
            offset = (offset << shift) >> shift;
            lcn = lcn.checked_add(offset).ok_or(bad.clone())?;
            if lcn < 0 {
                return Err(bad);
            }
            Some(lcn as u64)
        };
        extents.push(Extent {
            lcn: extent_lcn,
            clusters,
        });
        at += 1 + len_size + off_size;
    }
    Ok(extents)
}

/// Where the master file table itself lies: the run list and length of the
/// unnamed data stream of record 0 (`$MFT`), whose fixups have been
/// applied. Fails if the run list continues in another record (a heavily
/// fragmented MFT), which is not supported.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn mft_extents(buf: &mut [u8]) -> Result<(Vec<Extent>, u64), RecordError> {
    if buf.get(0..4) != Some(b"FILE") {
        return Err(RecordError::BadMagic);
    }
    apply_fixups(buf)?;
    for attribute in attributes(buf)? {
        if attribute.kind != ATTR_DATA || !attribute.non_resident() || attribute.lowest_vcn() != 0 {
            continue;
        }
        if !attribute.name()?.is_empty() {
            continue;
        }
        let highest_vcn =
            u64_at(attribute.bytes, 24).ok_or(RecordError::OutOfBounds("attribute"))?;
        let size = u64_at(attribute.bytes, 48).ok_or(RecordError::OutOfBounds("attribute"))?;
        let extents = decode_runs(attribute.runs()?)?;
        let clusters: u64 = extents.iter().map(|e| e.clusters).sum();
        if clusters != highest_vcn + 1 {
            return Err(RecordError::OutOfBounds(
                "$MFT run list (continues elsewhere)",
            ));
        }
        return Ok((extents, size));
    }
    Err(RecordError::OutOfBounds("$MFT data"))
}

#[cfg(test)]
pub(crate) mod testing {
    //! Builds file records byte by byte, as NTFS writes them.

    use super::*;

    pub(crate) const RECORD_SIZE: usize = 1024;
    const USA_OFFSET: usize = 48;
    const ATTRS_OFFSET: usize = 56;

    fn utf16(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect()
    }

    fn pad8(mut v: Vec<u8>) -> Vec<u8> {
        while v.len() % 8 != 0 {
            v.push(0);
        }
        v
    }

    pub(crate) fn resident(kind: u32, name: &str, value: &[u8]) -> Vec<u8> {
        let name = utf16(name);
        let name_offset = 24;
        let value_offset = (name_offset + name.len()).div_ceil(8) * 8;
        let mut a = vec![0u8; value_offset];
        a[0..4].copy_from_slice(&kind.to_le_bytes());
        a[9] = (name.len() / 2) as u8;
        a[10..12].copy_from_slice(&(name_offset as u16).to_le_bytes());
        a[16..20].copy_from_slice(&(value.len() as u32).to_le_bytes());
        a[20..22].copy_from_slice(&(value_offset as u16).to_le_bytes());
        a[name_offset..name_offset + name.len()].copy_from_slice(&name);
        a.extend_from_slice(value);
        let mut a = pad8(a);
        let len = a.len() as u32;
        a[4..8].copy_from_slice(&len.to_le_bytes());
        a
    }

    /// A non-resident attribute. `stored` adds the compressed-size field
    /// and sets the sparse flag.
    pub(crate) fn non_resident(
        kind: u32,
        name: &str,
        lowest_vcn: u64,
        highest_vcn: u64,
        size: u64,
        stored: Option<u64>,
        runs: &[u8],
    ) -> Vec<u8> {
        let name = utf16(name);
        let header = if stored.is_some() { 72 } else { 64 };
        let name_offset = header;
        let runs_offset = (name_offset + name.len()).div_ceil(8) * 8;
        let mut a = vec![0u8; runs_offset];
        a[0..4].copy_from_slice(&kind.to_le_bytes());
        a[8] = 1;
        a[9] = (name.len() / 2) as u8;
        a[10..12].copy_from_slice(&(name_offset as u16).to_le_bytes());
        if stored.is_some() {
            a[12..14].copy_from_slice(&0x8000u16.to_le_bytes());
        }
        a[16..24].copy_from_slice(&lowest_vcn.to_le_bytes());
        a[24..32].copy_from_slice(&highest_vcn.to_le_bytes());
        a[32..34].copy_from_slice(&(runs_offset as u16).to_le_bytes());
        a[40..48].copy_from_slice(&size.div_ceil(4096).saturating_mul(4096).to_le_bytes());
        a[48..56].copy_from_slice(&size.to_le_bytes());
        a[56..64].copy_from_slice(&size.to_le_bytes());
        if let Some(stored) = stored {
            a[64..72].copy_from_slice(&stored.to_le_bytes());
        }
        a[name_offset..name_offset + name.len()].copy_from_slice(&name);
        a.extend_from_slice(runs);
        a.push(0);
        let mut a = pad8(a);
        let len = a.len() as u32;
        a[4..8].copy_from_slice(&len.to_le_bytes());
        a
    }

    pub(crate) fn standard_information(attributes: u32) -> Vec<u8> {
        let mut v = vec![0u8; 72];
        v[32..36].copy_from_slice(&attributes.to_le_bytes());
        resident(ATTR_STANDARD_INFORMATION, "", &v)
    }

    pub(crate) fn file_name(parent: u64, name: &str, namespace: u8) -> Vec<u8> {
        file_name_with(parent, name, namespace, 0, 0)
    }

    pub(crate) fn file_name_with(
        parent: u64,
        name: &str,
        namespace: u8,
        flags: u32,
        reparse: u32,
    ) -> Vec<u8> {
        let encoded = utf16(name);
        let mut v = vec![0u8; 66];
        // Sequence number 1 in the high bits, as on disk.
        v[0..8].copy_from_slice(&(parent | (1 << 48)).to_le_bytes());
        v[56..60].copy_from_slice(&flags.to_le_bytes());
        v[60..64].copy_from_slice(&reparse.to_le_bytes());
        v[64] = (encoded.len() / 2) as u8;
        v[65] = namespace;
        v.extend_from_slice(&encoded);
        resident(ATTR_FILE_NAME, "", &v)
    }

    pub(crate) fn resident_data(name: &str, len: usize) -> Vec<u8> {
        resident(ATTR_DATA, name, &vec![b'x'; len])
    }

    pub(crate) fn reparse_point(tag: u32) -> Vec<u8> {
        let mut v = vec![0u8; 8];
        v[0..4].copy_from_slice(&tag.to_le_bytes());
        resident(ATTR_REPARSE_POINT, "", &v)
    }

    /// A complete record with fixups applied the way they are on disk.
    pub(crate) fn record(dir: bool, base: u64, attributes: &[Vec<u8>]) -> Vec<u8> {
        let mut buf = vec![0u8; RECORD_SIZE];
        buf[0..4].copy_from_slice(b"FILE");
        let count = RECORD_SIZE / SEQUENCE_STRIDE + 1;
        buf[4..6].copy_from_slice(&(USA_OFFSET as u16).to_le_bytes());
        buf[6..8].copy_from_slice(&(count as u16).to_le_bytes());
        buf[20..22].copy_from_slice(&(ATTRS_OFFSET as u16).to_le_bytes());
        let flags = FLAG_IN_USE | if dir { FLAG_DIRECTORY } else { 0 };
        buf[22..24].copy_from_slice(&flags.to_le_bytes());
        buf[32..40].copy_from_slice(&base.to_le_bytes());
        let mut at = ATTRS_OFFSET;
        for a in attributes {
            buf[at..at + a.len()].copy_from_slice(a);
            at += a.len();
        }
        buf[at..at + 4].copy_from_slice(&ATTR_END.to_le_bytes());
        at += 8;
        buf[24..28].copy_from_slice(&(at as u32).to_le_bytes());
        buf[28..32].copy_from_slice(&(RECORD_SIZE as u32).to_le_bytes());
        // Update sequence number 0x0102; move each block's last two bytes
        // into the array.
        let usn = [0x02, 0x01];
        buf[USA_OFFSET..USA_OFFSET + 2].copy_from_slice(&usn);
        for i in 1..count {
            let end = i * SEQUENCE_STRIDE - 2;
            let entry = USA_OFFSET + 2 * i;
            buf[entry] = buf[end];
            buf[entry + 1] = buf[end + 1];
            buf[end..end + 2].copy_from_slice(&usn);
        }
        buf
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    fn name(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn parses_a_file_with_two_links_and_a_short_name() {
        let mut buf = record(
            false,
            0,
            &[
                standard_information(0x20),
                file_name(40, "Long file name.txt", 1),
                file_name(40, "LONGFI~1.TXT", NAMESPACE_DOS),
                file_name(41, "other link.txt", 3),
                resident_data("", 300),
            ],
        );
        let record = parse(&mut buf).unwrap().unwrap();
        assert!(!record.is_dir);
        assert_eq!(record.base, None);
        assert_eq!(record.attributes, Some(0x20));
        assert_eq!(
            record.names,
            vec![
                Name {
                    parent: 40,
                    name: name("Long file name.txt")
                },
                Name {
                    parent: 41,
                    name: name("other link.txt")
                },
            ]
        );
        assert_eq!(
            record.data,
            Some(Stream {
                size: 300,
                stored: 300
            })
        );
    }

    #[test]
    fn data_that_crosses_a_sector_boundary_survives_the_fixups() {
        // 600 bytes of resident data cover the end of the first sector,
        // whose last two bytes live in the update sequence array on disk.
        let mut buf = record(false, 0, &[file_name(5, "a", 1), resident_data("", 600)]);
        let record = parse(&mut buf).unwrap().unwrap();
        assert_eq!(record.data.unwrap().size, 600);
        assert_eq!(&buf[510..512], b"xx");
    }

    #[test]
    fn reads_non_resident_sizes() {
        let mut buf = record(
            false,
            0,
            &[
                standard_information(0x200),
                file_name(5, "sparse.bin", 1),
                non_resident(ATTR_DATA, "", 0, 99, 1 << 30, Some(8192), &[0x11, 100, 10]),
                non_resident(ATTR_DATA, WOF_STREAM, 0, 0, 1234, None, &[0x11, 1, 20]),
                non_resident(
                    ATTR_DATA,
                    "Zone.Identifier",
                    0,
                    0,
                    999,
                    None,
                    &[0x11, 1, 30],
                ),
            ],
        );
        let record = parse(&mut buf).unwrap().unwrap();
        assert_eq!(
            record.data,
            Some(Stream {
                size: 1 << 30,
                stored: 8192
            })
        );
        assert_eq!(
            record.wof,
            Some(Stream {
                size: 1234,
                stored: 1234
            })
        );
    }

    #[test]
    fn later_pieces_of_a_stream_do_not_override_its_sizes() {
        let mut buf = record(
            false,
            77,
            &[non_resident(
                ATTR_DATA,
                "",
                100,
                199,
                0,
                None,
                &[0x11, 100, 50],
            )],
        );
        let record = parse(&mut buf).unwrap().unwrap();
        assert_eq!(record.base, Some(77));
        assert_eq!(record.data, None);
    }

    #[test]
    fn reads_reparse_tags_from_the_attribute_or_the_name() {
        let mut junction = record(
            true,
            0,
            &[file_name(5, "link", 1), reparse_point(0xA000_0003)],
        );
        assert_eq!(
            parse(&mut junction).unwrap().unwrap().reparse_tag,
            Some(0xA000_0003)
        );
        let mut symlink = record(false, 0, &[file_name_with(5, "s", 1, 0x400, 0xA000_000C)]);
        assert_eq!(
            parse(&mut symlink).unwrap().unwrap().reparse_tag,
            Some(0xA000_000C)
        );
    }

    #[test]
    fn free_and_damaged_records() {
        let mut zeros = vec![0u8; RECORD_SIZE];
        assert_eq!(parse(&mut zeros), Ok(None));

        let mut free = record(false, 0, &[file_name(5, "gone", 1)]);
        free[22] = 0;
        assert_eq!(parse(&mut free), Ok(None));

        let mut baad = record(false, 0, &[]);
        baad[0..4].copy_from_slice(b"BAAD");
        assert_eq!(parse(&mut baad), Err(RecordError::BadMagic));

        let mut torn = record(false, 0, &[file_name(5, "a", 1)]);
        torn[1022] ^= 0xFF;
        assert_eq!(parse(&mut torn), Err(RecordError::TornWrite));

        let mut overlong = record(false, 0, &[file_name(5, "a", 1)]);
        // First attribute claims to run past the end of the record.
        overlong[60..64].copy_from_slice(&5000u32.to_le_bytes());
        assert!(matches!(
            parse(&mut overlong),
            Err(RecordError::OutOfBounds(_))
        ));
    }

    #[test]
    fn decodes_run_lists() {
        // 0x21: 1-byte length, 2-byte offset. Second run goes backwards,
        // third is sparse.
        let runs = [
            0x21, 0x10, 0x00, 0x01, // 16 clusters at 256
            0x21, 0x08, 0xF0, 0xFF, // 8 clusters at 256 - 16 = 240
            0x01, 0x04, // 4 sparse clusters
            0x31, 0x02, 0x00, 0x00, 0x01, // 2 clusters at 240 + 65536
            0x00,
        ];
        assert_eq!(
            decode_runs(&runs).unwrap(),
            vec![
                Extent {
                    lcn: Some(256),
                    clusters: 16
                },
                Extent {
                    lcn: Some(240),
                    clusters: 8
                },
                Extent {
                    lcn: None,
                    clusters: 4
                },
                Extent {
                    lcn: Some(240 + 65536),
                    clusters: 2
                },
            ]
        );
        assert!(decode_runs(&[0x21, 0x10]).is_err(), "truncated");
        assert!(
            decode_runs(&[0x11, 0x01, 0x80, 0x00]).is_err(),
            "negative LCN"
        );
    }

    #[test]
    fn finds_the_extents_of_the_mft() {
        let mut buf = record(
            false,
            0,
            &[
                file_name(5, "$MFT", 3),
                non_resident(
                    ATTR_DATA,
                    "",
                    0,
                    23,
                    24 * 4096,
                    None,
                    &[0x21, 0x10, 0x00, 0x01, 0x21, 0x08, 0x00, 0x02],
                ),
            ],
        );
        let (extents, size) = mft_extents(&mut buf).unwrap();
        assert_eq!(size, 24 * 4096);
        assert_eq!(extents.len(), 2);
        assert_eq!(extents[1].lcn, Some(256 + 512));

        // The run list says 24 clusters but the attribute ends at VCN 99:
        // the rest is described elsewhere.
        let mut fragmented = record(
            false,
            0,
            &[non_resident(
                ATTR_DATA,
                "",
                0,
                99,
                100 * 4096,
                None,
                &[0x21, 0x18, 0x00, 0x01],
            )],
        );
        assert!(mft_extents(&mut fragmented).is_err());
    }
}
