//! Writes Matroska (MKV) files, and reads them back to check them. Format: RFC 8794 (EBML)
//! and RFC 9559 (Matroska).

#[path = "intro.rs"]
pub mod intro;
#[path = "qsv_hdr.rs"]
pub(crate) mod qsv_hdr;
use crate::codecs::{Kind, TrackInit};
use sha2::{Digest, Sha256};
use std::io::{self, Read, Seek, SeekFrom, Write};

const ID_EBML: u32 = 0x1A45DFA3;
const ID_SEGMENT: u32 = 0x18538067;
const ID_SEEKHEAD: u32 = 0x114D9B74;
const ID_INFO: u32 = 0x1549A966;
const ID_TRACKS: u32 = 0x1654AE6B;
const ID_CHAPTERS: u32 = 0x1043A770;
const ID_CLUSTER: u32 = 0x1F43B675;
const ID_CUES: u32 = 0x1C53BB6B;
const ID_VOID: u32 = 0xEC;
const ID_BLOCKGROUP: u32 = 0xa0;
const ID_SIMPLEBLOCK: u32 = 0xA3;
const ID_CLUSTER_TIME: u32 = 0xE7;

/// One millisecond per time unit, the usual choice.
pub const TIMESTAMP_SCALE_NS: u64 = 1_000_000;
/// Space kept at the start of the file for the index of sections.
const SEEKHEAD_RESERVE: usize = 128;
/// A cluster is closed when it spans this long…
const CLUSTER_MAX_MS: i64 = 5000;
/// …or holds this many bytes…
const CLUSTER_MAX_BYTES: usize = 16 * 1024 * 1024;
/// …and a video key frame starts a new one once the current one spans this long.
const CLUSTER_KEYFRAME_MS: i64 = 1000;
/// At most one index entry per track in this many milliseconds.
const CUE_SPACING_MS: i64 = 500;

fn id_bytes(id: u32) -> Vec<u8> {
    let b = id.to_be_bytes();
    let skip = b.iter().take_while(|&&x| x == 0).count();
    b[skip..].to_vec()
}

/// A size in the shortest variable-length form.
fn size_bytes(size: u64) -> Vec<u8> {
    for len in 1..=8u32 {
        // All ones is reserved for "unknown", so a size must stay below it.
        if size < (1u64 << (7 * len)) - 1 {
            let v = size | (1u64 << (7 * len));
            return v.to_be_bytes()[(8 - len as usize)..].to_vec();
        }
    }
    panic!("size too large for EBML");
}

fn size_bytes_8(size: u64) -> [u8; 8] {
    (size | (1u64 << 56)).to_be_bytes()
}

fn el(id: u32, payload: &[u8]) -> Vec<u8> {
    let mut v = id_bytes(id);
    v.extend(size_bytes(payload.len() as u64));
    v.extend_from_slice(payload);
    v
}

fn el_uint(id: u32, value: u64) -> Vec<u8> {
    let b = value.to_be_bytes();
    let skip = b.iter().take_while(|&&x| x == 0).count().min(7);
    el(id, &b[skip..])
}

fn el_float(id: u32, value: f64) -> Vec<u8> {
    el(id, &value.to_be_bytes())
}

fn el_str(id: u32, value: &str) -> Vec<u8> {
    el(id, value.as_bytes())
}

/// An empty filler element of exactly `total` bytes (2 or more).
fn void(total: usize) -> Vec<u8> {
    assert!(total >= 2);
    let mut v = vec![ID_VOID as u8];
    if total - 2 < 127 {
        v.push(0x80 | (total - 2) as u8);
        v.resize(total, 0);
    } else {
        v.extend_from_slice(&size_bytes_8((total - 9) as u64));
        v.resize(total, 0);
    }
    v
}

