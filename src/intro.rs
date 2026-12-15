//! Native intro matching and stream-copy edits for finished MKVCraft files.
use super::*;
#[path = "season.rs"]
pub mod season;
use crate::optimizer::Job;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::BufWriter,
    path::{Path, PathBuf},
    time::SystemTime,
};
const ART: u32 = 0x1941a469;
const LIMIT: u64 = 600_000;
fn bad(s: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}
fn check(job: &Job) -> io::Result<()> {
    job.check().map_err(io::Error::other)
}
fn uint(b: &[u8]) -> io::Result<u64> {
    if b.is_empty() || b.len() > 8 {
        return Err(bad("Invalid MKV integer"));
    }
    Ok(b.iter().fold(0, |v, b| v << 8 | *b as u64))
}
fn fields<'a>(
    mut b: &'a [u8],
    mut visit: impl FnMut(u32, &'a [u8]) -> io::Result<()>,
) -> io::Result<()> {
    while !b.is_empty() {
        let id = read_id(&mut b)?.0;
        let n = usize::try_from(read_size(&mut b)?.0).map_err(|_| bad("Invalid size"))?;
        let (data, rest) = b
            .split_at_checked(n)
            .ok_or_else(|| bad("Truncated MKV element"))?;
        visit(id, data)?;
        b = rest;
    }
    Ok(())
}
#[derive(Clone, PartialEq)]
struct Stamp {
    file: PathBuf,
    len: u64,
    modified: SystemTime,
}
impl Stamp {
    fn get(path: &Path) -> io::Result<Self> {
        let m = fs::symlink_metadata(path)?;
        if !m.is_file()
            || !path
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("mkv"))
        {
            return Err(bad("Choose a completed MKV file."));
        }
        Ok(Self {
            file: path.canonicalize()?,
            len: m.len(),
            modified: m.modified()?,
        })
    }
    fn verify(&self) -> io::Result<()> {
        if *self != Self::get(&self.file)? {
            return Err(bad(
                "Episode changed. Wait for the backup to finish and scan again.",
            ));
        }
        Ok(())
    }
}
// A BlockGroup stores the frame and its timing/dependency data separately.
// Preserve the child payloads. Rebuild the Block header after track/time remapping.
fn unpack_group(raw: &[u8]) -> io::Result<(&[u8], Vec<u8>, bool)> {
    let mut block = None;
    let mut extra = vec![];
    let mut key = true;
    let mut duration = false;
    fields(raw, |id, v| {
        match id {
            0xa1 => {
                if block.replace(v).is_some() {
                    return Err(bad("Duplicate Block in BlockGroup."));
                }
                return Ok(());
            }
            0xbf | ID_VOID => return Ok(()), // CRC no longer applies after rewriting
            0x9b => {
                if duration {
                    return Err(bad("Duplicate BlockDuration."));
                }
                uint(v)?;
                duration = true
            }
            0xfb => {
                uint(v)?;
                key = false
            }
            0x75a1 | 0x75a2 | 0xfa => (),
            _ => {
                return Err(bad(&format!(
                    "Unsupported BlockGroup field {id:x}. No output saved."
                )))
            }
        }
        extra.extend(el(id, v));
        Ok(())
    })?;
    Ok((
        block.ok_or_else(|| bad("Missing Block in BlockGroup."))?,
        extra,
        key,
    ))
}
// Matroska audio lacing. Parse every size before emitting anything, including
// the final size inferred from the bytes left in this block.
fn lace<'a>(
    flags: u8,
    mut bytes: &'a [u8],
    mut emit: impl FnMut(usize, &'a [u8]) -> io::Result<()>,
) -> io::Result<()> {
    let invalid = || bad("Invalid audio lace sizes.");
    let count = bytes.first().copied().ok_or_else(invalid)? as usize + 1;
    if count < 2 {
        return Err(invalid());
    }
    bytes = &bytes[1..];
    let mut lengths = [0usize; 256];
    let mut used = 0usize;
    for i in 0..count - 1 {
        let n = match flags & 6 {
            2 => {
                let mut len = 0;
                loop {
                    let (&x, rest) = bytes.split_first().ok_or_else(invalid)?;
                    bytes = rest;
                    len += x as usize;
                    if x != 255 {
                        break;
                    }
                }
                len
            }
            4 => {
                if !bytes.len().is_multiple_of(count) {
                    return Err(invalid());
                }
                bytes.len() / count
            }
            6 => {
                let (v, width) = read_size(&mut bytes)?;
                let len = if i == 0 {
                    v as i64
                } else {
                    lengths[i - 1] as i64 + v as i64 - ((1i64 << (7 * width - 1)) - 1)
                };
                usize::try_from(len).map_err(|_| invalid())?
            }
            _ => return Err(invalid()),
        };
        used = used
            .checked_add(n)
            .filter(|&n| n < bytes.len())
            .ok_or_else(invalid)?;
        if n == 0 {
            return Err(invalid());
        }
        lengths[i] = n;
    }
    lengths[count - 1] = bytes.len() - used;
    for (i, &len) in lengths[..count].iter().enumerate() {
        let (frame, rest) = bytes.split_at(len);
        emit(i, frame)?;
        bytes = rest;
    }
    Ok(())
}
pub struct Episode {
    durations: std::collections::BTreeMap<u64, u64>,
    source: Stamp,
    head: Vec<u8>,
    tracks: Vec<u8>,
    art: Vec<u8>,
    chapters: Vec<u8>,
    title: String,
    video: u64,
    audio: Option<u64>,
    truehd: Vec<u64>,
    kinds: std::collections::BTreeMap<u64, Kind>,
    pub duration: u64,
    data: u64,
    pub keys: Vec<u64>,
    pub suggestion: Option<(usize, usize)>,
    pub chapter_cuts: Vec<(usize, usize)>,
    pub note: String,
}
fn element(f: &mut File, end: u64) -> io::Result<(u32, u64, u64)> {
    let id = read_id(f)?.0;
    let n = read_size(f)?.0;
    let start = f.stream_position()?;
    let next = start
        .checked_add(n)
        .filter(|v| *v <= end)
        .ok_or_else(|| bad("Incomplete or streaming MKV. Choose a finished episode."))?;
    Ok((id, start, next))
}
fn bytes(f: &mut File, n: u64) -> io::Result<Vec<u8>> {
    if n > 64 << 20 {
        return Err(bad("MKV section exceeds 64 MiB."));
    }
    let mut b = vec![0; n as usize];
    f.read_exact(&mut b)?;
    Ok(b)
}
impl Episode {
    fn open(path: &Path, job: &Job) -> io::Result<Self> {
        let source = Stamp::get(path)?;
        let mut f = File::open(&source.file)?;
        let (id, a, b) = element(&mut f, source.len)?;
        if id != ID_EBML || b > 65536 {
            return Err(bad("Invalid MKV header."));
        }
        let head = bytes(&mut f, b - a)?;
        let (id, data, end) = element(&mut f, source.len)?;
        if id != ID_SEGMENT || end != source.len {
            return Err(bad("Choose a finished, single-segment MKV."));
        }
        let mut ep = Self {
            durations: Default::default(),
            source,
            head,
            tracks: vec![],
            art: vec![],
            chapters: vec![],
            title: String::new(),
            duration: 0,
            data,
            video: 0,
            audio: None,
            truehd: vec![],
            kinds: Default::default(),
            keys: vec![],
            suggestion: None,
            chapter_cuts: vec![],
            note: String::new(),
        };
        let mut pos = data;
        while pos < end {
            check(job)?;
            let (id, a, b) = element(&mut f, end)?;
            match id {
                ID_INFO => fields(&bytes(&mut f, b - a)?, |k, v| {
                    match k {
                        0x2ad7b1 if uint(v)? != TIMESTAMP_SCALE_NS => {
                            return Err(bad("Only millisecond MKVs are supported."))
                        }
                        0x4489 => {
                            ep.duration = match v.len() {
                                8 => f64::from_be_bytes(v.try_into().unwrap()) as u64,
                                4 => f32::from_be_bytes(v.try_into().unwrap()) as u64,
                                _ => 0,
                            }
                        }
                        0x7ba9 => ep.title = String::from_utf8_lossy(v).into_owned(),
                        0x3cb923 | 0x3eb923 => return Err(bad("Linked episodes are unsupported.")),
                        _ => (),
                    }
                    Ok(())
                })?,
                ID_TRACKS if ep.tracks.is_empty() => ep.tracks = bytes(&mut f, b - a)?,
                ART if ep.art.is_empty() => ep.art = bytes(&mut f, b - a)?,
                ID_CHAPTERS if ep.chapters.is_empty() => ep.chapters = bytes(&mut f, b - a)?,
                ID_CLUSTER | ID_VOID | ID_SEEKHEAD | ID_CUES | 0xbf | 0x1254c367 => {
                    f.seek(SeekFrom::Start(b))?;
                }
                _ => return Err(bad("Unsupported MKV section. Keep the original.")),
            }
            pos = b;
        }
        fields(&ep.tracks, |id, t| {
            if id != 0xae {
                return Ok(());
            }
            let mut duration = None;
            let mut hd = false;
            let (mut num, mut ty, mut ac) = (0, 0, false);
            fields(t, |k, v| {
                match k {
                    0xd7 => num = uint(v)?,
                    0x23e383 => duration = Some(uint(v)?),
                    0x83 => ty = uint(v)?,
                    0x86 => {
                        ac = v == b"A_AC3" || v == b"A_EAC3";
                        hd = v == b"A_TRUEHD";
                    }
                    0x6d80 | 0x23314f => {
                        return Err(bad("Compressed headers or scaled tracks are unsupported."))
                    }
                    _ => (),
                }
                Ok(())
            })?;
            if let Some(d) = duration {
                ep.durations.insert(num, d);
            }
            let kind = match ty {
                1 if ep.video == 0 => {
                    ep.video = num;
                    Kind::Video
                }
                2 => {
                    if hd {
                        ep.truehd.push(num)
                    }
                    if ac && ep.audio.is_none() {
                        ep.audio = Some(num)
                    }
                    Kind::Audio
                }
                17 => Kind::Subtitle,
                _ => return Err(bad("Only one video plus audio and subtitles is supported.")),
            };
            if !(1..=16382).contains(&num) || ep.kinds.insert(num, kind).is_some() {
                return Err(bad("Invalid track number."));
            }
            Ok(())
        })?;
        if ep.video == 0 || !(1000..=604_800_000).contains(&ep.duration) {
            return Err(bad("Missing video or invalid duration."));
        }
        Ok(ep)
    }
    // Read clusters in storage order. Video cuts follow decode order, even with reordered B frames.
    fn walk(
        &self,
        job: &Job,
        until: u64,
        stage: &str,
        mut visit: impl FnMut(u64, u64, u8, &[u8], Option<Vec<u8>>) -> io::Result<()>,
    ) -> io::Result<()> {
        self.source.verify()?;
        let mut file = File::open(&self.source.file)?;
        let mut pos = self.data;
        while pos < self.source.len {
            check(job)?;
            file.seek(SeekFrom::Start(pos))?;
            let (id, a, b) = element(&mut file, self.source.len)?;
            pos = b;
            if id != ID_CLUSTER {
                continue;
            }
            let cluster = bytes(&mut file, b - a)?;
            let mut base = None;
            fields(&cluster, |id, mut v| {
                match id {
                    ID_CLUSTER_TIME => {
                        let t = uint(v)?;
                        if t > self.duration + 30000 {
                            return Err(bad("Invalid cluster timestamp."));
                        }
                        base = Some(t);
                        job.status(stage, t as f32 / until as f32)
                    }
                    ID_SIMPLEBLOCK | ID_BLOCKGROUP => {
                        let mut group = None;
                        let mut key = false;
                        if id == ID_BLOCKGROUP {
                            let (block, extra, is_key) = unpack_group(v)?;
                            v = block;
                            group = Some(extra);
                            key = is_key;
                        }
                        let num = read_size(&mut v)?.0;
                        if v.len() < 4 || !self.kinds.contains_key(&num) {
                            return Err(bad("Invalid MKV block."));
                        }
                        let rel = i16::from_be_bytes([v[0], v[1]]);
                        let time = base
                            .ok_or_else(|| bad("Missing cluster time."))?
                            .checked_add_signed(rel as i64)
                            .ok_or_else(|| bad("Negative time."))?;
                        let flags = v[2];
                        if flags & 0x70 != 0 || group.is_some() && flags & 0x81 != 0 {
                            return Err(bad("Invalid Matroska block flags."));
                        }
                        let flags = flags | if key { 128 } else { 0 };
                        if flags & 6 == 0 {
                            visit(num, time, flags, &v[3..], group)?;
                        } else {
                            if group.is_some() || self.kinds[&num] != Kind::Audio {
                                return Err(bad("Unsupported grouped or non-audio lace."));
                            }
                            let step = *self
                                .durations
                                .get(&num)
                                .filter(|&&n| n > 0 && n <= 1_000_000_000)
                                .ok_or_else(|| bad("Laced audio needs a valid DefaultDuration."))?;
                            lace(flags, &v[3..], |i, data| {
                                let delta = (i as u64 * step + 500000) / 1000000;
                                visit(num, time + delta, flags & !6, data, None)
                            })?;
                        }
                    }
                    0xbf | 0xa7 | 0xab | ID_VOID => (),
                    _ => {
                        return Err(bad(&format!(
                            "Unsupported cluster field {id:x}. No output saved."
                        )))
                    }
                }
                Ok(())
            })?;
            if base.is_some_and(|v| v > until + 33000) {
                break;
            }
        }
        self.source.verify()
    }
    pub(super) fn set_keys(&mut self, keys: Vec<u64>) {
        self.keys = keys;
        self.chapter_cuts = chapters(self)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(start, end)| {
                let l = snap(&self.keys, start)?;
                let r = snap(&self.keys, end)?;
                (l < r).then_some((l, r))
            })
            .collect();
    }
    pub fn has_truehd(&self) -> bool {
        !self.truehd.is_empty()
    }
    pub fn estimate(&self, a: u64, b: u64) -> u64 {
        (self.source.len as f64 * ((b - a) as f64 / self.duration as f64)) as u64
    }
}
// One fingerprint every 128 ms. Haar detail energy in successive octave bands,
// compared with the preceding window to suppress constant gain and tonal bias.
#[derive(Default)]
struct Audio {
    decoder: filmcraft_ac3::Decoder,
    pcm: Vec<f32>,
    prev: Option<[f32; 9]>,
    codes: Vec<(u64, u32)>,
    next: Option<u64>,
}
impl Audio {
    fn push(&mut self, t: u64, packet: &[u8]) -> io::Result<()> {
        let d = self
            .decoder
            .decode(packet)
            .map_err(|_| bad("Cannot decode this Dolby Digital track."))?;
        if d.channels.is_empty() {
            return Ok(());
        }
        if d.header.sample_rate != 48000 {
            return Err(bad("Matching requires 48 kHz audio."));
        }
        let duration = d.header.samples() as u64 * 1000 / 48000;
        if self.next.is_some_and(|x| x.abs_diff(t) > 3) {
            return Err(bad("Discontinuous audio."));
        }
        self.next = Some(t + duration);
        for (i, x) in d.channels[0].iter().enumerate() {
            self.pcm.push(*x);
            if self.pcm.len() == 6144 {
                let mut e = [0f32; 9];
                let mut n = self.pcm.len();
                for power in &mut e {
                    n /= 2;
                    for j in 0..n {
                        let x = self.pcm[j * 2];
                        let y = self.pcm[j * 2 + 1];
                        *power += (x - y) * (x - y);
                        self.pcm[j] = (x + y) * 0.5
                    }
                    *power = (*power / n as f32 + 1e-12).log2();
                }
                let mut bits = 0;
                if let Some(prev) = self.prev {
                    if e.iter().any(|x| *x > -26.) {
                        bits = 1 << 31;
                        for j in 0..9 {
                            let diff = e[j] - prev[j];
                            if diff > 0.15 {
                                bits |= 1 << j
                            }
                            if diff < -0.15 {
                                bits |= 1 << (j + 9)
                            }
                            if j > 0 && e[j] > e[j - 1] {
                                bits |= 1 << (17 + j)
                            }
                        }
                    }
                }
                self.prev = Some(e);
                self.codes
                    .push(((t + (i as u64 + 1) / 48).saturating_sub(128), bits));
                self.pcm.clear();
                if self.codes.len() > 5000 {
                    return Err(bad("Too many audio frames."));
                }
            }
        }
        Ok(())
    }
}
fn matching(a: &[(u64, u32)], b: &[(u64, u32)], job: &Job) -> io::Result<Option<(u64, u64)>> {
    let mut best = (0usize, 0usize, 0usize);
    const WINDOW: usize = 32;
    for offset in -(b.len() as isize)..a.len() as isize {
        check(job)?;
        let i = offset.max(0) as usize;
        let j = (-offset).max(0) as usize;
        let n = (a.len() - i).min(b.len() - j);
        if n < 150 {
            continue;
        }
        let mut errors = [0; WINDOW];
        let (mut total, mut start, mut score) = (0, 0, 0);
        for k in 0..n {
            let x = a[i + k].1;
            let y = b[j + k].1;
            let error = if x == 0 || y == 0 {
                14
            } else {
                (x ^ y).count_ones() as usize
            };
            total = total - errors[k % WINDOW] + error;
            errors[k % WINDOW] = error;
            if k + 1 < WINDOW {
                continue;
            }
            if total > WINDOW * 5 {
                start = k + 2 - WINDOW;
                score = 0;
                continue;
            }
            score += WINDOW * 7 - total;
            let length = k + 1 - start;
            if length >= 150 && score > best.0 {
                best = (score, i + start, i + k)
            }
        }
    }
    let (_, s, e) = best;
    if e == 0 || e - s > 1450 || e + 2 >= a.len() {
        return Ok(None);
    }
    let changes = a[s..=e]
        .windows(2)
        .filter(|w| (w[0].1 ^ w[1].1).count_ones() > 4)
        .count();
    if changes < (e - s) / 4 {
        return Ok(None);
    }
    Ok(Some((a[s].0 + 3000, a[e].0.saturating_sub(2872))))
}
// Compare changes in encoded picture complexity in presentation order.
// Six-frame sums soften the repeating I/P/B cadence. A rolling sum lets
// the second sequence drift by individual frames after short edits.
#[derive(Default)]
struct Fingerprint {
    codes: Vec<(u64, u32)>,
    video: Vec<(u64, u32)>,
}
const STRIDE: usize = 6;
const BINS: usize = 24;
const BLOCK: usize = STRIDE * BINS;
fn complexity(frames: &[(u64, u32)]) -> Vec<f64> {
    frames
        .windows(STRIDE)
        .map(|w| w.iter().map(|p| p.1 as f64).sum::<f64>().max(1.).ln())
        .collect()
}
fn pattern(v: &[f64]) -> Option<[f64; BINS]> {
    let mut values = std::array::from_fn(|i| v[i * STRIDE]);
    let mean = values.iter().sum::<f64>() / BINS as f64;
    for x in &mut values {
        *x -= mean;
    }
    let norm = values.iter().map(|x| x * x).sum::<f64>().sqrt();
    if norm < 0.5 {
        return None;
    }
    for x in &mut values {
        *x /= norm;
    }
    Some(values)
}
fn correlation(a: &[f64; BINS], b: &[f64; BINS]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}
fn shared_video(a: &[(u64, u32)], b: &[(u64, u32)]) -> bool {
    let (a, b) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let blocks = a.len() / BLOCK;
    if !(4..=100).contains(&blocks) || b.len() - a.len() > a.len() / 7 {
        return false;
    }
    let (x, y) = (complexity(a), complexity(b));
    // An edit near a block boundary can spoil two adjacent comparisons.
    // Retry shifted grids independently. Never add votes across overlapping grids.
    [0, BLOCK / 3, 2 * BLOCK / 3]
        .into_iter()
        .any(|phase| aligned_video(&x, &y, a.len(), b.len(), phase))
}
fn aligned_video(x: &[f64], y: &[f64], short: usize, long: usize, phase: usize) -> bool {
    let blocks = (short - phase) / BLOCK;
    if blocks < 4 {
        return false;
    }
    let mut strong = 0;
    // Additional searches increase the chance of coincidental matches.
    // Require at least two distinct windows to agree on the frame offset.
    let mut offsets = Vec::<isize>::new();
    let mut consistent = phase == 0;
    let mut early = false;
    let mut late = false;
    let mut next = 0;
    for k in 0..blocks {
        let start = phase + k * BLOCK;
        let Some(query) = pattern(&x[start..]) else {
            continue;
        };
        let center = start * long / short;
        let from = center.saturating_sub(BLOCK).max(next);
        let until = (center + BLOCK).min(long - BLOCK);
        let mut best = (0., 0);
        let mut scores = Vec::new();
        for j in from..=until {
            if let Some(target) = pattern(&y[j..]) {
                let score = correlation(&query, &target);
                scores.push((score, j));
                if score > best.0 {
                    best = (score, j)
                }
            }
        }
        // Repeated static or periodic patterns lack a distinct alignment.
        if best.0 >= 0.82
            && !scores
                .iter()
                .any(|&(s, j)| j.abs_diff(best.1) > 18 && s > best.0 - 0.045)
        {
            let offset = best.1 as isize - start as isize;
            consistent |= offsets.iter().any(|o| o.abs_diff(offset) <= 4);
            offsets.push(offset);
            strong += 1;
            early |= k * 4 < blocks;
            late |= (k + 1) * 4 > blocks * 3;
            next = best.1 + BLOCK / 2;
        }
    }
    consistent && early && late && strong >= 4 && strong * 4 >= blocks
}

