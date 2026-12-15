//! Read-only reader for UDF disc images (the file system used on Blu-ray and DVD discs).
//!
//! Written from the public ECMA-167 / UDF layout rules. It covers what pressed and
//! image-written discs use: plain (type 1) partitions, sparable partitions read without
//! their sparing table, and the UDF 2.50+ metadata partition. Every length and offset that
//! comes from the image is checked before use, and malformed data gives an `io::Error`.

use crate::vfs::{DirEntry, DiscFs, ReadSeek};
use std::collections::HashMap;
// `Image` reads an image file as it is and a drive opened directly through whole sectors.
use crate::image::Image as File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const SECTOR: usize = 2048;
const SECTOR64: u64 = 2048;
/// Largest directory we are willing to load into memory.
const MAX_DIR_BYTES: u64 = 64 << 20;
/// Most extents one file may have (a 100 GB file in 2048-byte pieces is far below this).
const MAX_EXTENTS: usize = 1 << 22;
/// Most "continued in another block" hops in one file's extent list.
const MAX_AD_CHAIN: usize = 1 << 16;
/// Largest allocation-extent block we read in one go.
const MAX_AD_BLOCK_BYTES: u64 = 1 << 20;
/// Deepest path we resolve (guards against directory loops).
const MAX_DEPTH: usize = 64;
const MAX_VDS_SECTORS: u64 = 512;
const MAX_PARTITION_MAPS: u32 = 64;

const TAG_PRIMARY_VOLUME: u16 = 1;
const TAG_ANCHOR: u16 = 2;
const TAG_VOLUME_POINTER: u16 = 3;
const TAG_PARTITION: u16 = 5;
const TAG_LOGICAL_VOLUME: u16 = 6;
const TAG_TERMINATOR: u16 = 8;
const TAG_FILE_SET: u16 = 256;
const TAG_FILE_IDENTIFIER: u16 = 257;
const TAG_ALLOCATION_EXTENT: u16 = 258;
const TAG_FILE_ENTRY: u16 = 261;
const TAG_EXT_FILE_ENTRY: u16 = 266;

const FILE_TYPE_DIRECTORY: u8 = 4;
const FILE_TYPE_STREAM_DIRECTORY: u8 = 13;
const FILE_TYPE_METADATA: u8 = 250;
const FILE_TYPE_METADATA_MIRROR: u8 = 251;

fn bad(msg: impl AsRef<str>) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("UDF image: {}", msg.as_ref()),
    )
}

// ---- checked little-endian readers -------------------------------------------------------

fn get(b: &[u8], off: usize, len: usize) -> io::Result<&[u8]> {
    off.checked_add(len)
        .and_then(|end| b.get(off..end))
        .ok_or_else(|| bad("a structure is cut short"))
}

fn u8_at(b: &[u8], off: usize) -> io::Result<u8> {
    Ok(get(b, off, 1)?[0])
}