#[derive(Clone, Debug)]
pub struct MkvTrack {
    pub number: u64,
    pub kind: Kind,
    pub init: TrackInit,
    /// Three-letter language code, or empty when unknown.
    pub lang: String,
    pub name: String,
    pub default: bool,
    pub forced: bool,
    pub dovi: Option<crate::rip::dovi::Config>,
    /// Length of one frame in nanoseconds, when it is constant.
    pub default_duration_ns: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MkvSummary {
    pub bytes: u64,
    pub clusters: u64,
    pub blocks: u64,
    pub block_payload_bytes: u64,
    pub duration_ms: u64,
}

struct Block {
    track: u64,
    time_ms: i64,
    flags: u8,
    group: Option<Vec<u8>>,
    data_at: usize,
    data_len: usize,
    cue: bool,
}

pub struct MkvWriter<W: Write + Seek> {
    w: W,
    segment_start: u64,
    duration_at: u64,
    positions: Vec<(u32, u64)>,
    blocks: Vec<Block>,
    payload: Vec<u8>,
    cluster_min: i64,
    cluster_max: i64,
    cues: Vec<(i64, u64, u64)>,
    last_cue: Vec<(u64, i64)>,
    has_video: bool,
    cue_track: u64,
    end_ms: i64,
    summary: MkvSummary,
}

fn track_entry(t: &MkvTrack) -> Vec<u8> {
    let mut e = Vec::new();
    e.extend(el_uint(0xD7, t.number));
    e.extend(el_uint(0x73C5, t.number));
    e.extend(el_uint(
        0x83,
        match t.kind {
            Kind::Video => 1,
            Kind::Audio => 2,
            Kind::Subtitle => 0x11,
        },
    ));
    e.extend(el_uint(0x88, t.default as u64));
    e.extend(el_uint(0x55AA, t.forced as u64));
    e.extend(el_uint(0x9C, 0));
    e.extend(el_str(
        0x22B59C,
        if t.lang.len() == 3 { &t.lang } else { "und" },
    ));
    if !t.name.is_empty() {
        e.extend(el_str(0x536E, &t.name));
    }
    e.extend(el_str(0x86, t.init.codec_id));
    if !t.init.private.is_empty() {
        e.extend(el(0x63A2, &t.init.private));
    }
    if let Some(config) = &t.dovi {
        e.extend(el_uint(0x6de7, 1));
        for (kind, data) in [(b"hvcE", &config.hvce[..]), (b"dvcC", &config.dvcc[..])] {
            let mut mapping = el(0x41e7, kind);
            mapping.extend(el(0x41ed, data));
            e.extend(el(0x41e4, &mapping));
        }
    }
    if let Some(d) = t.default_duration_ns {
        e.extend(el_uint(0x23E383, d));
    }
    if let Some(v) = &t.init.video {
        let mut b = Vec::new();
        b.extend(el_uint(0xB0, v.width as u64));
        b.extend(el_uint(0xBA, v.height as u64));
        b.extend(el_uint(0x54B0, v.display_width.max(1) as u64));
        b.extend(el_uint(0x54BA, v.display_height.max(1) as u64));
        b.extend(el_uint(0x9A, if v.interlaced { 1 } else { 2 }));
        e.extend(el(0xE0, &b));
    }
    if let Some(a) = &t.init.audio {
        let mut b = Vec::new();
        b.extend(el_float(0xB5, a.sample_rate as f64));
        b.extend(el_uint(0x9F, a.channels as u64));
        if a.bits > 0 {
            b.extend(el_uint(0x6264, a.bits as u64));
        }
        e.extend(el(0xE1, &b));
    }
    el(0xAE, &e)
}

// Fixed-width timestamps let us align chapters after scanning the video without
// moving any other element, including clusters already referenced by cues.
fn chapter_element(chapters: &[(u64, String)]) -> Vec<u8> {
    let mut atoms = Vec::new();
    atoms.extend(el_uint(0x45BD, 0)); // chapters are not hidden
    atoms.extend(el_uint(0x45DB, 1)); // the default edition
    for (i, (start, name)) in chapters.iter().enumerate() {
        let mut a = Vec::new();
        a.extend(el_uint(0x73C4, i as u64 + 1));
        a.extend(el(0x91, &start.to_be_bytes()));
        a.extend(el_uint(0x98, 0));
        a.extend(el_uint(0x4598, 1));
        let mut d = Vec::new();
        d.extend(el_str(0x85, name));
        d.extend(el_str(0x437C, "eng"));
        a.extend(el(0x80, &d));
        atoms.extend(el(0xB6, &a));
    }

    el(ID_CHAPTERS, &el(0x45B9, &atoms))
}
impl<W: Write + Seek> MkvWriter<W> {
    pub fn align_chapters(
        &mut self,
        before: &[(u64, String)],
        after: &[(u64, String)],
    ) -> io::Result<()> {
        if before == after {
            return Ok(());
        }
        let data = chapter_element(after);
        if data.len() != chapter_element(before).len() {
            return Err(io::Error::other("Chapter header changed length"));
        }
        let &(_, pos) = self
            .positions
            .iter()
            .find(|(id, _)| *id == ID_CHAPTERS)
            .ok_or_else(|| io::Error::other("Missing chapter header"))?;
        let back = self.w.stream_position()?;
        self.w.seek(SeekFrom::Start(self.segment_start + pos))?;
        self.w.write_all(&data)?;
        self.w.seek(SeekFrom::Start(back))?;
        Ok(())
    }