fn scan(ep: &Episode, job: &Job, stage: &str) -> io::Result<(Vec<u64>, Fingerprint)> {
    let mut audio = Audio::default();
    let mut video = Vec::new();
    let mut keys = vec![];
    let mut supported = true;
    ep.walk(
        job,
        LIMIT.min(ep.duration),
        stage,
        |n, t, flags, data, _group| {
            if n == ep.video && t < LIMIT && video.len() < 80000 {
                video.push((t, data.len() as u32));
            }
            if n == ep.video && flags & 128 != 0 && t < ep.duration && t < LIMIT + 15000 {
                keys.push(t)
            }
            if Some(n) == ep.audio
                && t < LIMIT
                && supported
                && (flags & 6 != 0 || audio.push(t, data).is_err())
            {
                supported = false;
                audio = Audio::default()
            }
            Ok(())
        },
    )?;
    if keys.windows(2).any(|w| w[1] <= w[0]) || keys.len() < 2 {
        return Err(bad("No usable sequence of video keyframes."));
    }
    video.sort_unstable_by_key(|p| p.0);
    Ok((
        keys,
        Fingerprint {
            codes: audio.codes,
            video,
        },
    ))
}
#[derive(Clone, Copy, Default)]
struct Chapter {
    start: u64,
    end: u64,
    named: bool,
    other: bool,
}
fn chapter_spans(data: &[u8]) -> io::Result<Vec<Chapter>> {
    let mut spans = vec![];
    fields(data, |id, edition| {
        if id != 0x45b9 {
            return Ok(());
        }
        let mut previous: Option<Chapter> = None;
        fields(edition, |k, atom| {
            if k != 0xb6 {
                return Ok(());
            }
            let mut current = Chapter::default();
            let mut valid = false;
            fields(atom, |key, v| {
                match key {
                    0x91 => {
                        current.start = uint(v)? / TIMESTAMP_SCALE_NS;
                        valid = true;
                    }
                    0x92 => current.end = uint(v)? / TIMESTAMP_SCALE_NS,
                    0x80 => fields(v, |tag, value| {
                        if tag == 0x85 && value.len() <= 128 {
                            let name = String::from_utf8_lossy(value)
                                .trim_matches(char::from(0))
                                .trim()
                                .to_lowercase();
                            current.named |= matches!(
                                name.as_str(),
                                "intro"
                                    | "opening"
                                    | "opening credits"
                                    | "opening titles"
                                    | "opening sequence"
                                    | "main title"
                                    | "main titles"
                                    | "title sequence"
                                    | "theme song"
                                    | "vignett"
                                    | "åpningssekvens"
                                    | "vorspann"
                                    | "générique"
                                    | "cabecera"
                                    | "sigla"
                                    | "オープニング"
                            );
                            current.other |= matches!(
                                name.as_str(),
                                "previously"
                                    | "recap"
                                    | "cold open"
                                    | "teaser"
                                    | "prologue"
                                    | "logo"
                                    | "end credits"
                            ) || name.starts_with("previously on");
                        }
                        Ok(())
                    })?,
                    _ => (),
                }
                Ok(())
            })?;
            if !valid {
                return Ok(());
            }
            if let Some(mut last) = previous.take() {
                if last.end == 0 {
                    last.end = current.start;
                }
                if last.end <= current.start
                    && last.end <= LIMIT
                    && (5000..=240000).contains(&last.end.saturating_sub(last.start))
                {
                    if spans.len() >= 64 {
                        return Err(bad("Too many overlapping chapters."));
                    }
                    spans.push(last);
                }
            }
            previous = Some(current);
            Ok(())
        })?;
        if let Some(last) = previous {
            if last.named
                && last.end <= LIMIT
                && (5000..=240000).contains(&last.end.saturating_sub(last.start))
            {
                if spans.len() >= 64 {
                    return Err(bad("Too many overlapping chapters."));
                }
                spans.push(last);
            }
        }
        Ok(())
    })?;
    Ok(spans)
}
fn chapters(ep: &Episode) -> io::Result<Vec<(u64, u64)>> {
    Ok(chapter_spans(&ep.chapters)?
        .into_iter()
        .filter(|c| !c.other && (c.named || (19000..=185000).contains(&(c.end - c.start))))
        .map(|c| (c.start, c.end))
        .collect())
}
// Compression varies by source. Compare each keyframe with this video's
// median, never with a fixed byte count. Small frames are only transition hints.
fn transitions(keys: &[u64], video: &[(u64, u32)]) -> Vec<usize> {
    let sizes: Vec<_> = keys
        .iter()
        .enumerate()
        .filter_map(|(i, t)| {
            let j = video.binary_search_by_key(t, |p| p.0).ok()?;
            Some((i, video[j].1))
        })
        .collect();
    if sizes.len() < 12 {
        return vec![];
    }
    let mut sorted: Vec<_> = sizes.iter().map(|p| p.1).collect();
    let mid = sorted.len() / 2;
    let median = *sorted.select_nth_unstable(mid).1;
    sizes
        .into_iter()
        .filter_map(|(i, n)| (n < median / 10).then_some(i))
        .collect()
}
fn single_opening(
    keys: &[u64],
    video: &[(u64, u32)],
    spans: &[Chapter],
) -> Option<(usize, usize, &'static str)> {
    let mut named = spans.iter().filter(|c| c.named && !c.other);
    if let Some(c) = named.next() {
        if named.next().is_some() {
            return None;
        }
        return Some((
            snap(keys, c.start)?,
            snap(keys, c.end)?,
            "Opening chapter identified by its title.",
        ));
    }
    let changes = transitions(keys, video);
    let near = |t: u64| changes.iter().any(|&i| keys[i].abs_diff(t) <= 500);
    let mut candidates = vec![];
    for c in spans.iter().filter(|c| !c.other) {
        let (Some(l), Some(r)) = (snap(keys, c.start), snap(keys, c.end)) else {
            continue;
        };
        let duration = c.end - c.start;
        if !(15000..=185000).contains(&duration) {
            continue;
        }
        let lead = (1500..=20000).contains(&c.start);
        if (near(c.start) && near(c.end))
            || (lead && (near(c.start) || near(c.end)) && (30000..=150000).contains(&duration))
        {
            candidates.push((
                l,
                r,
                "Possible intro from chapter timing and video transitions.",
            ));
        }
    }
    if spans.is_empty() {
        // Without chapters, group successive fades before considering a range.
        let mut edges = vec![];
        let mut last = None;
        for i in changes {
            if last.is_none_or(|t| keys[i] > t + 4000) {
                edges.push(i);
            }
            last = Some(keys[i]);
        }
        for pair in edges.windows(2) {
            let (l, r) = (pair[0], pair[1]);
            if (30000..=150000).contains(&(keys[r] - keys[l])) {
                candidates.push((l, r, "Possible intro from video transitions only."));
            }
        }
    }
    (candidates.len() == 1).then(|| candidates[0])
}
fn snap(keys: &[u64], target: u64) -> Option<usize> {
    let i = keys.partition_point(|t| *t < target);
    [i.saturating_sub(1), i]
        .into_iter()
        .filter(|&j| j < keys.len() && keys[j].abs_diff(target) <= 250)
        .min_by_key(|&j| keys[j].abs_diff(target))
}
// Allow edits within the music. Compare short sections independently with
// up to three seconds of offset, requiring evidence near both ends.
fn shared_music(a: &[(u64, u32)], b: &[(u64, u32)]) -> bool {
    // A longer credit sequence can insert bars in the middle. Center each
    // search on its proportional position in the longer recording.
    let (a, b) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let len = a.len();
    if len < 148 || b.len() - len > (len / 10).min(63) {
        return false;
    }
    let windows = (len / 75).clamp(4, 16);
    let mut strong = 0;
    for w in 0..windows {
        let lo = w * len / windows;
        let hi = (w + 1) * len / windows;
        let shift = ((lo + hi) * (b.len() - len) / (2 * len)) as isize;
        let matched = (shift - 24..=shift + 24).any(|offset| {
            let (mut errors, mut count, mut changes) = (0, 0, 0);
            for (i, &(_, x)) in a[lo..hi].iter().enumerate() {
                let Some(&(_, y)) = b.get((lo as isize + i as isize + offset) as usize) else {
                    continue;
                };
                if x == 0 || y == 0 {
                    continue;
                }
                count += 1;
                errors += (x ^ y).count_ones();
                if i > 0 && (x ^ a[lo + i - 1].1).count_ones() > 4 {
                    changes += 1
                }
            }
            count * 4 >= (hi - lo) as u32 * 3 && changes * 4 >= count && errors * 10 <= count * 69
        });
        if matched {
            strong += 1
        } else if w == 0 || w + 1 == windows {
            return false;
        }
    }
    strong * 4 >= windows * 3
}
fn within(codes: &[(u64, u32)], start: u64, end: u64) -> &[(u64, u32)] {
    &codes[codes.partition_point(|p| p.0 < start)..codes.partition_point(|p| p.0 < end)]
}
#[derive(Clone, Copy, Debug, PartialEq)]
enum Evidence {
    Music,
    Video,
    Both,
}
fn shared_chapter(
    job: &Job,
    ep: &Episode,
    reference: &Episode,
    a: &Fingerprint,
    b: &Fingerprint,
) -> io::Result<Option<(usize, usize, Evidence)>> {
    let spans = chapters(reference)?;
    let mut found = None;
    for (start, end) in chapters(ep)? {
        let (Some(l), Some(r)) = (snap(&ep.keys, start), snap(&ep.keys, end)) else {
            continue;
        };
        for &(s, e) in &spans {
            check(job)?;
            if (e - s).abs_diff(end - start) > 8000 {
                continue;
            }
            let music = shared_music(within(&a.codes, start, end), within(&b.codes, s, e));
            let video = shared_video(within(&a.video, start, end), within(&b.video, s, e));
            let evidence = match (music, video) {
                (true, true) => Evidence::Both,
                (true, false) => Evidence::Music,
                (false, true) => Evidence::Video,
                _ => continue,
            };
            if found.is_some() {
                return Ok(None);
            }
            found = Some((l, r, evidence));
        }
    }
    Ok(found)
}