fn u16_at(b: &[u8], off: usize) -> io::Result<u16> {
    let s = get(b, off, 2)?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn u32_at(b: &[u8], off: usize) -> io::Result<u32> {
    let s = get(b, off, 4)?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn u64_at(b: &[u8], off: usize) -> io::Result<u64> {
    let s = get(b, off, 8)?;
    Ok(u64::from_le_bytes([
        s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
    ]))
}

/// Checks the 16-byte descriptor tag (its checksum) and returns the tag identifier.
fn check_tag(b: &[u8]) -> io::Result<u16> {
    let t = get(b, 0, 16)?;
    let mut sum = 0u8;
    for (i, v) in t.iter().enumerate() {
        if i != 4 {
            sum = sum.wrapping_add(*v);
        }
    }
    if sum != t[4] {
        return Err(bad("a descriptor tag fails its checksum"));
    }
    Ok(u16::from_le_bytes([t[0], t[1]]))
}

fn expect_tag(b: &[u8], want: u16, what: &str) -> io::Result<()> {
    let id = check_tag(b)?;
    if id != want {
        return Err(bad(format!("expected {what} (tag {want}), found tag {id}")));
    }
    Ok(())
}

/// Decodes "compressed unicode": the first byte says 8 or 16 bits per character.
fn decode_chars(b: &[u8]) -> Option<String> {
    let (&kind, rest) = b.split_first()?;
    match kind {
        8 => Some(rest.iter().map(|&c| c as char).collect()),
        16 => {
            let units: Vec<u16> = rest
                .as_chunks::<2>()
                .0
                .iter()
                .map(|p| u16::from_be_bytes([p[0], p[1]]))
                .collect();
            Some(
                char::decode_utf16(units)
                    .map(|r| r.unwrap_or('\u{FFFD}'))
                    .collect(),
            )
        }
        _ => None,
    }
}

/// Decodes a fixed-size "dstring" field, whose last byte holds the used length.
fn decode_dstring(field: &[u8]) -> String {
    let Some((&used, body)) = field.split_last() else {
        return String::new();
    };
    let used = (used as usize).min(body.len());
    if used == 0 {
        return String::new();
    }
    decode_chars(&body[..used])
        .unwrap_or_default()
        .trim_end_matches(['\0', ' '])
        .to_string()
}

// ---- volume layout -----------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct LongAd {
    len: u32,
    lbn: u32,
    part: u16,
}

fn long_ad_at(b: &[u8], off: usize) -> io::Result<LongAd> {
    Ok(LongAd {
        len: u32_at(b, off)?,
        lbn: u32_at(b, off + 4)?,
        part: u16_at(b, off + 8)?,
    })
}

/// Where a logical block number is counted from.
#[derive(Clone, Copy)]
enum Space {
    /// A partition reference number: an index into the logical volume's partition maps.
    Map(u16),
    /// A physical partition, by index into `parts`.
    Phys(usize),
}

#[derive(Clone, Copy)]
struct Partition {
    number: u16,
    start: u32,
    blocks: u32,
}

enum PartMap {
    Physical(usize),
    Metadata { phys: usize, extents: Vec<Extent> },
    Unsupported(String),
}

/// A run of file bytes: `len` bytes at file offset `off`, stored at image byte `phys`
/// (or all zeros when `phys` is `None`).
#[derive(Clone, Copy, Debug)]
struct Extent {
    off: u64,
    len: u64,
    phys: Option<u64>,
}

enum FileData {
    Inline(Vec<u8>),
    Extents(Vec<Extent>),
}

struct Node {
    file_type: u8,
    size: u64,
    data: FileData,
}

impl Node {
    fn is_dir(&self) -> bool {
        self.file_type == FILE_TYPE_DIRECTORY
    }
}

struct RawEntry {
    name: String,
    is_dir: bool,
    icb: LongAd,
}

fn read_at(file: &mut File, off: u64, buf: &mut [u8]) -> io::Result<()> {
    file.seek(SeekFrom::Start(off))?;
    file.read_exact(buf).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            bad("the image file ends before the data it describes (truncated image?)")
        } else {
            e
        }
    })
}

fn read_sector(file: &mut File, sector: u64) -> io::Result<Vec<u8>> {
    let off = sector
        .checked_mul(SECTOR64)
        .ok_or_else(|| bad("sector number out of range"))?;
    let mut buf = vec![0u8; SECTOR];
    read_at(file, off, &mut buf)?;
    Ok(buf)
}

/// Turns `len` bytes starting at logical block `lbn` of `space` into image byte runs,
/// appending them to `out` and advancing the running file offset `off`.
fn map_range(
    parts: &[Partition],
    maps: &[PartMap],
    space: Space,
    lbn: u32,
    len: u64,
    out: &mut Vec<Extent>,
    off: &mut u64,
) -> io::Result<()> {
    if len == 0 {
        return Ok(());
    }
    let blocks = len.div_ceil(SECTOR64);
    match space {
        Space::Phys(i) => {
            let p = parts
                .get(i)
                .ok_or_else(|| bad("a partition reference points nowhere"))?;
            if lbn as u64 + blocks > p.blocks as u64 {
                return Err(bad("an extent lies outside its partition"));
            }
            let phys = (p.start as u64 + lbn as u64)
                .checked_mul(SECTOR64)
                .ok_or_else(|| bad("an extent address is out of range"))?;
            out.push(Extent {
                off: *off,
                len,
                phys: Some(phys),
            });
            *off += len;
            Ok(())
        }
        Space::Map(r) => match maps.get(r as usize) {
            None => Err(bad(format!("partition reference {r} does not exist"))),
            Some(PartMap::Unsupported(why)) => Err(bad(format!(
                "partition reference {r} cannot be read: {why}"
            ))),
            Some(PartMap::Physical(i)) => {
                map_range(parts, maps, Space::Phys(*i), lbn, len, out, off)
            }
            Some(PartMap::Metadata { extents, .. }) => {
                let mut cur = lbn as u64 * SECTOR64;
                let mut left = len;
                while left > 0 {
                    let idx = extents.partition_point(|e| e.off + e.len <= cur);
                    let e = extents
                        .get(idx)
                        .filter(|e| e.off <= cur)
                        .ok_or_else(|| bad("a block lies outside the metadata partition"))?;
                    let within = cur - e.off;
                    let piece = left.min(e.len - within);
                    out.push(Extent {
                        off: *off,
                        len: piece,
                        phys: e.phys.map(|p| p + within),
                    });
                    *off += piece;
                    cur += piece;
                    left -= piece;
                }
                Ok(())
            }
        },
    }
}