    /// Writes the file header. `chapters` are start times in nanoseconds with their names.
    pub fn new(
        mut w: W,
        title: &str,
        app: &str,
        uid: [u8; 16],
        tracks: &[MkvTrack],
        chapters: &[(u64, String)],
        cover: Option<&crate::movie::Cover>,
    ) -> io::Result<Self> {
        let mut head = Vec::new();
        head.extend(el_uint(0x4286, 1));
        head.extend(el_uint(0x42F7, 1));
        head.extend(el_uint(0x42F2, 4));
        head.extend(el_uint(0x42F3, 8));
        head.extend(el_str(0x4282, "matroska"));
        head.extend(el_uint(0x4287, 4));
        head.extend(el_uint(0x4285, 2));
        w.write_all(&el(ID_EBML, &head))?;
        w.write_all(&id_bytes(ID_SEGMENT))?;
        // The size is filled in when the file is finished.
        w.write_all(&[0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff])?;
        let segment_start = w.stream_position()?;
        w.write_all(&void(SEEKHEAD_RESERVE))?;

        let mut positions = Vec::new();
        let mut info = Vec::new();
        info.extend(el_uint(0x2AD7B1, TIMESTAMP_SCALE_NS));
        info.extend(el_str(0x4D80, app));
        info.extend(el_str(0x5741, app));
        info.extend(el(0x73A4, &uid));
        if !title.is_empty() {
            info.extend(el_str(0x7BA9, title));
        }
        let duration_in_info = info.len() + 3; // id (2 bytes) + size (1 byte)
        info.extend(el_float(0x4489, 0.0));
        let info_el = el(ID_INFO, &info);
        let info_at = w.stream_position()?;
        positions.push((ID_INFO, info_at - segment_start));
        let duration_at = info_at + (info_el.len() - info.len()) as u64 + duration_in_info as u64;
        w.write_all(&info_el)?;

        let mut body = Vec::new();
        for t in tracks {
            body.extend(track_entry(t));
        }
        positions.push((ID_TRACKS, w.stream_position()? - segment_start));
        w.write_all(&el(ID_TRACKS, &body))?;

        if let Some(art) = cover {
            const ATTACHMENTS: u32 = 0x1941A469;
            let mut file = el_str(0x466E, art.name);
            file.extend(el_str(0x4660, art.mime));
            file.extend(el_uint(0x46AE, 1));
            file.extend(el(0x465C, &art.bytes));
            positions.push((ATTACHMENTS, w.stream_position()? - segment_start));
            w.write_all(&el(ATTACHMENTS, &el(0x61A7, &file)))?;
        }
        if !chapters.is_empty() {
            positions.push((ID_CHAPTERS, w.stream_position()? - segment_start));
            w.write_all(&chapter_element(chapters))?;
        }

        let has_video = tracks.iter().any(|t| t.kind == Kind::Video);
        let cue_track = tracks
            .iter()
            .find(|t| t.kind == Kind::Video)
            .or_else(|| tracks.iter().find(|t| t.kind == Kind::Audio))
            .map(|t| t.number)
            .unwrap_or(1);
        Ok(Self {
            w,
            segment_start,
            duration_at,
            positions,
            blocks: Vec::new(),
            payload: Vec::new(),
            cluster_min: 0,
            cluster_max: 0,
            cues: Vec::new(),
            last_cue: Vec::new(),
            has_video,
            cue_track,
            end_ms: 0,
            summary: MkvSummary::default(),
        })
    }