fn compare(
    job: &Job,
    ep: &mut Episode,
    reference: &Episode,
    a: &Fingerprint,
    b: &Fingerprint,
) -> io::Result<()> {
    job.status("Comparing video patterns, chapter timing and music", 0.5);
    ep.note = if (!a.codes.is_empty() && a.codes == b.codes)
        || (!a.video.is_empty() && a.video == b.video)
    {
        "Both opening scans are identical. Compare a different episode or set the range manually."
            .into()
    } else if let Some((l, r, signal)) = shared_chapter(job, ep, reference, a, b)? {
        ep.suggestion = Some((l, r));
        let why = match signal {
            Evidence::Both => "Video and music match",
            Evidence::Music => "Music matches",
            Evidence::Video => "Video patterns match without a confirmed music match",
        };
        format!("{why} across a shared chapter. Preview the join before saving.")
    } else if a.codes.is_empty() || b.codes.is_empty() {
        "No matching video chapter. Continuous 48 kHz Dolby Digital audio was unavailable for comparison.".into()
    } else if let Some((start, end)) = matching(&a.codes, &b.codes, job)? {
        let left = ep.keys.iter().position(|&t| t >= start);
        let right = ep.keys.iter().rposition(|&t| t <= end);
        if let (Some(l), Some(r)) = (left, right) {
            if l < r {
                ep.suggestion = Some((l, r));
            }
        }
        "Possible shared music. Check for recaps, logos and dialogue before saving.".into()
    } else {
        "No clear match in the first ten minutes. Set the range manually.".into()
    };
    Ok(())
}
pub fn detect(job: &Job, path: &Path, other: Option<&Path>) -> io::Result<Episode> {
    let mut ep = Episode::open(path, job)?;
    let (keys, a) = scan(&ep, job, "Reading episode video and audio")?;
    ep.set_keys(keys);

    if let Some(other) = other {
        let reference = Episode::open(other, job)?;
        if reference.source.file == ep.source.file {
            return Err(bad("Choose two different episodes."));
        }
        let (_, b) = scan(&reference, job, "Reading comparison episode")?;
        compare(job, &mut ep, &reference, &a, &b)?;
    } else if let Some((l, r, reason)) =
        single_opening(&ep.keys, &a.video, &chapter_spans(&ep.chapters)?)
    {
        ep.suggestion = Some((l, r));
        ep.note = format!(
            "{reason} Single episode only. Check the range and preview the join before saving."
        );
    } else {
        ep.note="No unique opening found. Choose a chapter, adjust the cut or add a comparison episode.".into();
    }
    ep.source.verify()?;
    Ok(ep)
}
#[derive(Clone, Copy)]
struct Cut {
    from: u64,
    start: u64,
    end: u64,
    to: u64,
}
impl Cut {
    fn remap(self, t: u64) -> u64 {
        t.saturating_sub(self.from)
            .saturating_sub(t.clamp(self.start, self.end) - self.start)
    }
    fn chapters(self, data: &[u8]) -> io::Result<Vec<u8>> {
        let mut result = vec![];
        fields(data, |id, v| {
            if id == 0xbf {
                return Ok(());
            }
            if id != 0x45b9 {
                return Err(bad("Unsupported chapter structure."));
            }
            let mut edition = vec![];
            let mut any = false;
            fields(v, |id, atom| {
                match id {
                    0xbf => (),
                    0x45dd if uint(atom)? != 0 => {
                        return Err(bad("Ordered chapters cannot be cut."))
                    }
                    0xb6 => {
                        let mut body = vec![];
                        let mut keep = false;
                        fields(atom, |k, v| {
                            match k {
                                0xbf => (),
                                0xb6 | 0x6e67 | 0x6ebc => {
                                    return Err(bad("Nested or linked chapters cannot be cut."))
                                }
                                0x91 | 0x92 => {
                                    let t = uint(v)? / TIMESTAMP_SCALE_NS;
                                    if k == 0x91 {
                                        keep = t >= self.from
                                            && t < self.to
                                            && !(self.start..self.end).contains(&t)
                                    }
                                    body.extend(el_uint(
                                        k,
                                        self.remap(t.min(self.to)) * TIMESTAMP_SCALE_NS,
                                    ))
                                }
                                _ => body.extend(el(k, v)),
                            }
                            Ok(())
                        })?;
                        if keep {
                            any = true;
                            edition.extend(el(id, &body))
                        }
                    }
                    _ => edition.extend(el(id, atom)),
                }
                Ok(())
            })?;
            if any {
                result.extend(el(id, &edition))
            }
            Ok(())
        })?;
        Ok(result)
    }
}
impl Episode {
    fn writer<'a>(
        &self,
        mut w: BufWriter<&'a mut File>,
        duration: u64,
        title: &str,
        chapters: &[u8],
        tracks: &[u8],
    ) -> io::Result<MkvWriter<BufWriter<&'a mut File>>> {
        w.write_all(&el(ID_EBML, &self.head))?;
        w.write_all(&id_bytes(ID_SEGMENT))?;
        w.write_all(&[0; 8])?;
        let segment_start = w.stream_position()?;
        w.write_all(&void(SEEKHEAD_RESERVE))?;
        let mut positions = vec![(ID_INFO, SEEKHEAD_RESERVE as u64)];
        let mut info = el_uint(0x2ad7b1, TIMESTAMP_SCALE_NS);
        info.extend(el_str(0x4d80, crate::rip::APP_NAME));
        info.extend(el_str(0x5741, crate::rip::APP_NAME));
        if !title.is_empty() {
            info.extend(el_str(0x7ba9, title))
        }
        info.extend(el_float(0x4489, 0.));
        w.write_all(&el(ID_INFO, &info))?;
        let duration_at = w.stream_position()? - 8;

        for (id, v) in [
            (ID_TRACKS, tracks),
            (ART, &self.art),
            (ID_CHAPTERS, chapters),
        ] {
            if !v.is_empty() {
                positions.push((id, w.stream_position()? - segment_start));
                w.write_all(&el(id, v))?
            }
        }
        Ok(MkvWriter {
            w,
            segment_start,
            duration_at,
            positions,
            blocks: vec![],
            payload: vec![],
            cluster_min: 0,
            cluster_max: 0,
            cues: vec![],
            last_cue: vec![],
            has_video: true,
            cue_track: self.video,
            end_ms: duration as i64,
            summary: Default::default(),
        })
    }
}
fn hash(h: &mut Sha256, n: u64, t: u64, flags: u8, d: &[u8], group: Option<&[u8]>) {
    if let Some(extra) = group {
        h.update([1]);
        h.update((extra.len() as u64).to_be_bytes());
        h.update(extra);
    } else {
        h.update([0]);
    }
    h.update(n.to_be_bytes());
    h.update(t.to_be_bytes());
    h.update([flags]);
    h.update((d.len() as u64).to_be_bytes());
    h.update(d);
}
#[derive(Clone, Copy, PartialEq)]
pub enum Export {
    Episode,
    Preview,
    Intro,
}
struct Piece<'a> {
    cut: Cut,
    offset: u64,
    remap: Option<&'a std::collections::BTreeMap<u64, u64>>,
    headers: Option<&'a [u8]>,
    stage: &'a str,
    uncut: bool,
}
fn edit_group(extra: &mut Vec<u8>, kind: Kind, t: u64, cut: &Cut, uncut: bool) -> io::Result<()> {
    let Cut {
        from,
        start,
        end,
        to,
    } = *cut;
    let limit = if t < start { start } else { to };
    let mut adjusted = vec![];
    fields(extra, |id, v| {
        if id == 0x9b && kind == Kind::Subtitle {
            adjusted.extend(el_uint(id, uint(v)?.min(limit.saturating_sub(t))));
        } else {
            if id == 0xfb {
                let shift = 64 - v.len() * 8;
                let delta = ((uint(v)? << shift) as i64) >> shift;
                if !uncut
                    && delta != 0
                    && !t.checked_add_signed(delta).is_some_and(|target| {
                        target >= from
                            && target < to
                            && (target < start) == (t < start)
                            && (target >= end) == (t >= end)
                    })
                {
                    return Err(bad(
                        "A block depends on a frame outside the cut. Choose another keyframe.",
                    ));
                }
            }
            adjusted.extend(el(id, v));
        }
        Ok(())
    })?;
    *extra = adjusted;
    Ok(())
}
fn append<W: Write + Seek>(
    job: &Job,
    ep: &Episode,
    writer: &mut MkvWriter<W>,
    expected: &mut Sha256,
    piece: Piece<'_>,
) -> io::Result<()> {
    let Piece {
        cut,
        offset,
        remap,
        headers,
        stage,
        uncut,
    } = piece;
    let Cut {
        from,
        start,
        end,
        to,
    } = cut;
    let mut started = false;
    let mut video = false;
    let mut resumed = false;
    let mut prefix = false;
    // TrueHD minor access units need decoder state from a preceding major sync.
    // Wait for the first major sync independently on each side of the splice.
    let mut synced = std::collections::BTreeSet::new();
    ep.walk(job, to, stage, |n, t, flags, d, mut group| {
        if remap.is_some_and(|map| !map.contains_key(&n)) {
            return Ok(());
        }
        let kind = ep.kinds[&n];
        let keep = if uncut {
            true
        } else if n == ep.video {
            if flags & 128 != 0 {
                if t == start {
                    video = false
                }
                if t == end {
                    video = true;
                    resumed = true
                }
                if t == from && t < start || from == 0 && !prefix && t < start {
                    video = true;
                    prefix = true
                }
                if t >= to {
                    video = false
                }
            }
            video && (if resumed { t >= end } else { t >= from })
        } else {
            t >= from && t < to && !(start..end).contains(&t)
        };
        if keep && ep.truehd.contains(&n) {
            let side = (n, t >= end);
            if !synced.contains(&side) {
                if d.get(4..8) != Some(&[0xf8, 0x72, 0x6f, 0xba]) {
                    if t.saturating_sub(if t >= end { end } else { from }) > 250 {
                        return Err(bad("TrueHD synchronization point missing near cut."));
                    }
                    return Ok(());
                }
                synced.insert(side);
            }
        }
        if keep {
            if kind == Kind::Video && !started {
                if flags & 128 == 0 {
                    return Err(bad("Episode does not start at a video keyframe."));
                }
                if let Some(config) = headers {
                    season::check_headers(d, config)?;
                }
                started = true;
            }
            let time = offset + cut.remap(t);
            let n = if let Some(map) = remap {
                *map.get(&n).ok_or_else(|| bad("Track mapping missing."))?
            } else {
                n
            };
            writer.write_frame(
                n,
                kind,
                (time * TIMESTAMP_SCALE_NS) as i64,
                0,
                flags & 128 != 0,
                d,
            )?;
            if let Some(extra) = &mut group {
                edit_group(extra, kind, t, &cut, uncut)?;
            }
            hash(expected, n, time, flags, d, group.as_deref());
            let written = writer
                .blocks
                .last_mut()
                .ok_or_else(|| bad("Block was not queued."))?;
            written.flags = flags;
            written.group = group;
        }
        Ok(())
    })?;
    if ep
        .truehd
        .iter()
        .any(|n| remap.is_none_or(|m| m.contains_key(n)) && !synced.contains(&(*n, true)))
    {
        return Err(bad("Missing TrueHD restart after cut."));
    }
    if !started || (!uncut && (!resumed || (!prefix && start > from && start != ep.keys[0]))) {
        return Err(bad("Missing cut keyframe."));
    }
    Ok(())
}
fn selected_header(
    ep: &Episode,
    map: Option<&std::collections::BTreeMap<u64, u64>>,
) -> io::Result<Vec<u8>> {
    let Some(map) = map.filter(|m| m.len() != ep.kinds.len()) else {
        return Ok(ep.tracks.clone());
    };
    let mut header = Vec::new();
    fields(&ep.tracks, |id, data| {
        if id == 0xbf {
            return Ok(());
        }
        if id == 0xae {
            let mut n = 0;
            fields(data, |key, v| {
                if key == 0xd7 {
                    n = uint(v)?
                }
                Ok(())
            })?;
            if !map.contains_key(&n) {
                return Ok(());
            }
        }
        header.extend(el(id, data));
        Ok(())
    })?;
    Ok(header)
}
pub fn save(
    job: &Job,
    ep: &Episode,
    left: usize,
    right: usize,
    path: &Path,
    mode: Export,
) -> io::Result<u64> {
    save_filtered(job, ep, left, right, path, mode, None)
}
pub fn save_filtered(
    job: &Job,
    ep: &Episode,
    left: usize,
    right: usize,
    path: &Path,
    mode: Export,
    remap: Option<&std::collections::BTreeMap<u64, u64>>,
) -> io::Result<u64> {
    check(job)?;
    ep.source.verify()?;
    if left >= right
        || right >= ep.keys.len()
        || path.try_exists()?
        || !path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("mkv"))
    {
        return Err(bad("Choose a valid range and a new MKV filename."));
    }
    let preview = mode == Export::Preview;
    let start = ep.keys[left];
    let end = ep.keys[right];
    if preview && end + 8000 > *ep.keys.last().unwrap() && ep.duration > end + 30000 {
        return Err(bad("Choose an earlier resume point for a short preview."));
    }
    let from = if preview {
        ep.keys
            .iter()
            .copied()
            .take_while(|&k| k <= start.saturating_sub(8000))
            .last()
            .unwrap_or(0)
    } else {
        0
    };
    let to = if preview {
        ep.keys
            .iter()
            .copied()
            .find(|&k| k >= end + 8000)
            .unwrap_or(ep.duration)
    } else {
        ep.duration
    };
    if end >= to || start >= end || to > ep.duration {
        return Err(bad("Invalid cut."));
    }
    // A standalone intro is one continuous range with no gap at the front.
    let (from, start, end, to) = if mode == Export::Intro {
        (start, start, start, end)
    } else {
        (from, start, end, to)
    };
    let cut = Cut {
        from,
        start,
        end,
        to,
    };
    let mut file = tempfile::Builder::new().suffix(".mkv").tempfile_in(
        path.parent()
            .ok_or_else(|| bad("Choose a destination folder."))?,
    )?;
    let tracks = selected_header(ep, remap)?;
    let mut writer = ep.writer(
        BufWriter::new(file.as_file_mut()),
        cut.remap(to),
        &ep.title,
        &cut.chapters(&ep.chapters)?,
        &tracks,
    )?;
    let mut expected = Sha256::new();
    append(
        job,
        ep,
        &mut writer,
        &mut expected,
        Piece {
            cut,
            offset: 0,
            remap,
            headers: None,
            stage: "Copying original tracks",
            uncut: false,
        },
    )?;
    let (out, summary) = writer.finish()?;
    drop(out);
    file.as_file().sync_all()?;
    let saved = Episode::open(file.path(), job)?;
    if saved.duration != cut.remap(to)
        || saved.tracks != tracks
        || saved.art != ep.art
        || saved.chapters != cut.chapters(&ep.chapters)?
        || summary.blocks == 0
    {
        return Err(bad("Output metadata verification failed."));
    }
    let mut actual = Sha256::new();
    saved.walk(
        job,
        saved.duration,
        "Verifying every retained packet",
        |n, t, flags, d, group| {
            hash(&mut actual, n, t, flags, d, group.as_deref());
            Ok(())
        },
    )?;
    if expected.finalize() != actual.finalize() {
        return Err(bad("Output packet verification failed."));
    }
    ep.source.verify()?;
    check(job)?;
    file.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(summary.bytes)
}
#[test]
fn grouped_block_metadata_and_invalid_inputs() {
    let block = el(0xa1, &[129, 0, 0, 0, 1]);
    let duration = el_uint(0x9b, 1500);
    let reference = el(0xfb, &[0xff]);
    let group = [duration.clone(), block.clone(), reference.clone()].concat();
    let (bytes, side, key) = unpack_group(&group).unwrap();
    assert_eq!(bytes, &[129, 0, 0, 0, 1]);
    assert!(!key);
    assert_eq!(side, [duration.clone(), reference].concat());
    assert!(unpack_group(&duration).is_err());
    assert!(unpack_group(&[block.clone(), block.clone()].concat()).is_err());
    assert!(unpack_group(&[block, duration.clone(), duration].concat()).is_err());
}