/// Reads `len` bytes that start at logical block `lbn` of `space`.
fn read_blocks(
    file: &mut File,
    parts: &[Partition],
    maps: &[PartMap],
    space: Space,
    lbn: u32,
    len: usize,
) -> io::Result<Vec<u8>> {
    let mut pieces = Vec::new();
    let mut off = 0u64;
    map_range(parts, maps, space, lbn, len as u64, &mut pieces, &mut off)?;
    let mut buf = vec![0u8; len];
    for e in &pieces {
        let phys = e
            .phys
            .ok_or_else(|| bad("a structure sits in an unrecorded block"))?;
        let dst = get_mut(&mut buf, e.off as usize, e.len as usize)?;
        read_at(file, phys, dst)?;
    }
    Ok(buf)
}

fn get_mut(b: &mut [u8], off: usize, len: usize) -> io::Result<&mut [u8]> {
    off.checked_add(len)
        .and_then(|end| b.get_mut(off..end))
        .ok_or_else(|| bad("a structure is cut short"))
}

/// Parses a (extended) file entry block. `icb_space` is where the block itself lives.
fn parse_file_entry(
    file: &mut File,
    parts: &[Partition],
    maps: &[PartMap],
    block: &[u8],
    icb_space: Space,
) -> io::Result<Node> {
    let tag = check_tag(block)?;
    let (len_off, base) = match tag {
        TAG_FILE_ENTRY => (168usize, 176usize),
        TAG_EXT_FILE_ENTRY => (208, 216),
        other => return Err(bad(format!("expected a file entry, found tag {other}"))),
    };
    let strategy = u16_at(block, 20)?;
    if strategy != 4 {
        return Err(bad(format!("unsupported file entry strategy {strategy}")));
    }
    let file_type = u8_at(block, 27)?;
    let ad_kind = u16_at(block, 34)? & 7;
    let size = u64_at(block, 56)?;
    let l_ea = u32_at(block, len_off)? as usize;
    let l_ad = u32_at(block, len_off + 4)? as usize;
    let ad_start = base
        .checked_add(l_ea)
        .ok_or_else(|| bad("a file entry is malformed"))?;
    let ads = get(block, ad_start, l_ad)
        .map_err(|_| bad("a file entry's extent list runs past its block"))?;

    if ad_kind == 3 {
        // The file's bytes sit right inside the file entry.
        if size > l_ad as u64 {
            return Err(bad("an embedded file is larger than its file entry"));
        }
        return Ok(Node {
            file_type,
            size,
            data: FileData::Inline(ads[..size as usize].to_vec()),
        });
    }
    let step = match ad_kind {
        0 => 8usize,
        1 => 16,
        other => {
            return Err(bad(format!(
                "unsupported allocation descriptor kind {other}"
            )))
        }
    };

    // Short descriptors count blocks from the partition of the file entry. Ordinary file data
    // never lives in the metadata partition, so for files found there the underlying physical
    // partition is meant (seen on real discs, and what other readers accept).
    let metadata_resident = matches!(file_type, FILE_TYPE_DIRECTORY | FILE_TYPE_STREAM_DIRECTORY);
    let data_space = match icb_space {
        Space::Map(r) if !metadata_resident => match maps.get(r as usize) {
            Some(PartMap::Metadata { phys, .. }) => Space::Phys(*phys),
            _ => icb_space,
        },
        other => other,
    };

    let mut extents: Vec<Extent> = Vec::new();
    let mut off = 0u64;
    let mut cur: Vec<u8> = ads.to_vec();
    let mut pos = 0usize;
    let mut hops = 0usize;
    while pos + step <= cur.len() {
        let raw = u32_at(&cur, pos)?;
        let kind = raw >> 30;
        let len = (raw & 0x3FFF_FFFF) as u64;
        let lbn = u32_at(&cur, pos + 4)?;
        let explicit = if step == 16 {
            Some(Space::Map(u16_at(&cur, pos + 8)?))
        } else {
            None
        };
        pos += step;
        if len == 0 {
            break;
        }
        match kind {
            0 => map_range(
                parts,
                maps,
                explicit.unwrap_or(data_space),
                lbn,
                len,
                &mut extents,
                &mut off,
            )?,
            1 | 2 => {
                extents.push(Extent {
                    off,
                    len,
                    phys: None,
                });
                off += len;
            }
            _ => {
                // The list continues in an allocation extent descriptor.
                hops += 1;
                if hops > MAX_AD_CHAIN {
                    return Err(bad("a file's extent list never ends"));
                }
                let want = len.clamp(SECTOR64, MAX_AD_BLOCK_BYTES) as usize;
                let buf = read_blocks(file, parts, maps, explicit.unwrap_or(icb_space), lbn, want)?;
                expect_tag(&buf, TAG_ALLOCATION_EXTENT, "an allocation extent")?;
                let l = u32_at(&buf, 20)? as usize;
                cur = get(&buf, 24, l)
                    .map_err(|_| bad("an allocation extent runs past its block"))?
                    .to_vec();
                pos = 0;
            }
        }
        if extents.len() > MAX_EXTENTS {
            return Err(bad("a file has too many extents"));
        }
    }
    if off < size {
        return Err(bad("a file's extents cover less than its size"));
    }
    Ok(Node {
        file_type,
        size,
        data: FileData::Extents(extents),
    })
}