    /// Adds one frame. `time_ns` and `duration_ns` are measured from the start of the title.
    pub fn write_frame(
        &mut self,
        track: u64,
        kind: Kind,
        time_ns: i64,
        duration_ns: i64,
        key: bool,
        data: &[u8],
    ) -> io::Result<()> {
        let time_ms =
            ((time_ns.max(0) as u64 + TIMESTAMP_SCALE_NS / 2) / TIMESTAMP_SCALE_NS) as i64;
        if !self.blocks.is_empty() {
            let span_with = time_ms.max(self.cluster_max) - time_ms.min(self.cluster_min);
            let span = self.cluster_max - self.cluster_min;
            let at_key = kind == Kind::Video && key && span >= CLUSTER_KEYFRAME_MS;
            if at_key
                || span_with > CLUSTER_MAX_MS
                || self.payload.len() + data.len() > CLUSTER_MAX_BYTES
            {
                self.flush_cluster()?;
            }
        }
        if self.blocks.is_empty() {
            self.cluster_min = time_ms;
            self.cluster_max = time_ms;
        } else {
            self.cluster_min = self.cluster_min.min(time_ms);
            self.cluster_max = self.cluster_max.max(time_ms);
        }
        // Index video key frames; without video, the first block of each cluster.
        let mut cue = false;
        let wants = if self.has_video {
            kind == Kind::Video && key
        } else {
            track == self.cue_track && !self.blocks.iter().any(|b| b.cue)
        };
        if wants {
            let last = self.last_cue.iter_mut().find(|(t, _)| *t == track);
            match last {
                Some((_, t)) if time_ms - *t < CUE_SPACING_MS && time_ms >= *t => {}
                Some((_, t)) => {
                    *t = time_ms;
                    cue = true;
                }
                None => {
                    self.last_cue.push((track, time_ms));
                    cue = true;
                }
            }
        }
        self.blocks.push(Block {
            track,
            time_ms,
            flags: if key { 128 } else { 0 },
            group: if kind == Kind::Subtitle && key && duration_ns >= 1_000_000 {
                Some(el_uint(0x9b, (duration_ns as u64 + 500_000) / 1_000_000))
            } else {
                None
            },
            data_at: self.payload.len(),
            data_len: data.len(),
            cue,
        });
        self.payload.extend_from_slice(data);
        let end = ((time_ns.max(0) + duration_ns.max(0)) as u64 + TIMESTAMP_SCALE_NS / 2)
            / TIMESTAMP_SCALE_NS;
        self.end_ms = self.end_ms.max(end as i64).max(time_ms);
        Ok(())
    }

    fn flush_cluster(&mut self) -> io::Result<()> {
        if self.blocks.is_empty() {
            return Ok(());
        }
        let base = self.cluster_min;
        let mut body = el_uint(ID_CLUSTER_TIME, base as u64);
        body.reserve(self.payload.len() + self.blocks.len() * 12);
        let cluster_pos = self.w.stream_position()? - self.segment_start;
        for b in &self.blocks {
            let rel = (b.time_ms - base) as i16;
            let mut track = size_bytes(b.track);
            if b.track >= 127 {
                track = (b.track as u16 | 0x4000).to_be_bytes().to_vec();
            }
            let size = track.len() + 3 + b.data_len;
            let encoded = size_bytes(size as u64);
            if let Some(extra) = &b.group {
                body.extend(id_bytes(ID_BLOCKGROUP));
                body.extend(size_bytes((1 + encoded.len() + size + extra.len()) as u64));
                body.push(0xa1);
            } else {
                body.push(ID_SIMPLEBLOCK as u8);
            }
            body.extend(encoded);
            body.extend(track);
            body.extend_from_slice(&rel.to_be_bytes());
            body.push(if b.group.is_some() {
                b.flags & 0x0e
            } else {
                b.flags
            });
            body.extend_from_slice(&self.payload[b.data_at..b.data_at + b.data_len]);
            if let Some(extra) = &b.group {
                body.extend_from_slice(extra);
            }
            if b.cue {
                self.cues.push((b.time_ms, b.track, cluster_pos));
            }
            self.summary.blocks += 1;
            self.summary.block_payload_bytes += b.data_len as u64;
        }
        self.w.write_all(&id_bytes(ID_CLUSTER))?;
        self.w.write_all(&size_bytes(body.len() as u64))?;
        self.w.write_all(&body)?;
        self.summary.clusters += 1;
        self.blocks.clear();
        self.payload.clear();
        Ok(())
    }