#[test]
fn audio_laces_validate_before_emitting() {
    for (mode, raw) in [
        (2, &[2, 2, 1, 1, 2, 3, 4][..]),
        (4, &[1, 1, 2, 3, 4]),
        (6, &[2, 130, 190, 1, 2, 3, 4]),
    ] {
        let mut out = vec![];
        lace(mode, raw, |_, b| {
            out.push(b);
            Ok(())
        })
        .unwrap();
        assert_eq!(out[0], &[1, 2]);
        assert_eq!(out.concat(), &[1, 2, 3, 4]);
        assert_eq!(out.len(), if mode == 4 { 2 } else { 3 });
    }
    for (mode, raw) in [
        (2, &[1, 255][..]),
        (4, &[1, 1, 2, 3]),
        (6, &[2, 130, 129, 1, 2, 3, 4]),
    ] {
        assert!(lace(mode, raw, |_, _| panic!("invalid lace")).is_err());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn single_episode_named_opening_after_cold_open() {
        let atom = |t: u64, label: &str| {
            el(
                0xb6,
                &[
                    el_uint(0x91, t * TIMESTAMP_SCALE_NS),
                    el(0x80, &el(0x85, label.as_bytes())),
                ]
                .concat(),
            )
        };
        let data = el(
            0x45b9,
            &[
                atom(0, "Previously on"),
                atom(92000, "Cold open"),
                atom(201000, "Opening Credits"),
                atom(213000, "Act I"),
            ]
            .concat(),
        );
        let spans = chapter_spans(&data).unwrap();
        let keys = [0, 92000, 201000, 213000];
        assert_eq!(
            single_opening(&keys, &[], &spans).map(|(l, r, _)| (l, r)),
            Some((2, 3))
        );
        assert!(single_opening(&keys, &[], &[spans[2], spans[2]]).is_none());
    }
    #[test]
    fn single_episode_uses_transitions_and_declines_ambiguous_ranges() {
        let keys: Vec<_> = (0..=300).map(|i| i * 1000).collect();
        let mut video: Vec<_> = keys.iter().map(|&k| (k, 50000)).collect();
        assert!(single_opening(&keys, &video, &[]).is_none());
        for i in [0, 7, 92] {
            video[i].1 = 600;
        }
        let pick =
            |frames: &[(u64, u32)]| single_opening(&keys, frames, &[]).map(|(l, r, _)| (l, r));
        assert_eq!(pick(&video), Some((7, 92)));
        video[170].1 = 600;
        assert_eq!(pick(&video), None);
        let recap = Chapter {
            start: 7000,
            end: 92000,
            other: true,
            ..Default::default()
        };
        assert!(single_opening(&keys, &video, &[recap]).is_none());
    }
    #[test]
    fn shifted_grid_recovers_edits_across_block_boundaries() {
        let make = |mut seed: u32| {
            (0..BLOCK * 12)
                .map(|i| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    (i as u64 * 42, 1000 + (seed >> 14))
                })
                .collect::<Vec<_>>()
        };
        let a = make(125);
        let mut b = make(73);
        for k in [0, 3, 6, 9] {
            let i = k * BLOCK + BLOCK / 3;
            b[i..i + BLOCK].copy_from_slice(&a[i..i + BLOCK]);
        }
        assert!(!aligned_video(
            &complexity(&a),
            &complexity(&b),
            a.len(),
            b.len(),
            0
        ));
        assert!(shared_video(&a, &b));
    }
    #[test]
    fn video_recognizes_edits_but_rejects_unrelated_or_periodic_frames() {
        let generate = |mut seed: u32| -> Vec<_> {
            (0..1800)
                .map(|i| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    (i * 42, 1000 + (seed >> 14))
                })
                .collect()
        };
        let source = generate(5);
        let other = generate(77);
        let mut edited = source.clone();
        edited.splice(600..900, other[..363].iter().copied());
        for (i, entry) in edited.iter_mut().enumerate() {
            *entry = (i as u64 * 42, entry.1 * 2);
        }
        assert!(shared_video(&source, &edited));
        assert!(!shared_video(&source, &other));
        let periodic: Vec<_> = (0..1800)
            .map(|i| (i * 42, if i % 24 == 0 { 400000 } else { 1000 }))
            .collect();
        assert!(!shared_video(&periodic, &periodic));
        assert!(!shared_video(&[(0, 1500); 800], &[(0, 1500); 800]));
        assert!(!shared_video(&source[..360], &edited[..360]));
    }
    #[test]
    fn silence_and_steady_signals_do_not_match() {
        for x in [0, 0x8ff1aaff] {
            let a = vec![(0, x); 300];
            assert!(matching(&a, &a, &Job::default()).unwrap().is_none())
        }
    }
    #[test]
    fn matches_music_at_a_different_offset() {
        let mut state = 17u32;
        let mut codes = |n: usize| {
            (0..n)
                .map(|i| {
                    state ^= state << 13;
                    state ^= state >> 17;
                    state ^= state << 5;
                    (i as u64 * 128, state | 1 << 31)
                })
                .collect::<Vec<_>>()
        };
        let a = codes(650);
        let mut b = codes(800);
        for i in 0..390 {
            b[200 + i].1 = a[100 + i].1 ^ 0x40;
        }
        let (start, end) = matching(&a, &b, &Job::default()).unwrap().unwrap();
        assert!((12800..17000).contains(&start) && (58000..=62720).contains(&end));
        assert!(matching(&a, &a, &Job::default()).unwrap().is_none());
    }
    #[test]
    fn chapter_audio_handles_an_insert_but_rejects_unrelated_music() {
        let mut state = 17u32;
        let mut codes = |n: usize| {
            (0..n)
                .map(|i| {
                    state ^= state << 13;
                    state ^= state >> 17;
                    state ^= state << 5;
                    (i as u64 * 128, state | 1 << 31)
                })
                .collect::<Vec<_>>()
        };
        let a = codes(780);
        let mut b = a.clone();
        b.splice(400..400, codes(8));
        assert!(shared_music(&a, &b) && shared_music(&b, &a));
        assert!(!shared_music(&a, &codes(780)));
        b[..130].copy_from_slice(&codes(130));
        assert!(!shared_music(&a, &b));
        assert!(!shared_music(&a, &vec![(0, 0); 780]));
        assert_eq!(snap(&[0, 1001, 2002], 1010), Some(1));
        assert_eq!(snap(&[0, 1001, 2002], 1500), None);
    }
    #[test]
    fn chapter_shift() {
        let c = Cut {
            from: 0,
            start: 1000,
            end: 7500,
            to: 9000,
        };
        let chapters = el(
            0x45b9,
            &[
                el(0xb6, &el_uint(0x91, 2000000000)),
                el(0xb6, &el_uint(0x91, 8000000000)),
            ]
            .concat(),
        );
        assert_eq!(
            c.chapters(&chapters).unwrap(),
            el(0x45b9, &el(0xb6, &el_uint(0x91, 1500000000)))
        );
    }
    #[test]
    #[ignore = "requires generated episode fixtures"]
    fn native_cut() -> io::Result<()> {
        let dir = PathBuf::from(std::env::var_os("INTRO_FIXTURES").unwrap());
        let job = Job::default();
        let a = dir.join("clip1.mkv");
        let ep = detect(&job, &a, Some(&dir.join("clip2.mkv")))?;
        eprintln!("{} {:?}", ep.note, ep.suggestion);
        let (l, r) = ep.suggestion.unwrap();

        eprintln!("matched {}..{}", ep.keys[l], ep.keys[r]);
        assert!((11000..15000).contains(&ep.keys[l]) && (49000..=53000).contains(&ep.keys[r]));
        let temp = tempfile::tempdir()?;
        let out = temp.path().join("result.mkv");
        save(&job, &ep, l, r, &out, Export::Episode)?;
        save(
            &job,
            &ep,
            l,
            r,
            &temp.path().join("preview.mkv"),
            Export::Preview,
        )?;
        assert!(save(&job, &ep, l, r, &out, Export::Episode).is_err());
        assert!(detect(&job, &a, Some(&dir.join("clip3.mkv")))?
            .suggestion
            .is_none());
        let part = temp.path().join("intro.mkv");
        save(&job, &ep, l, r, &part, Export::Intro)?;
        let extracted = Episode::open(&part, &job)?;
        assert_eq!(extracted.duration, ep.keys[r] - ep.keys[l]);
        assert_eq!(extracted.tracks, ep.tracks);
        assert!(save(&job, &ep, l, r, &part, Export::Intro).is_err());
        job.cancel();
        assert!(save(
            &job,
            &ep,
            l,
            r,
            &temp.path().join("cancelled.mkv"),
            Export::Episode
        )
        .is_err());
        Ok(())
    }

    #[test]
    #[ignore = "requires a separate completed MKV"]
    fn retained_packet_check() -> io::Result<()> {
        let job = Job::default();
        let a = PathBuf::from(std::env::var_os("INTRO_SAMPLE").unwrap());
        let ep = detect(&job, &a, None)?;
        eprintln!("tracks {} keys {}", ep.kinds.len(), ep.keys.len());
        let i = ep.keys.iter().position(|t| *t >= 10000).unwrap();
        let j = ep.keys.iter().position(|t| *t >= 25000).unwrap();
        let out = PathBuf::from(std::env::var_os("INTRO_OUTPUT").unwrap());
        save(&job, &ep, i, j, &out, Export::Preview)?;
        Ok(())
    }
}