struct LogicalVolume {
    label: String,
    file_set: LongAd,
    map_table: Vec<u8>,
    map_count: u32,
}

struct VolumeSequence {
    recorded: Option<String>,
    primary_label: Option<String>,
    parts: Vec<(u32, Partition)>,
    logical: Option<(u32, LogicalVolume)>,
}

fn parse_volume_sequence(
    file: &mut File,
    mut loc: u32,
    mut len: u32,
) -> io::Result<VolumeSequence> {
    let mut seq = VolumeSequence {
        recorded: None,
        primary_label: None,
        parts: Vec::new(),
        logical: None,
    };
    let mut primary_seq = 0u32;
    let mut read_total = 0u64;
    let mut i = 0u64;
    loop {
        if i >= (len as u64 / SECTOR64) || read_total >= MAX_VDS_SECTORS {
            break;
        }
        let sector = loc as u64 + i;
        let b = read_sector(file, sector)?;
        read_total += 1;
        i += 1;
        if b.iter().all(|&v| v == 0) {
            break;
        }
        let id = check_tag(&b)?;
        let vdsn = u32_at(&b, 16)?;
        match id {
            TAG_PRIMARY_VOLUME => {
                if seq.primary_label.is_none() || vdsn >= primary_seq {
                    primary_seq = vdsn;
                    let year = u16_at(&b, 378)?;
                    let [month, day, hour, min, sec] = [b[380], b[381], b[382], b[383], b[384]];
                    seq.recorded = (year > 0
                        && (1..=12).contains(&month)
                        && (1..=31).contains(&day)
                        && hour < 24
                        && min < 60
                        && sec < 60)
                        .then(|| {
                            format!("{year:04}-{month:02}-{day:02} {hour:02}:{min:02}:{sec:02}")
                        });
                    seq.primary_label = Some(decode_dstring(get(&b, 24, 32)?));
                }
            }
            TAG_PARTITION => {
                let p = Partition {
                    number: u16_at(&b, 22)?,
                    start: u32_at(&b, 188)?,
                    blocks: u32_at(&b, 192)?,
                };
                match seq.parts.iter_mut().find(|(_, q)| q.number == p.number) {
                    Some(slot) => {
                        if vdsn >= slot.0 {
                            *slot = (vdsn, p);
                        }
                    }
                    None => seq.parts.push((vdsn, p)),
                }
            }
            TAG_LOGICAL_VOLUME => {
                let block_size = u32_at(&b, 212)?;
                if block_size as usize != SECTOR {
                    return Err(bad(format!("unsupported block size {block_size}")));
                }
                let table_len = u32_at(&b, 264)? as usize;
                let map_count = u32_at(&b, 268)?;
                let total = 440usize
                    .checked_add(table_len)
                    .ok_or_else(|| bad("partition map table is malformed"))?;
                if total > 16 * SECTOR {
                    return Err(bad("partition map table is too large"));
                }
                let mut full = b.clone();
                let mut next = sector + 1;
                while full.len() < total {
                    full.extend_from_slice(&read_sector(file, next)?);
                    next += 1;
                }
                let lv = LogicalVolume {
                    label: decode_dstring(get(&full, 84, 128)?),
                    file_set: long_ad_at(&full, 248)?,
                    map_table: get(&full, 440, table_len)?.to_vec(),
                    map_count,
                };
                if seq.logical.as_ref().is_none_or(|(n, _)| vdsn >= *n) {
                    seq.logical = Some((vdsn, lv));
                }
            }
            TAG_VOLUME_POINTER => {
                // The sequence continues in another extent.
                let next_len = u32_at(&b, 20)?;
                let next_loc = u32_at(&b, 24)?;
                if next_len == 0 {
                    break;
                }
                len = next_len;
                loc = next_loc;
                i = 0;
            }
            TAG_TERMINATOR => break,
            _ => {}
        }
    }
    if seq.logical.is_none() {
        return Err(bad("no logical volume descriptor"));
    }
    if seq.parts.is_empty() {
        return Err(bad("no partition descriptor"));
    }
    Ok(seq)
}