    /// Writes the index, fills in the sizes left open at the start, and returns what was written.
    pub fn finish(mut self) -> io::Result<(W, MkvSummary)> {
        self.flush_cluster()?;
        if !self.cues.is_empty() {
            let mut body = Vec::new();
            for &(time, track, pos) in &self.cues {
                let mut tp = el_uint(0xF7, track);
                tp.extend(el_uint(0xF1, pos));
                let mut p = el_uint(0xB3, time as u64);
                p.extend(el(0xB7, &tp));
                body.extend(el(0xBB, &p));
            }
            self.positions
                .push((ID_CUES, self.w.stream_position()? - self.segment_start));
            self.w.write_all(&el(ID_CUES, &body))?;
        }
        let end = self.w.stream_position()?;
        // Segment size.
        self.w.seek(SeekFrom::Start(self.segment_start - 8))?;
        self.w.write_all(&size_bytes_8(end - self.segment_start))?;
        // Index of sections, in the space kept for it.
        let mut seeks = Vec::new();
        for &(id, pos) in &self.positions {
            let mut s = el(0x53AB, &id_bytes(id));
            s.extend(el_uint(0x53AC, pos));
            seeks.extend(el(0x4DBB, &s));
        }
        let mut head = el(ID_SEEKHEAD, &seeks);
        if head.len() + 2 <= SEEKHEAD_RESERVE {
            let rest = SEEKHEAD_RESERVE - head.len();
            head.extend(void(rest));
            self.w.write_all(&head)?;
        }
        // Duration.
        self.w.seek(SeekFrom::Start(self.duration_at))?;
        self.w.write_all(&(self.end_ms as f64).to_be_bytes())?;
        self.w.seek(SeekFrom::Start(end))?;
        self.w.flush()?;
        self.summary.bytes = end;
        self.summary.duration_ms = self.end_ms as u64;
        Ok((self.w, self.summary))
    }
}

// ---------------------------------------------------------------------------------------------
// Reading back

fn read_id<R: Read>(r: &mut R) -> io::Result<(u32, u64)> {
    let mut first = [0u8; 1];
    r.read_exact(&mut first)?;
    let len = first[0].leading_zeros() as usize + 1;
    if len > 4 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad element id"));
    }
    let mut id = first[0] as u32;
    let mut rest = [0u8; 3];
    r.read_exact(&mut rest[..len - 1])?;
    for &b in &rest[..len - 1] {
        id = (id << 8) | b as u32;
    }
    Ok((id, len as u64))
}

fn read_size<R: Read>(r: &mut R) -> io::Result<(u64, u64)> {
    let mut first = [0u8; 1];
    r.read_exact(&mut first)?;
    let len = first[0].leading_zeros() as usize + 1;
    if len > 8 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "bad element size",
        ));
    }
    let mut v = (first[0] as u64) & ((1u64 << (8 - len)) - 1);
    let mut rest = [0u8; 7];
    r.read_exact(&mut rest[..len - 1])?;
    for &b in &rest[..len - 1] {
        v = (v << 8) | b as u64;
    }
    Ok((v, len as u64))
}