/// The sectors where an anchor may sit: 256, the last one, and 256 before the last.
fn anchor_candidates(image_len: u64) -> Vec<u64> {
    let mut v = vec![256u64];
    let sectors = image_len / SECTOR64;
    if sectors > 0 {
        v.push(sectors - 1);
        if sectors > 257 {
            v.push(sectors - 257);
        }
    }
    v
}

/// Returns the (location, length) of the main and the reserve volume descriptor sequence.
fn find_anchor(file: &mut File, image_len: u64) -> io::Result<[(u32, u32); 2]> {
    let mut read_err: Option<io::Error> = None;
    let mut any_read_ok = false;
    for sector in anchor_candidates(image_len) {
        match read_sector(file, sector) {
            Ok(b) => {
                any_read_ok = true;
                if check_tag(&b).ok() == Some(TAG_ANCHOR) {
                    return Ok([
                        (u32_at(&b, 20)?, u32_at(&b, 16)?),
                        (u32_at(&b, 28)?, u32_at(&b, 24)?),
                    ]);
                }
            }
            Err(e) => read_err = Some(e),
        }
    }
    // If not one sector could be read, surface the real read error (for example the drive is
    // not ready because it is still spinning the disc up) so the caller can wait and retry,
    // rather than the misleading "not a UDF disc".
    if !any_read_ok {
        if let Some(e) = read_err {
            return Err(e);
        }
    }
    Err(bad("no UDF anchor found (not a UDF disc image?)"))
}

/// A cheap check: does the file carry a UDF anchor where one is expected?
pub fn looks_like_udf(image: &Path) -> bool {
    let Ok(mut file) = File::open(image) else {
        return false;
    };
    let len = file.len();
    find_anchor(&mut file, len).is_ok()
}

fn ident_is(table: &[u8], pos: usize, name: &[u8]) -> bool {
    table.get(pos + 5..pos + 5 + name.len()) == Some(name)
}

/// Loads the metadata file whose entry sits at block `lbn` of physical partition `phys`.
fn load_metadata_file(
    file: &mut File,
    parts: &[Partition],
    maps: &[PartMap],
    phys: usize,
    lbn: u32,
    want_type: u8,
) -> io::Result<Vec<Extent>> {
    let block = read_blocks(file, parts, maps, Space::Phys(phys), lbn, SECTOR)?;
    let node = parse_file_entry(file, parts, maps, &block, Space::Phys(phys))?;
    if node.file_type != want_type {
        return Err(bad(format!(
            "metadata file has type {} instead of {want_type}",
            node.file_type
        )));
    }
    match node.data {
        FileData::Extents(mut v) => {
            // Keep only what the file's size covers.
            v.retain(|e| e.off < node.size);
            if let Some(last) = v.last_mut() {
                last.len = last.len.min(node.size - last.off);
            }
            if v.is_empty() {
                return Err(bad("metadata file is empty"));
            }
            Ok(v)
        }
        FileData::Inline(_) => Err(bad("metadata file has no extents")),
    }
}

fn build_partition_maps(
    file: &mut File,
    parts: &[Partition],
    lv: &LogicalVolume,
) -> io::Result<Vec<PartMap>> {
    let table = &lv.map_table;
    if lv.map_count > MAX_PARTITION_MAPS {
        return Err(bad("too many partition maps"));
    }
    let find = |number: u16| parts.iter().position(|p| p.number == number);
    let mut maps: Vec<PartMap> = Vec::new();
    // (map index, physical partition, main entry block, mirror entry block)
    let mut pending: Vec<(usize, usize, u32, u32)> = Vec::new();
    let mut pos = 0usize;
    for _ in 0..lv.map_count {
        let kind = u8_at(table, pos)?;
        let len = u8_at(table, pos + 1)? as usize;
        if len < 2 {
            return Err(bad("a partition map has no length"));
        }
        let entry = get(table, pos, len)?;
        let map = if kind == 1 && len >= 6 {
            let number = u16_at(entry, 4)?;
            match find(number) {
                Some(i) => PartMap::Physical(i),
                None => PartMap::Unsupported(format!("partition {number} is not described")),
            }
        } else if kind == 2 && len >= 64 {
            let number = u16_at(entry, 38)?;
            let phys = find(number);
            if ident_is(entry, 0, b"*UDF Metadata Partition") {
                match phys {
                    Some(i) => {
                        pending.push((maps.len(), i, u32_at(entry, 40)?, u32_at(entry, 44)?));
                        PartMap::Unsupported("metadata partition not loaded".into())
                    }
                    None => PartMap::Unsupported(format!("partition {number} is not described")),
                }
            } else if ident_is(entry, 0, b"*UDF Sparable Partition") {
                match phys {
                    Some(i) => PartMap::Physical(i),
                    None => PartMap::Unsupported(format!("partition {number} is not described")),
                }
            } else if ident_is(entry, 0, b"*UDF Virtual Partition") {
                PartMap::Unsupported(
                    "virtual (incrementally written) partitions are not supported".into(),
                )
            } else {
                PartMap::Unsupported("unknown partition type".into())
            }
        } else {
            PartMap::Unsupported(format!("unknown partition map type {kind}"))
        };
        maps.push(map);
        pos += len;
    }
    for (index, phys, main, mirror) in pending {
        let loaded = load_metadata_file(file, parts, &maps, phys, main, FILE_TYPE_METADATA)
            .or_else(|first| {
                load_metadata_file(file, parts, &maps, phys, mirror, FILE_TYPE_METADATA_MIRROR)
                    .map_err(|second| (first, second))
            });
        maps[index] = match loaded {
            Ok(extents) => PartMap::Metadata { phys, extents },
            Err((first, second)) => PartMap::Unsupported(format!(
                "metadata file unreadable ({first}; mirror: {second})"
            )),
        };
    }
    Ok(maps)
}

// ---- the file system ---------------------------------------------------------------------

struct Inner {
    file: File,
    nodes: HashMap<(u16, u32), Arc<Node>>,
    dirs: HashMap<(u16, u32), Arc<Vec<RawEntry>>>,
}

/// A UDF disc image opened for reading.
pub struct UdfFs {
    pub recorded: Option<String>,
    pub volume_bytes: Option<u64>,
    path: PathBuf,
    image_len: u64,
    label: String,
    parts: Vec<Partition>,
    maps: Vec<PartMap>,
    root: LongAd,
    inner: Mutex<Inner>,
}