/// Walks a finished file and counts what is in it. Fails when the structure is broken: an
/// element running past the end of the file, a missing section, or a wrong total size.
pub fn verify<R: Read + Seek>(inner: R) -> io::Result<MkvSummary> {
    verify_video(inner, None)
}

pub fn verify_video<R: Read + Seek>(
    inner: R,
    expected: Option<(&[MkvTrack], u64, [u8; 32], &std::sync::atomic::AtomicBool)>,
) -> io::Result<MkvSummary> {
    let mut video_hash = Sha256::new();
    /// A reader that knows where it is, so it can skip ahead without throwing its buffer away.
    struct At<R: Read + Seek> {
        r: io::BufReader<R>,
        pos: u64,
    }
    impl<R: Read + Seek> At<R> {
        fn go(&mut self, to: u64) -> io::Result<()> {
            if to != self.pos {
                self.r.seek_relative(to as i64 - self.pos as i64)?;
                self.pos = to;
            }
            Ok(())
        }
    }
    impl<R: Read + Seek> Read for At<R> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.r.read(buf)?;
            self.pos += n as u64;
            Ok(n)
        }
    }
    let bad = |m: &str| io::Error::new(io::ErrorKind::InvalidData, m.to_string());
    let mut r = At {
        r: io::BufReader::with_capacity(1 << 20, inner),
        pos: 0,
    };
    let file_len = r.r.seek(SeekFrom::End(0))?;
    r.r.seek(SeekFrom::Start(0))?;
    let (id, _) = read_id(&mut r)?;
    if id != ID_EBML {
        return Err(bad("the file does not start with an EBML header"));
    }
    let (size, _) = read_size(&mut r)?;
    let after_head = r
        .pos
        .checked_add(size)
        .filter(|&p| p <= file_len)
        .ok_or_else(|| bad("the header runs past the end of the file"))?;
    r.go(after_head)?;
    let (id, _) = read_id(&mut r)?;
    if id != ID_SEGMENT {
        return Err(bad("no segment after the header"));
    }
    let (seg_size, _) = read_size(&mut r)?;
    let seg_start = r.pos;
    if seg_start.checked_add(seg_size) != Some(file_len) {
        return Err(bad("the segment size does not match the file size"));
    }
    let mut s = MkvSummary {
        bytes: file_len,
        ..Default::default()
    };
    let (mut saw_info, mut saw_tracks) = (false, false);
    let mut pos = seg_start;
    while pos < file_len {
        r.go(pos)?;
        let (id, id_len) = read_id(&mut r)?;
        let (size, size_len) = read_size(&mut r)?;
        let body = pos + id_len + size_len;
        let end = body
            .checked_add(size)
            .ok_or_else(|| bad("element size overflow"))?;
        if end > file_len {
            return Err(bad("an element runs past the end of the file"));
        }
        match id {
            ID_INFO => {
                saw_info = true;
                if size > 1 << 20 {
                    return Err(bad("the info section is too large"));
                }
                let mut buf = vec![0u8; size as usize];
                r.read_exact(&mut buf)?;
                let mut c = io::Cursor::new(&buf);
                while (c.position() as usize) < buf.len() {
                    let (iid, _) = read_id(&mut c)?;
                    let (isize, _) = read_size(&mut c)?;
                    let at = c.position() as usize;
                    let iend = at
                        .checked_add(isize as usize)
                        .filter(|&e| e <= buf.len())
                        .ok_or_else(|| bad("broken info section"))?;
                    if iid == 0x4489 && isize == 8 {
                        s.duration_ms =
                            f64::from_be_bytes(buf[at..at + 8].try_into().unwrap()) as u64;
                    }
                    c.set_position(iend as u64);
                }
            }
            ID_TRACKS => {
                if let Some((tracks, _, _, _)) = expected {
                    let header: Vec<u8> = tracks.iter().flat_map(track_entry).collect();
                    if saw_tracks || size != header.len() as u64 {
                        return Err(bad("unexpected track header"));
                    }
                    let mut data = vec![0; header.len()];
                    r.read_exact(&mut data)?;
                    if data != header {
                        return Err(bad("Dolby Vision track metadata changed"));
                    }
                }
                saw_tracks = true;
            }
            ID_CLUSTER => {
                s.clusters += 1;
                let mut p = body;
                while p < end {
                    r.go(p)?;
                    let (bid, bid_len) = read_id(&mut r)?;
                    let (bsize, bsize_len) = read_size(&mut r)?;
                    let bbody = p + bid_len + bsize_len;
                    let bend = bbody
                        .checked_add(bsize)
                        .filter(|&e| e <= end)
                        .ok_or_else(|| bad("a block runs past the end of its cluster"))?;
                    if bid == ID_BLOCKGROUP {
                        let mut q = bbody;
                        let mut found = false;
                        while q < bend {
                            r.go(q)?;
                            let (child, a) = read_id(&mut r)?;
                            let (len, b) = read_size(&mut r)?;
                            q = (q + a + b)
                                .checked_add(len)
                                .filter(|&e| e <= bend)
                                .ok_or_else(|| bad("invalid BlockGroup child"))?;
                            if child == 0xa1 {
                                let (_, width) = read_size(&mut r)?;
                                if found || len <= width + 3 {
                                    return Err(bad("invalid grouped block"));
                                }
                                s.blocks += 1;
                                s.block_payload_bytes += len - width - 3;
                                found = true;
                            }
                        }
                        if !found {
                            return Err(bad("BlockGroup missing Block"));
                        }
                    } else if bid == ID_SIMPLEBLOCK {
                        let (track, track_len) = read_size(&mut r)?;
                        if bsize < track_len + 3 {
                            return Err(bad("a block is too short"));
                        }
                        s.blocks += 1;
                        let len = bsize - track_len - 3;
                        s.block_payload_bytes += len;
                        if let Some((_, video, _, cancel)) = expected {
                            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                                return Err(bad("Verification cancelled"));
                            }
                            if track == video {
                                r.go(r.pos + 3)?;
                                video_hash.update(len.to_be_bytes());
                                if io::copy(&mut (&mut r).take(len), &mut video_hash)? != len {
                                    return Err(bad("truncated video"));
                                }
                            }
                        }
                    }
                    p = bend;
                }
            }
            _ => {}
        }
        pos = end;
    }
    if let Some((_, _, digest, _)) = expected {
        if video_hash.finalize()[..] != digest {
            return Err(bad("Dolby Vision video payload mismatch"));
        }
    }
    if !saw_info || !saw_tracks {
        return Err(bad("the file has no info or track section"));
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codecs::AudioInfo;
    use std::io::Cursor;

    #[test]
    fn sizes_use_the_shortest_form() {
        assert_eq!(size_bytes(0), vec![0x80]);
        assert_eq!(size_bytes(126), vec![0xfe]);
        assert_eq!(size_bytes(127), vec![0x40, 0x7f]);
        assert_eq!(size_bytes(16382), vec![0x7f, 0xfe]);
        assert_eq!(size_bytes(16383), vec![0x20, 0x3f, 0xff]);
        for n in [2usize, 3, 50, 128, 129, 200, 5000] {
            assert_eq!(void(n).len(), n);
        }
    }

    #[test]
    fn verify_video_rejects_changed_packets_headers_and_cancellation() {
        let tracks = [MkvTrack {
            number: 1,
            kind: Kind::Video,
            init: TrackInit {
                codec_id: "V_MPEGH/ISO/HEVC",
                ..Default::default()
            },
            lang: "und".into(),
            name: String::new(),
            default: true,
            forced: false,
            dovi: Some(crate::rip::dovi::Config {
                hvce: vec![1, 2],
                dvcc: [1; 24],
            }),
            default_duration_ns: None,
        }];
        let mut w = MkvWriter::new(
            Cursor::new(Vec::new()),
            "Test",
            "Test",
            [7; 16],
            &tracks,
            &[],
            None,
        )
        .unwrap();
        let payload = b"video-payload";
        w.write_frame(1, Kind::Video, 0, 10_000_000, true, payload)
            .unwrap();
        let bytes = w.finish().unwrap().0.into_inner();
        let hash = Sha256::new()
            .chain_update((payload.len() as u64).to_be_bytes())
            .chain_update(payload)
            .finalize()
            .into();
        let cancelled = std::sync::atomic::AtomicBool::new(false);
        let check = |b: &[u8]| verify_video(Cursor::new(b), Some((&tracks, 1, hash, &cancelled)));
        assert!(check(&bytes).is_ok());
        for target in [&payload[..], b"dvcC", b"hvcE"] {
            let mut bad = bytes.clone();
            let at = bad.windows(target.len()).position(|x| x == target).unwrap();
            bad[at] ^= 1;
            assert!(check(&bad).is_err());
        }
        cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(check(&bytes).is_err());
    }
    #[test]
    fn timed_pgs_roundtrip() {
        let track = MkvTrack {
            number: 1,
            kind: Kind::Subtitle,
            init: TrackInit {
                codec_id: "S_HDMV/PGS",
                private: vec![],
                video: None,
                audio: None,
            },
            lang: "eng".into(),
            name: String::new(),
            default: false,
            forced: false,
            dovi: None,
            default_duration_ns: None,
        };
        let mut w = MkvWriter::new(
            Cursor::new(Vec::new()),
            "PGS",
            "test",
            [8; 16],
            &[track],
            &[],
            None,
        )
        .unwrap();
        w.write_frame(1, Kind::Subtitle, 0, 1_250_000_000, true, &[22, 0, 0])
            .unwrap();
        let (cur, summary) = w.finish().unwrap();
        let duration = el_uint(0x9b, 1250);
        assert!(cur.get_ref().windows(duration.len()).any(|v| v == duration));
        assert_eq!(verify(Cursor::new(cur.into_inner())).unwrap(), summary);
    }
    #[test]
    fn written_file_reads_back() {
        let track = MkvTrack {
            number: 1,
            kind: Kind::Audio,
            init: TrackInit {
                codec_id: "A_AC3",
                private: vec![],
                video: None,
                audio: Some(AudioInfo {
                    channels: 6,
                    sample_rate: 48000,
                    bits: 0,
                }),
            },
            lang: "eng".into(),
            name: String::new(),
            default: true,
            forced: false,
            dovi: None,
            default_duration_ns: None,
        };
        let mut w = MkvWriter::new(
            Cursor::new(Vec::new()),
            "Test",
            "test",
            [7; 16],
            &[track],
            &[(0, "Chapter 01".into())],
            None,
        )
        .unwrap();
        let mut bytes = 0u64;
        for i in 0..1000i64 {
            let data = vec![i as u8; 100 + (i % 7) as usize];
            bytes += data.len() as u64;
            w.write_frame(1, Kind::Audio, i * 32_000_000, 32_000_000, true, &data)
                .unwrap();
        }
        let (cur, summary) = w.finish().unwrap();
        let back = verify(Cursor::new(cur.into_inner())).unwrap();
        assert_eq!(summary.blocks, 1000);
        assert_eq!(summary.block_payload_bytes, bytes);
        assert_eq!(back, summary);
        assert_eq!(back.duration_ms, 32000);
        assert!(back.clusters >= 6);
    }

    #[test]
    fn a_cut_file_is_rejected() {
        let track = MkvTrack {
            number: 1,
            kind: Kind::Subtitle,
            init: TrackInit {
                codec_id: "S_HDMV/PGS",
                ..Default::default()
            },
            lang: String::new(),
            name: String::new(),
            default: false,
            forced: false,
            dovi: None,
            default_duration_ns: None,
        };
        let mut w = MkvWriter::new(
            Cursor::new(Vec::new()),
            "",
            "test",
            [1; 16],
            &[track],
            &[],
            None,
        )
        .unwrap();
        w.write_frame(1, Kind::Subtitle, 0, 0, true, &[1, 2, 3])
            .unwrap();
        let (cur, _) = w.finish().unwrap();
        let mut bytes = cur.into_inner();
        bytes.truncate(bytes.len() - 2);
        assert!(verify(Cursor::new(bytes)).is_err());
    }
}