impl UdfFs {
    pub fn open(image: &Path) -> io::Result<UdfFs> {
        let mut file = File::open(image)?;
        let image_len = file.len();
        let anchors = find_anchor(&mut file, image_len)?;
        let seq = match parse_volume_sequence(&mut file, anchors[0].0, anchors[0].1) {
            Ok(s) => s,
            Err(main_err) => parse_volume_sequence(&mut file, anchors[1].0, anchors[1].1)
                .map_err(|_| main_err)?,
        };
        let parts: Vec<Partition> = seq.parts.iter().map(|(_, p)| *p).collect();
        let (_, lv) = seq
            .logical
            .ok_or_else(|| bad("no logical volume descriptor"))?;
        let maps = build_partition_maps(&mut file, &parts, &lv)?;

        let fsd = read_blocks(
            &mut file,
            &parts,
            &maps,
            Space::Map(lv.file_set.part),
            lv.file_set.lbn,
            SECTOR,
        )?;
        expect_tag(&fsd, TAG_FILE_SET, "the file set descriptor")?;
        let root = long_ad_at(&fsd, 400)?;

        let label = if lv.label.is_empty() {
            seq.primary_label.unwrap_or_default()
        } else {
            lv.label.clone()
        };
        let fs = UdfFs {
            recorded: seq.recorded,
            volume_bytes: parts
                .iter()
                .filter(|p| p.blocks > 0)
                .map(|p| (u64::from(p.start) + u64::from(p.blocks)) * SECTOR64)
                .max()
                .filter(|&n| image_len == 0 || n <= image_len),
            path: image.to_path_buf(),
            image_len,
            label,
            parts,
            maps,
            root,
            inner: Mutex::new(Inner {
                file,
                nodes: HashMap::new(),
                dirs: HashMap::new(),
            }),
        };
        {
            let mut inner = fs.lock();
            let node = fs.node(&mut inner, root)?;
            if !node.is_dir() {
                return Err(bad("the root is not a directory"));
            }
        }
        Ok(fs)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn node(&self, inner: &mut Inner, icb: LongAd) -> io::Result<Arc<Node>> {
        let key = (icb.part, icb.lbn);
        if let Some(n) = inner.nodes.get(&key) {
            return Ok(n.clone());
        }
        let space = Space::Map(icb.part);
        let block = read_blocks(
            &mut inner.file,
            &self.parts,
            &self.maps,
            space,
            icb.lbn,
            SECTOR,
        )?;
        let node = Arc::new(parse_file_entry(
            &mut inner.file,
            &self.parts,
            &self.maps,
            &block,
            space,
        )?);
        inner.nodes.insert(key, node.clone());
        Ok(node)
    }

    /// Loads a whole (small) file into memory; used for directories.
    fn load(&self, inner: &mut Inner, node: &Node) -> io::Result<Vec<u8>> {
        if node.size > MAX_DIR_BYTES {
            return Err(bad("a directory is unreasonably large"));
        }
        match &node.data {
            FileData::Inline(d) => Ok(d.clone()),
            FileData::Extents(v) => {
                let mut buf = vec![0u8; node.size as usize];
                for e in v {
                    if e.off >= node.size {
                        break;
                    }
                    let len = e.len.min(node.size - e.off) as usize;
                    if let Some(phys) = e.phys {
                        let dst = get_mut(&mut buf, e.off as usize, len)?;
                        read_at(&mut inner.file, phys, dst)?;
                    }
                }
                Ok(buf)
            }
        }
    }

    fn dir(&self, inner: &mut Inner, icb: LongAd) -> io::Result<Arc<Vec<RawEntry>>> {
        let key = (icb.part, icb.lbn);
        if let Some(d) = inner.dirs.get(&key) {
            return Ok(d.clone());
        }
        let node = self.node(inner, icb)?;
        if !node.is_dir() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "not a directory"));
        }
        let data = self.load(inner, &node)?;
        let mut out = Vec::new();
        let mut pos = 0usize;
        // A real disc folder holds at most a few thousand entries. A crafted directory could
        // claim far more and make the reader fetch each one; the count is held to a sane limit.
        const MAX_ENTRIES: usize = 100_000;
        while pos < data.len() && out.len() < MAX_ENTRIES {
            let rest = &data[pos..];
            if rest.iter().all(|&v| v == 0) {
                break; // zero padding after the last entry
            }
            expect_tag(rest, TAG_FILE_IDENTIFIER, "a directory entry")?;
            let flags = u8_at(rest, 18)?;
            let name_len = u8_at(rest, 19)? as usize;
            let child = long_ad_at(rest, 20)?;
            let impl_len = u16_at(rest, 36)? as usize;
            let name = get(rest, 38 + impl_len, name_len)?;
            let total = (38 + impl_len + name_len + 3) & !3;
            let deleted = flags & 0x04 != 0;
            let parent = flags & 0x08 != 0;
            if !deleted && !parent && name_len > 0 {
                if let Some(name) = decode_chars(name) {
                    if !name.is_empty()
                        && !name.contains(['/', '\\', '\0'])
                        && name != "."
                        && name != ".."
                    {
                        out.push(RawEntry {
                            name,
                            is_dir: flags & 0x02 != 0,
                            icb: child,
                        });
                    }
                }
            }
            pos += total;
        }
        let out = Arc::new(out);
        inner.dirs.insert(key, out.clone());
        Ok(out)
    }

    /// Walks `path` from the root and returns the entry it names (`None` for the root itself).
    fn resolve(&self, inner: &mut Inner, path: &str) -> io::Result<(LongAd, bool)> {
        let mut cur = self.root;
        let mut is_dir = true;
        let mut depth = 0usize;
        for part in path.split('/').filter(|p| !p.is_empty()) {
            depth += 1;
            if depth > MAX_DEPTH {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "path is too deep",
                ));
            }
            if !is_dir {
                return Err(io::Error::new(io::ErrorKind::NotFound, path.to_string()));
            }
            let entries = self.dir(inner, cur)?;
            let found = entries
                .iter()
                .find(|e| e.name == part)
                .or_else(|| entries.iter().find(|e| e.name.eq_ignore_ascii_case(part)))
                .or_else(|| {
                    let want = part.to_lowercase();
                    entries.iter().find(|e| e.name.to_lowercase() == want)
                })
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, path.to_string()))?;
            cur = found.icb;
            is_dir = found.is_dir;
        }
        Ok((cur, is_dir))
    }
}

impl DiscFs for UdfFs {
    fn list(&self, path: &str) -> io::Result<Vec<DirEntry>> {
        let mut inner = self.lock();
        let (icb, is_dir) = self.resolve(&mut inner, path)?;
        if !is_dir {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("{path} is not a folder"),
            ));
        }
        let raw = self.dir(&mut inner, icb)?;
        let mut out = Vec::with_capacity(raw.len());
        for e in raw.iter() {
            let size = if e.is_dir {
                0
            } else {
                self.node(&mut inner, e.icb)?.size
            };
            out.push(DirEntry {
                name: e.name.clone(),
                is_dir: e.is_dir,
                size,
            });
        }
        out.sort_by_key(|a| a.name.to_uppercase());
        Ok(out)
    }

    fn open(&self, path: &str) -> io::Result<Box<dyn ReadSeek>> {
        let node = {
            let mut inner = self.lock();
            let (icb, is_dir) = self.resolve(&mut inner, path)?;
            if is_dir {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{path} is a folder"),
                ));
            }
            self.node(&mut inner, icb)?
        };
        if node.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{path} is a folder"),
            ));
        }
        if self.image_len > 0 {
            if let FileData::Extents(v) = &node.data {
                for e in v.iter().filter(|e| e.off < node.size) {
                    let len = e.len.min(node.size - e.off);
                    if e.phys
                        .is_some_and(|p| p.checked_add(len).is_none_or(|end| end > self.image_len))
                    {
                        return Err(bad(format!(
                            "{path} reaches past the end of the image file (truncated image?)"
                        )));
                    }
                }
            }
        }
        Ok(Box::new(UdfReader {
            file: File::open(&self.path)?,
            file_pos: None,
            node,
            pos: 0,
        }))
    }

    fn label(&self) -> String {
        self.label.clone()
    }

    fn describe(&self) -> String {
        self.path.display().to_string()
    }
}

/// Reads one file of the image through its own handle on the image file.
struct UdfReader {
    file: File,
    /// Where the image handle currently stands, when known (saves a seek per read).
    file_pos: Option<u64>,
    node: Arc<Node>,
    pos: u64,
}

impl Read for UdfReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let size = self.node.size;
        if buf.is_empty() || self.pos >= size {
            return Ok(0);
        }
        let want = (buf.len() as u64).min(size - self.pos);
        match &self.node.data {
            FileData::Inline(d) => {
                let start = self.pos as usize;
                let src = d
                    .get(start..start + want as usize)
                    .ok_or_else(|| bad("embedded file data is cut short"))?;
                buf[..src.len()].copy_from_slice(src);
                self.pos += want;
                Ok(want as usize)
            }
            FileData::Extents(v) => {
                let idx = v.partition_point(|e| e.off + e.len <= self.pos);
                let e = v
                    .get(idx)
                    .filter(|e| e.off <= self.pos)
                    .ok_or_else(|| bad("a file has a hole in its extent list"))?;
                let within = self.pos - e.off;
                let n = want.min(e.len - within) as usize;
                match e.phys {
                    None => {
                        buf[..n].fill(0);
                        self.pos += n as u64;
                        Ok(n)
                    }
                    Some(phys) => {
                        let at = phys + within;
                        if self.file_pos != Some(at) {
                            self.file_pos = None;
                            self.file.seek(SeekFrom::Start(at))?;
                        }
                        let got = match self.file.read(&mut buf[..n]) {
                            Ok(g) => g,
                            Err(err) => {
                                self.file_pos = None;
                                return Err(err);
                            }
                        };
                        if got == 0 {
                            self.file_pos = None;
                            return Err(io::Error::new(
                                io::ErrorKind::UnexpectedEof,
                                "the image file ends inside a file (truncated image?)",
                            ));
                        }
                        self.file_pos = Some(at + got as u64);
                        self.pos += got as u64;
                        Ok(got)
                    }
                }
            }
        }
    }
}

impl Seek for UdfReader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::End(d) => self.node.size.checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        };
        match target {
            Some(p) => {
                self.pos = p;
                Ok(p)
            }
            None => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before the start of the file",
            )),
        }
    }
}
