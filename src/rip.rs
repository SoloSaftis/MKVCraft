//! The jobs that run in the background: looking into stream files, saving titles as MKV
//! files, and copying a whole disc to a folder.

#[path = "dovi.rs"]
pub(crate) mod dovi;
use crate::bd::{self, Disc, PlayItem, Title, Track};
use crate::bits::{Fnv64, WordHash};
use crate::codecs::{make_framer, Codec, Frame, Framer, Kind, TrackInit};
use crate::mkv::{self, MkvTrack, MkvWriter};
use crate::ts::{Demux, DemuxStats, Pes};
use crate::vfs::DiscFs;
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};
use std::fs;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::mpsc::Sender;

pub const APP_NAME: &str = concat!("MKVCraft ", env!("CARGO_PKG_VERSION"));

/// How much of a stream file is read to learn about its tracks.
const PROBE_STEP: usize = 2 * 1024 * 1024;
const PROBE_LIMIT_SAVE: u64 = 256 * 1024 * 1024;
/// Frames are written in time order; this much (90 kHz units) is held back to sort them.
const SORT_WINDOW: i64 = 2 * 90_000;
const SORT_MAX_BYTES: usize = 256 * 1024 * 1024;
/// How far before a later part's start time its sound may begin and still be kept
/// (90 kHz units; a tenth of a second).
const JOIN_LEAD: i64 = 9_000;
/// A whole number of 6144-byte disc units, close to 4 MiB.
const DEFAULT_READ_BYTES: usize = 6144 * 683;
const WRAP: i64 = 1 << 33;

pub enum Event {
    Log(String),
    Progress {
        current: f32,
        total: f32,
        label: String,
    },
    Finished {
        saved: usize,
        failed: usize,
        cancelled: bool,
    },
}

#[derive(Clone, Debug)]
pub struct RipOptions {
    pub meter: crate::benchmark::Meter,
    /// How many times a failed read is tried again before the title is given up.
    pub retry_count: u32,
    /// Read buffer in bytes; 0 picks the default.
    pub buffer_bytes: usize,
    /// Only the exact output paths approved in this save dialog may be replaced.
    pub replace: Vec<PathBuf>,
}

impl Default for RipOptions {
    fn default() -> Self {
        Self {
            meter: Default::default(),
            retry_count: 5,
            buffer_bytes: 0,
            replace: Vec::new(),
        }
    }
}

/// Difference between two 33-bit time stamps, allowing for the clock wrapping around.
pub fn stamp_diff(a: i64, base: i64) -> i64 {
    let d = (a - base).rem_euclid(WRAP);
    if d >= WRAP / 2 {
        d - WRAP
    } else {
        d
    }
}

pub(crate) fn read_retry(
    f: &mut dyn crate::vfs::ReadSeek,
    pos: u64,
    buf: &mut [u8],
    opts: &RipOptions,
    cancel: &AtomicBool,
    log: &mut dyn FnMut(String),
) -> io::Result<usize> {
    let retries = opts.retry_count;
    opts.meter.read(0);
    let mut attempt = 0;
    // A drive that keeps saying "interrupted" must not spin for ever.
    let mut interrupted = 0u32;
    loop {
        if cancel.load(AtomicOrdering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "stopped"));
        }
        if attempt > 0 || interrupted > 0 {
            opts.meter.retry();
        }
        match f.read(buf) {
            Ok(n) => {
                opts.meter.read(n);
                return Ok(n);
            }
            Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                opts.meter.error();
                return Err(e);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                opts.meter.error();
                interrupted += 1;
                if interrupted > 1000 {
                    return Err(io::Error::other("the drive keeps interrupting the read"));
                }
                continue;
            }
            Err(e) => {
                opts.meter.error();
                attempt += 1;
                if attempt > retries {
                    return Err(e);
                }
                log(format!(
                    "Read error at byte {pos}: {e}. Trying again ({attempt} of {retries})."
                ));
                // The wait is split so Stop takes effect within a tenth of a second.
                let waited = std::time::Duration::from_millis(200 * attempt as u64);
                let mut slept = std::time::Duration::ZERO;
                while slept < waited {
                    if cancel.load(AtomicOrdering::Relaxed) {
                        return Err(io::Error::new(io::ErrorKind::Interrupted, "stopped"));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    slept += std::time::Duration::from_millis(100);
                }
                f.seek(SeekFrom::Start(pos))?;
            }
        }
    }
}

/// Looks into the start of a stream file and returns what each wanted stream turned out to be.
pub fn probe_streams(
    fs: &dyn DiscFs,
    path: &str,
    wanted: &[(u16, Codec)],
    limit: u64,
) -> HashMap<u16, TrackInit> {
    probe_with_companions(fs, path, wanted, limit).0
}

// On Blu-ray, one TrueHD PID may carry both lossless access units and a
// separate AC-3 compatibility mix. Keep the PID selection as a single choice.
fn probe_with_companions(
    fs: &dyn DiscFs,
    path: &str,
    wanted: &[(u16, Codec)],
    limit: u64,
) -> (HashMap<u16, TrackInit>, HashMap<u16, TrackInit>) {
    let mut companions = HashMap::new();
    let mut found = HashMap::new();
    let Ok(mut f) = fs.open(path) else {
        return (found, companions);
    };
    let mut framers: HashMap<u16, Box<dyn Framer>> = HashMap::new();
    for &(pid, codec) in wanted {
        if let Some(fr) = make_framer(codec) {
            framers.insert(pid, fr);
        }
    }
    if framers.is_empty() {
        return (found, companions);
    }
    let mut cores: HashMap<_, _> = wanted
        .iter()
        .filter(|(_, c)| *c == Codec::TrueHd)
        .map(|(pid, _)| (*pid, make_framer(Codec::Ac3).unwrap()))
        .collect();
    let mut demux = Demux::new(Some(framers.keys().copied().collect()));
    let mut buf = vec![0u8; PROBE_STEP];
    let mut pes = Vec::new();
    let mut frames = Vec::new();
    let mut read = 0u64;
    // Streams that have shown what they are need no more reading.
    let mut settled: Vec<u16> = wanted
        .iter()
        .filter(|(_, codec)| codec.kind() == Some(Kind::Subtitle))
        .map(|(pid, _)| *pid)
        .collect();
    while read < limit {
        let n = match f.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        read += n as u64;
        demux.feed(&buf[..n], &mut pes);
        for p in pes.drain(..) {
            if p.ext_id == Some(0x76) {
                if let Some(fr) = cores.get_mut(&p.pid) {
                    if let std::collections::hash_map::Entry::Vacant(entry) =
                        companions.entry(p.pid)
                    {
                        fr.push(&p, &mut frames);
                        frames.clear();
                        if let Some(info) = fr.init() {
                            entry.insert(info);
                        }
                    }
                    continue;
                }
            }
            if settled.contains(&p.pid) {
                continue;
            }
            if let Some(fr) = framers.get_mut(&p.pid) {
                fr.push(&p, &mut frames);
                frames.clear();
            }
        }
        for (pid, fr) in &framers {
            if !settled.contains(pid) && fr.init().is_some() {
                settled.push(*pid);
            }
        }
        // Stop as soon as every picture and sound stream has shown itself.
        if framers.keys().all(|pid| settled.contains(pid))
            && (cores.len() == companions.len() || read >= 16 << 20)
        {
            break;
        }
    }
    for (pid, fr) in &framers {
        if let Some(init) = fr.init() {
            found.insert(*pid, init);
        }
    }
    (found, companions)
}

struct Queued {
    sort: i64,
    seq: u64,
    track: usize,
    time: i64,
    duration: i64,
    key: bool,
    data: Vec<u8>,
}

impl PartialEq for Queued {
    fn eq(&self, o: &Self) -> bool {
        self.sort == o.sort && self.seq == o.seq
    }
}
impl Eq for Queued {}
impl PartialOrd for Queued {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Queued {
    // Reversed, so the heap hands out the earliest frame first.
    fn cmp(&self, o: &Self) -> Ordering {
        (o.sort, o.seq).cmp(&(self.sort, self.seq))
    }
}

#[derive(Clone, Debug, Default)]
pub struct TrackReport {
    pub frames: u64,
    pub bytes: u64,
    /// Frames left out because they lie outside the title or before the first full picture.
    pub trimmed: u64,
    /// Sound frames left out where two parts of a title overlap.
    pub overlaps: u64,
    pub skipped_bytes: u64,
}

#[derive(Clone, Debug, Default)]
pub struct TitleReport {
    pub summary: mkv::MkvSummary,
    pub tracks: Vec<TrackReport>,
    pub stats: DemuxStats,
    pub left_out: Vec<String>,
    /// How much of the title is missing because a stream file ended before the playlist said
    /// it would (90 kHz units).
    pub missing_ticks: i64,
}

struct OutTrack {
    companion: bool,
    video_hash: Option<Sha256>,
    pid: u16,
    kind: Kind,
    number: u64,
    /// Video starts at its first full picture.
    started: bool,
    end: i64,
    report: TrackReport,
}

pub fn track_label(t: &Track) -> String {
    let lang = crate::lang::name(&t.lang);
    let mut s = t.codec.short_name().to_string();
    match t.kind {
        Kind::Video => {
            if let Some(v) = t.detail.as_ref().and_then(|d| d.video.as_ref()) {
                s.push_str(&format!(" {}x{}", v.width, v.height));
            } else if !bd::video_format_text(t.format).is_empty() {
                s.push_str(&format!(" {}", bd::video_format_text(t.format)));
            }
        }
        Kind::Audio => {
            let ch = bd::channels_of(t);
            if ch > 0 {
                s.push_str(&format!(" {}", channel_text(ch)));
            }
            if !lang.is_empty() {
                s.push_str(&format!(" {lang}"));
            }
        }
        Kind::Subtitle => {
            if !lang.is_empty() {
                s.push_str(&format!(" {lang}"));
            }
        }
    }
    s
}

pub fn channel_text(ch: u32) -> String {
    match ch {
        1 => "Mono".into(),
        2 => "Stereo".into(),
        6 => "Surround 5.1".into(),
        7 => "Surround 6.1".into(),
        8 => "Surround 7.1".into(),
        n => format!("{n} channels"),
    }
}

/// Saves one title as an MKV file. The file is written under a temporary name, read back to
/// check it, and only then given its final name.
pub fn save_title(
    disc: &Disc,
    title: &Title,
    out_path: &Path,
    opts: &RipOptions,
    cancel: &AtomicBool,
    log: &mut dyn FnMut(String),
    progress: &mut dyn FnMut(f32),
) -> Result<TitleReport, String> {
    if !opts.replace.iter().any(|p| p == out_path) && out_path.exists() {
        return Err(format!(
            "{} already exists. Choose a different destination.",
            out_path.display()
        ));
    }
    let fs = disc.fs.as_ref();
    let first = title.items.first().ok_or("The title has no parts.")?;
    if disc.protection.locked
        || bd::stream_is_locked(fs, &first.path)
            .map_err(|e| format!("Cannot read the video in {}: {e}", first.path))?
    {
        return Err(
            "The video on this disc is locked (copy-protected), so it cannot be saved.".into(),
        );
    }
    let mut wanted: Vec<&Track> = title
        .tracks
        .iter()
        .filter(|t| t.selected && t.codec.can_save())
        .collect();
    if wanted.is_empty() {
        return Err("No track is ticked for this title.".into());
    }
    let mut dv = None;
    if let Some(t) = wanted
        .iter()
        .find(|t| t.codec == Codec::Hevc && t.pid == dovi::BASE)
        .or_else(|| wanted.iter().find(|t| t.codec == Codec::Hevc))
    {
        dv = dovi::probe(fs, &first.path, t)?;
        if dv.is_none()
            && title
                .tracks
                .iter()
                .any(|t| t.pid == dovi::EL && t.codec == Codec::Hevc)
        {
            return Err("The playlist lists an enhancement layer but it could not be read. No file was saved.".into());
        }
        if dv.is_some() {
            log("Dolby Vision Profile 7 detected. Copying the original video, enhancement layer and dynamic metadata together.".into());
            wanted.retain(|t| t.pid != dovi::EL);
        } else {
            log("No separate Dolby Vision enhancement layer detected in the opening HEVC sample. Checking for unexpected layers while copying.".into());
        }
    }
    let mut report = TitleReport::default();

    // Learn what each stream is before the file header is written.
    let pairs: Vec<(u16, Codec)> = wanted.iter().map(|t| (t.pid, t.codec)).collect();
    let (mut inits, mut companions) =
        probe_with_companions(fs, &first.path, &pairs, PROBE_LIMIT_SAVE);
    let mut tracks: Vec<OutTrack> = Vec::new();
    let mut mkv_tracks: Vec<MkvTrack> = Vec::new();
    let (mut seen_audio, mut seen_sub) = (false, false);
    for t in &wanted {
        let Some(init) = inits.remove(&t.pid) else {
            let line = format!(
                "{}: no data found near the start of the title, track left out",
                track_label(t)
            );
            log(line.clone());
            report.left_out.push(line);
            continue;
        };
        let number = tracks.len() as u64 + 1;
        // The first sound track and the first subtitle track are marked as the default ones.
        let default = match t.kind {
            Kind::Video => true,
            Kind::Audio => !std::mem::replace(&mut seen_audio, true),
            Kind::Subtitle => !std::mem::replace(&mut seen_sub, true),
        };
        let default_duration_ns = if t.kind == Kind::Video {
            let rate = bd::video_rate(t.rate).or_else(|| {
                init.video
                    .as_ref()
                    .filter(|v| v.fps_num > 0)
                    .map(|v| (v.fps_num, v.fps_den))
            });
            rate.map(|(n, d)| 1_000_000_000u64 * d as u64 / n as u64)
        } else {
            None
        };
        let name = match (&t.kind, &init.audio) {
            (Kind::Audio, Some(a)) => channel_text(a.channels),
            _ => String::new(),
        };
        let dovi = if t.pid == dovi::BASE { dv.take() } else { None };
        let video_hash = dovi.as_ref().map(|_| Sha256::new());
        mkv_tracks.push(MkvTrack {
            dovi,
            number,
            kind: t.kind,
            init,
            lang: t.lang.clone(),
            name,
            default,
            forced: false,
            default_duration_ns,
        });
        tracks.push(OutTrack {
            companion: false,
            video_hash,
            pid: t.pid,
            kind: t.kind,
            number,
            started: t.kind != Kind::Video,
            end: i64::MIN,
            report: TrackReport::default(),
        });
        if let Some(init) = companions.remove(&t.pid) {
            let number = number + 1;
            let layout = init
                .audio
                .as_ref()
                .map_or(String::new(), |a| channel_text(a.channels));
            log(format!(
                "Keeping the embedded Dolby Digital fallback with {}.",
                track_label(t)
            ));
            mkv_tracks.push(MkvTrack {
                number,
                kind: Kind::Audio,
                init,
                lang: t.lang.clone(),
                name: format!("{layout} · TrueHD fallback"),
                default: false,
                forced: false,
                dovi: None,
                default_duration_ns: None,
            });
            tracks.push(OutTrack {
                companion: true,
                video_hash: None,
                pid: t.pid,
                kind: Kind::Audio,
                number,
                started: true,
                end: i64::MIN,
                report: TrackReport::default(),
            });
        }
    }
    if dv.is_some() {
        return Err("Missing Dolby Vision base layer.".into());
    }
    if wanted.iter().any(|t| t.kind == Kind::Video) && !tracks.iter().any(|t| t.kind == Kind::Video)
    {
        return Err("Could not read the selected video. No file was saved.".into());
    }
    if tracks.is_empty() {
        return Err("None of the ticked tracks could be read.".into());
    }

    let mut chapters: Vec<u64> = title.chapters.clone();
    if !chapters.is_empty() && chapters[0] != 0 {
        chapters.insert(0, 0);
    }
    // 128-bit so a bogus chapter mark from a damaged playlist cannot overflow the multiply.
    let chapter_list: Vec<(u64, String)> = chapters
        .iter()
        .enumerate()
        .map(|(i, &c)| {
            (
                (c as u128 * 1_000_000_000 / bd::TICKS_45K as u128) as u64,
                format!("Chapter {:02}", i + 1),
            )
        })
        .collect();

    let dir = out_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(dir)
        .map_err(|e| format!("Cannot create the folder {}: {e}", dir.display()))?;
    let mut file = tempfile::Builder::new()
        .prefix(".mkvcraft-")
        .suffix(".partial")
        .tempfile_in(dir)
        .map_err(|e| format!("Cannot create a temporary file in {}: {e}", dir.display()))?;
    write_title(
        fs,
        disc.cover.as_deref(),
        title,
        &mut tracks,
        &mkv_tracks,
        &chapter_list,
        BufWriter::with_capacity(1 << 20, &mut file),
        opts,
        cancel,
        log,
        progress,
        &mut report,
    )?;
    // A file with no frames would pass the structural read-back check (zero blocks on both
    // sides), so refuse it here rather than leave an empty title behind.
    if report.summary.blocks == 0
        || tracks
            .iter()
            .any(|t| t.kind == Kind::Video && t.report.frames == 0)
    {
        return Err("No video or sound could be read for this title, so nothing was saved.".into());
    }
    if tracks
        .iter()
        .any(|t| t.companion && (t.report.frames == 0 || t.report.skipped_bytes > 0))
    {
        return Err(
            "Could not preserve the embedded Dolby Digital fallback. No file was saved.".into(),
        );
    }
    if mkv_tracks.iter().any(|t| t.dovi.is_some()) && report.missing_ticks != 0 {
        return Err("The Dolby Vision playlist ended early. No file was saved.".into());
    }
    let digest = tracks.iter_mut().find_map(|t| {
        t.video_hash
            .take()
            .map(|h| (t.number, <[u8; 32]>::from(h.finalize())))
    });
    report.tracks = tracks.into_iter().map(|t| t.report).collect();

    if digest.is_some() {
        log(
            "Checking the saved Dolby Vision track and video packets against the paired source."
                .into(),
        );
    }
    // Read the finished file back before trusting it.
    let check = file.reopen().and_then(|file| match digest {
        Some((number, hash)) => mkv::verify_video(file, Some((&mkv_tracks, number, hash, cancel))),
        None => mkv::verify(file),
    });
    match check {
        Ok(found) if found == report.summary => {}
        Ok(found) => {
            return Err(format!("The saved file does not read back as written ({} of {} blocks). The file was removed.", found.blocks, report.summary.blocks));
        }
        Err(e) => {
            return Err(format!(
                "The saved file failed its check: {e}. The file was removed."
            ));
        }
    }
    if cancel.load(AtomicOrdering::Relaxed) {
        return Err("Stopped.".into());
    }
    finish_output(file, out_path, &opts.replace)?;
    if digest.is_some() {
        log("Dolby Vision Profile 7 verified. Both layers and the RPU metadata passed the video read-back check.".into())
    }
    Ok(report)
}

fn finish_output(
    file: tempfile::NamedTempFile,
    path: &Path,
    approved: &[PathBuf],
) -> Result<(), String> {
    // An unapproved file can appear even after the dialog and the read-back check.
    let result = if approved.iter().any(|p| p == path) {
        file.persist(path)
    } else {
        file.persist_noclobber(path)
    };
    result
        .map(|_| ())
        .map_err(|e| format!("Cannot save {}: {}", path.display(), e.error))
}

// Playlist timestamps are quantized to 45 kHz. Resolve nearby random access
// pictures on the actual frame grid, without merging neighbouring chapters.
fn align_key(
    marks: &[(u64, String)],
    aligned: &mut [(u64, String)],
    ticks: i64,
    (num, den): (u32, u32),
) {
    let scale = 1_000_000_000u128 * den as u128;
    let frame = |ns: u64| (ns as u128 * num as u128 + scale / 2) / scale;
    let key = frame((ticks as u128 * 1_000_000_000 / 90_000) as u64);
    let i = marks.partition_point(|m| frame(m.0) < key);
    if i == 0 || i == marks.len() || aligned[i] != marks[i] {
        return;
    }
    let gap = frame(marks[i].0) - key;
    if gap <= 8 && gap * scale <= 350_000_000 * num as u128 && key > frame(marks[i - 1].0) {
        aligned[i].0 = (key * scale / num as u128) as u64;
    }
}

// Only continuous, delayed audio can run beyond the last picture. Hold it
// until EOF proves that the playlist did not cut into a longer video.
fn delayed_audio(rel: i64, limit: i64, delay: i64, expected: i64, duration: i64) -> bool {
    (1..=270_000).contains(&delay)
        && duration > 0
        && expected != i64::MIN
        && rel >= limit
        && rel < limit + delay
        && rel.abs_diff(expected) <= duration as u64 / 2
}

#[allow(clippy::too_many_arguments)]
fn write_title<W: Write + Seek>(
    fs: &dyn DiscFs,
    cover: Option<&crate::movie::Cover>,
    title: &Title,
    tracks: &mut [OutTrack],
    mkv_tracks: &[MkvTrack],
    chapters: &[(u64, String)],
    out: W,
    opts: &RipOptions,
    cancel: &AtomicBool,
    log: &mut dyn FnMut(String),
    progress: &mut dyn FnMut(f32),
    report: &mut TitleReport,
) -> Result<(), String> {
    let mut uid = [0u8; 16];
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(1) as u64;
    let mut h = Fnv64::new();
    h.update(&seed.to_le_bytes());
    h.update(title.source.as_bytes());
    uid[..8].copy_from_slice(&h.0.to_le_bytes());
    h.update(&title.size.to_le_bytes());
    uid[8..].copy_from_slice(&h.0.to_le_bytes());

    let mut writer = MkvWriter::new(out, &title.name, APP_NAME, uid, mkv_tracks, chapters, cover)
        .map_err(|e| format!("Cannot write the file: {e}"))?;
    let mut pids: Vec<u16> = tracks
        .iter()
        .filter(|t| !t.companion)
        .map(|t| t.pid)
        .collect();
    let paired = mkv_tracks.iter().position(|t| t.dovi.is_some());
    let hevc = mkv_tracks
        .iter()
        .position(|t| t.init.codec_id == "V_MPEGH/ISO/HEVC");
    let mut aligned = chapters.to_vec();
    let rate = hevc
        .and_then(|i| title.tracks.iter().find(|t| t.pid == tracks[i].pid))
        .and_then(|t| bd::video_rate(t.rate));
    if hevc.is_some() && !pids.contains(&dovi::EL) {
        pids.push(dovi::EL)
    }
    let codecs: HashMap<u16, Codec> = title.tracks.iter().map(|t| (t.pid, t.codec)).collect();
    let index_of: HashMap<u16, usize> = tracks
        .iter()
        .enumerate()
        .filter(|(_, t)| !t.companion)
        .map(|(i, t)| (t.pid, i))
        .collect();
    let total_bytes: u64 = title.items.iter().map(|i| i.size).sum::<u64>().max(1);
    let mut done_bytes = 0u64;
    let mut heap: BinaryHeap<Queued> = BinaryHeap::new();
    let mut heap_bytes = 0usize;
    let mut newest = i64::MIN;
    let mut seq = 0u64;
    let mut offset = 0i64; // where this part starts in the title, 90 kHz units
    let buf_size = if opts.buffer_bytes > 0 {
        opts.buffer_bytes
    } else {
        DEFAULT_READ_BYTES
    };
    let mut buf = vec![0u8; buf_size];
    let mut pes: Vec<Pes> = Vec::new();
    let mut frames: Vec<Frame> = Vec::new();

    for (item_no, item) in title.items.iter().enumerate() {
        let PlayItem {
            path,
            in_time,
            out_time,
            size,
        } = item;
        let mut f = fs
            .open(path)
            .map_err(|e| format!("Cannot open {path}: {e}"))?;
        let mut demux = Demux::new(Some(pids.clone()));
        let mut framers: HashMap<u16, Box<dyn Framer>> = HashMap::new();
        for pid in &pids {
            if let Some(fr) = codecs.get(pid).and_then(|c| make_framer(*c)) {
                framers.insert(*pid, fr);
            }
        }
        let mut cores: HashMap<_, _> = tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| t.companion)
            .map(|(i, t)| (t.pid, (i, make_framer(Codec::Ac3).unwrap())))
            .collect();
        let mut join = dovi::Pairer::default();
        let mut layer = crate::codecs::HevcFramer::dual_layer();
        if paired.is_some() {
            framers.insert(
                dovi::BASE,
                Box::new(crate::codecs::HevcFramer::dual_layer()),
            );
            framers.remove(&dovi::EL);
        }
        let mut last_video_sort = i64::MIN;
        let mut paired_pictures = 0u64;
        // Where this part starts in the stream file's own clock, and how long it runs.
        let (base, length) = match (in_time, out_time) {
            (Some(i), Some(o)) => (*i as i64 * 2, Some((*o as i64 - *i as i64).max(0) * 2)),
            _ => match bd::measure_file(fs, path) {
                Ok(Some((a, _))) => (a, None),
                _ => (0, None),
            },
        };
        let mut pos = 0u64;
        let mut past_end = false;
        let mut may_extend =
            item_no + 1 == title.items.len() && tracks.iter().any(|t| t.kind == Kind::Video);
        let mut delays = vec![None; tracks.len()];
        let mut tail = Vec::new();
        let mut tail_bytes = 0;
        let mut part_max = 0i64;
        loop {
            if cancel.load(AtomicOrdering::Relaxed) {
                return Err("Stopped.".into());
            }
            let n = read_retry(f.as_mut(), pos, &mut buf, opts, cancel, log)
                .map_err(|e| format!("Reading {path} failed at byte {pos}: {e}"))?;
            let eof = n == 0;
            if eof && pos < *size {
                return Err(format!(
                    "Reading {path} stopped early at byte {pos} of {size}."
                ));
            }
            if !eof {
                pos += n as u64;
                demux.feed(&buf[..n], &mut pes);
            } else {
                demux.flush(&mut pes);
            }
            let mut batches: Vec<(usize, Vec<Frame>)> = Vec::new();
            let mut enhancement = Vec::new();
            if hevc.is_some()
                && demux.streams.iter().any(|s| {
                    (s.pid == dovi::EL || s.dovi.is_some())
                        && (paired.is_none() || s.pid != dovi::EL)
                })
            {
                return Err("Unexpected Dolby Vision stream. No file was saved.".into());
            }
            for p in pes.drain(..) {
                if p.pid == dovi::EL && hevc.is_some() {
                    if paired.is_none() {
                        return Err("Unexpected enhancement layer. No file was saved.".into());
                    }
                    layer.push(&p, &mut enhancement);
                    continue;
                }
                let Some(&ti) = index_of.get(&p.pid) else {
                    continue;
                };
                if p.ext_id == Some(0x76) && codecs.get(&p.pid) == Some(&Codec::TrueHd) {
                    let (index,fr)=cores.get_mut(&p.pid).ok_or("A Dolby Digital fallback appeared after the track scan. No file was saved.")?;
                    fr.push(&p, &mut frames);
                    if !frames.is_empty() {
                        batches.push((*index, std::mem::take(&mut frames)))
                    }
                    continue;
                }
                if let Some(fr) = framers.get_mut(&p.pid) {
                    fr.push(&p, &mut frames);
                    if !frames.is_empty() {
                        batches.push((ti, std::mem::take(&mut frames)));
                    }
                }
            }
            if eof {
                for (index, fr) in cores.values_mut() {
                    fr.flush(&mut frames);
                    if !frames.is_empty() {
                        batches.push((*index, std::mem::take(&mut frames)))
                    }
                }
                for (pid, fr) in framers.iter_mut() {
                    fr.flush(&mut frames);
                    if !frames.is_empty() {
                        batches.push((index_of[pid], std::mem::take(&mut frames)));
                    }
                }
            }
            if let Some(video) = paired {
                if eof {
                    layer.flush(&mut enhancement)
                }
                let mut merged = Vec::new();
                for (ti, batch) in &mut batches {
                    if *ti == video {
                        for frame in batch.drain(..) {
                            if let Some(frame) = join.push(false, frame)? {
                                merged.push(frame)
                            }
                        }
                    }
                }
                for frame in enhancement {
                    if let Some(frame) = join.push(true, frame)? {
                        merged.push(frame)
                    }
                }
                paired_pictures += merged.len() as u64;
                batches.push((video, merged));
            }
            for (ti, batch) in batches {
                let t = &mut tracks[ti];
                for fr in batch {
                    if paired.is_none() && Some(ti) == hevc {
                        dovi::check_base(&fr)?
                    }
                    let rel = stamp_diff(fr.pts, base);
                    // Where two parts of a title meet, the sound of the next part may begin a
                    // little before that part's start time. Those frames carry on from where
                    // the part before stopped, so they are kept as long as they do not repeat
                    // sound that is already written.
                    let joins = t.kind == Kind::Audio
                        && (-JOIN_LEAD..0).contains(&rel)
                        && t.end != i64::MIN
                        && offset + rel + fr.duration / 2 >= t.end;
                    let delay = *delays[ti].get_or_insert(rel);
                    if let Some(limit) = length.filter(|&l| rel >= l) {
                        if t.kind == Kind::Video {
                            may_extend = false;
                        }
                        if may_extend
                            && t.kind == Kind::Audio
                            && delayed_audio(
                                rel,
                                limit,
                                delay,
                                t.end.saturating_sub(offset),
                                fr.duration,
                            )
                        {
                            tail_bytes += fr.data.len();
                            if tail_bytes > 32 * 1024 * 1024 || tail.len() >= 131072 {
                                return Err("Excessive trailing audio.".into());
                            }
                            seq += 1;
                            t.end = offset + rel + fr.duration;
                            tail.push(Queued {
                                sort: offset + rel,
                                seq,
                                track: ti,
                                time: offset + rel,
                                duration: fr.duration,
                                key: fr.key,
                                data: fr.data,
                            });
                            continue;
                        }
                    }
                    if (rel < 0 && !joins) || length.map(|l| rel >= l).unwrap_or(false) {
                        t.report.trimmed += 1;
                        if t.kind == Kind::Video
                            && length.map(|l| rel >= l + 90_000).unwrap_or(false)
                        {
                            past_end = true;
                        }
                        continue;
                    }
                    if !t.started {
                        if !fr.key {
                            t.report.trimmed += 1;
                            continue;
                        }
                        t.started = true;
                    }
                    let time = offset + rel;
                    if t.kind == Kind::Audio
                        && fr.duration > 0
                        && t.end != i64::MIN
                        && time + fr.duration / 2 < t.end
                    {
                        // The end of one part and the start of the next carry the same sound.
                        t.report.overlaps += 1;
                        continue;
                    }
                    if t.kind == Kind::Audio {
                        t.end = time + fr.duration;
                    }
                    part_max = part_max.max(rel + fr.duration);
                    let mut sort = if t.kind == Kind::Video {
                        offset + stamp_diff(fr.dts, base)
                    } else {
                        time
                    };
                    if hevc == Some(ti) {
                        if let Some(rate) = rate.filter(|_| fr.key && length.is_some()) {
                            // Never align a chapter from the next play item into this one.
                            let end_ns = ((offset + length.unwrap_or_default()) as u128
                                * 1_000_000_000
                                / 90_000) as u64;
                            let count = chapters.partition_point(|m| m.0 < end_ns);
                            align_key(&chapters[..count], &mut aligned[..count], time, rate);
                        }
                        // A PES can have PTS but no DTS. Do not shuffle B pictures
                        // into display order when interleaving with other tracks.
                        sort = sort.max(last_video_sort);
                        last_video_sort = sort;
                    }
                    newest = newest.max(sort);
                    heap_bytes += fr.data.len();
                    seq += 1;
                    heap.push(Queued {
                        sort,
                        seq,
                        track: ti,
                        time,
                        duration: fr.duration,
                        key: fr.key,
                        data: fr.data,
                    });
                }
            }
            while let Some(top) = heap.peek() {
                if newest - top.sort <= SORT_WINDOW && heap_bytes <= SORT_MAX_BYTES {
                    break;
                }
                let q = heap.pop().unwrap();
                heap_bytes -= q.data.len();
                write_one(&mut writer, tracks, q, &heap)?;
            }
            progress(((done_bytes + pos.min(*size)) as f64 / total_bytes as f64) as f32);
            if eof || past_end {
                if eof && may_extend {
                    heap.extend(tail)
                } else {
                    for q in tail {
                        tracks[q.track].report.trimmed += 1;
                    }
                }
                break;
            }
        }
        for (index, fr) in cores.values() {
            tracks[*index].report.skipped_bytes += fr.skipped_bytes()
        }
        for (pid, fr) in &framers {
            tracks[index_of[pid]].report.skipped_bytes += fr.skipped_bytes();
        }
        let s = &demux.stats;
        if paired.is_some() {
            join.finish(base, length)?;
            if paired_pictures == 0 {
                return Err("A playlist part has no paired Dolby Vision pictures.".into());
            }
            if s.continuity_errors + s.transport_errors + s.sync_losses + s.scrambled != 0 {
                return Err(
                    "Damaged transport stream. Cannot verify both Dolby Vision layers.".into(),
                );
            }
        }
        report.stats.packets += s.packets;
        report.stats.continuity_errors += s.continuity_errors;
        report.stats.transport_errors += s.transport_errors;
        report.stats.sync_losses += s.sync_losses;
        report.stats.scrambled += s.scrambled;
        done_bytes += size;
        if let Some(l) = length {
            // A part that stops more than a second early was cut short or is damaged.
            if part_max + 90_000 < l {
                report.missing_ticks += l - part_max;
                log(format!(
                    "Warning: {path} ends {:.1} seconds before the playlist says it should.",
                    (l - part_max) as f64 / 90_000.0
                ));
            }
        }
        offset += length.unwrap_or(part_max);
        if title.items.len() > 1 {
            log(format!(
                "Part {} of {} done ({}).",
                item_no + 1,
                title.items.len(),
                path
            ));
        }
    }
    while let Some(q) = heap.pop() {
        write_one(&mut writer, tracks, q, &heap)?;
    }
    writer
        .align_chapters(chapters, &aligned)
        .map_err(|e| format!("Cannot finalize chapters: {e}"))?;
    let (mut w, summary) = writer
        .finish()
        .map_err(|e| format!("Cannot finish the file: {e}"))?;
    w.flush()
        .map_err(|e| format!("Cannot finish the file: {e}"))?;
    report.summary = summary;
    Ok(())
}

// A visible PGS presentation ends at the next display set on this track.
// Only use known timestamps within the existing bounded reorder window.
fn subtitle_duration(q: &Queued, pending: &BinaryHeap<Queued>) -> i64 {
    if q.duration != 0 || q.data.len() < 14 || q.data[0] != 0x16 || q.data[13] == 0 {
        return q.duration;
    }
    pending
        .iter()
        .filter(|p| p.track == q.track && p.time > q.time && p.data.first() == Some(&0x16))
        .map(|p| p.time - q.time)
        .min()
        .unwrap_or(0)
}

fn write_one<W: Write + Seek>(
    writer: &mut MkvWriter<W>,
    tracks: &mut [OutTrack],
    q: Queued,
    pending: &BinaryHeap<Queued>,
) -> Result<(), String> {
    let t = &mut tracks[q.track];
    if let Some(hash) = &mut t.video_hash {
        hash.update((q.data.len() as u64).to_be_bytes());
        hash.update(&q.data);
    }
    t.report.frames += 1;
    t.report.bytes += q.data.len() as u64;
    let duration = if t.kind == Kind::Subtitle {
        subtitle_duration(&q, pending)
    } else {
        q.duration
    };
    // 90 kHz units to nanoseconds.
    let ns = |v: i64| v * 100_000 / 9;
    writer
        .write_frame(t.number, t.kind, ns(q.time), ns(duration), q.key, &q.data)
        .map_err(|e| format!("Writing the file failed: {e}"))
}

/// Free bytes on the drive that holds `path` (the folder may not exist yet).
pub fn free_space(path: &Path) -> Option<u64> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        extern "system" {
            fn GetDiskFreeSpaceExW(
                dir: *const u16,
                free_to_caller: *mut u64,
                total: *mut u64,
                free: *mut u64,
            ) -> i32;
        }
        let mut p = path.to_path_buf();
        while !p.exists() {
            if !p.pop() {
                return None;
            }
        }
        let wide: Vec<u16> = p
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut free = 0u64;
        // SAFETY: `wide` is a NUL-terminated path and the out pointers are valid for the call.
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &mut free,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if ok != 0 {
            Some(free)
        } else {
            None
        }
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::os::unix::ffi::OsStrExt;
        let path = path.ancestors().find(|p| p.exists())?;
        let name = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
        let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: both buffers remain valid and the structure is read only after success.
        let stats = unsafe {
            if libc::statvfs(name.as_ptr(), stats.as_mut_ptr()) != 0 {
                return None;
            }
            stats.assume_init()
        };
        u64::try_from(u128::from(stats.f_bavail) * u128::from(stats.f_frsize)).ok()
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = path;
        None
    }
}

/// Makes a typed file name safe: no folder parts or characters Windows refuses, and an
/// `.mkv` ending.
fn clean_file_name(name: &str, index: usize) -> String {
    let mut s: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    if s.to_ascii_lowercase().ends_with(".mkv") {
        s.truncate(s.len() - 4);
    }
    let mut s = s.trim_end_matches(['.', ' ']).trim().to_string();
    if !s.is_empty() && !safe_backup_name(&s) {
        s.insert(0, '_');
    }
    if s.is_empty() {
        format!("title{index:02}.mkv")
    } else {
        format!("{s}.mkv")
    }
}

/// The overwrite prompt and writer must use exactly the same names, including suffixes.
pub fn output_names(titles: &[Title]) -> Vec<String> {
    let mut names: Vec<_> = titles
        .iter()
        .filter(|t| t.selected)
        .map(|t| {
            let mut name = clean_file_name(&t.file_name, t.index);
            name.truncate(name.len() - 4);
            (t.index, name)
        })
        .collect();
    crate::names::make_unique(&mut names);
    names
        .into_iter()
        .map(|(_, name)| format!("{name}.mkv"))
        .collect()
}

/// Saves every ticked title of a disc into `dir`.
pub fn save_titles(
    disc: &Disc,
    dir: &Path,
    opts: &RipOptions,
    cancel: &AtomicBool,
    events: &Sender<Event>,
    wake: &dyn Fn(),
) {
    let send = |e: Event| {
        let _ = events.send(e);
        wake();
    };
    let chosen: Vec<&Title> = disc.titles.iter().filter(|t| t.selected).collect();
    let total: u64 = chosen.iter().map(|t| t.size).sum::<u64>().max(1);
    if let Some(free) = free_space(dir) {
        if free < total {
            send(Event::Log(format!(
                "Warning: the output drive has {} free, and the ticked titles hold up to {}.",
                bd::format_size(free),
                bd::format_size(total)
            )));
        }
    }
    let (mut saved, mut failed) = (0, 0);
    let mut before = 0u64;
    for (t, name) in chosen.into_iter().zip(output_names(&disc.titles)) {
        if cancel.load(AtomicOrdering::Relaxed) {
            break;
        }
        let path = dir.join(&name);
        send(Event::Log(format!(
            "Saving title {} ({}) to {}",
            t.index + 1,
            t.source,
            path.display()
        )));
        let label = format!("Saving {name}");
        let share = t.size as f64 / total as f64;
        let start = before as f64 / total as f64;
        let mut log = |s: String| send(Event::Log(s));
        let mut last = -1.0f32;
        let mut progress = |p: f32| {
            if (p - last).abs() >= 0.002 || p >= 1.0 {
                last = p;
                send(Event::Progress {
                    current: p,
                    total: (start + share * p as f64) as f32,
                    label: label.clone(),
                });
            }
        };
        match save_title(disc, t, &path, opts, cancel, &mut log, &mut progress) {
            Ok(r) => {
                saved += 1;
                let frames: u64 = r.tracks.iter().map(|x| x.frames).sum();
                send(Event::Log(format!(
                    "Saved and checked: {} — {}, {} tracks, {} frames.",
                    name,
                    bd::format_size(r.summary.bytes),
                    r.tracks.len(),
                    frames
                )));
                let trouble = r.stats.continuity_errors
                    + r.stats.transport_errors
                    + r.stats.sync_losses
                    + r.stats.scrambled;
                if r.missing_ticks > 0 {
                    send(Event::Log(format!(
                        "Warning: {:.1} seconds of this title are missing: the source stopped early. The stream file may be cut short or damaged.",
                        r.missing_ticks as f64 / 90_000.0
                    )));
                }
                if trouble > 0 {
                    send(Event::Log(format!(
                        "Warning: the source had damage in this title: {} missing packets, {} packets marked bad, {} breaks in the data, {} locked packets. The file may have glitches at those places.",
                        r.stats.continuity_errors, r.stats.transport_errors, r.stats.sync_losses, r.stats.scrambled
                    )));
                } else if r.missing_ticks == 0 {
                    send(Event::Log(
                        "The source read cleanly: no missing or damaged packets.".into(),
                    ));
                }
                let skipped: u64 = r.tracks.iter().map(|x| x.skipped_bytes).sum();
                if skipped > 0 {
                    send(Event::Log(format!("Note: {skipped} bytes of sound data could not be understood and were left out.")));
                }
            }
            Err(e) => {
                if cancel.load(AtomicOrdering::Relaxed) {
                    send(Event::Log(format!(
                        "Title {} stopped; the unfinished file was removed.",
                        t.index + 1
                    )));
                } else {
                    failed += 1;
                    send(Event::Log(format!("Title {} failed: {e}", t.index + 1)));
                }
            }
        }
        before += t.size;
    }
    send(Event::Finished {
        saved,
        failed,
        cancelled: cancel.load(AtomicOrdering::Relaxed),
    });
}

// Disc names can come from a UDF image. Reject device aliases and names Windows
// would silently normalize, as well as paths and alternate data streams.
pub(crate) fn safe_backup_name(name: &str) -> bool {
    if name.is_empty()
        || name.ends_with(['.', ' '])
        || name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        || name.chars().any(char::is_control)
    {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return false;
    }
    !matches!(
        stem.strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT")),
        Some("0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
    )
}

fn walk(
    fs: &dyn DiscFs,
    dir: &str,
    out: &mut Vec<(String, u64)>,
    dirs: &mut Vec<String>,
    depth: u32,
    cancel: &AtomicBool,
) -> io::Result<()> {
    if depth > 16 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "folders nested too deeply",
        ));
    }
    for e in fs.list(dir)? {
        if cancel.load(AtomicOrdering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "stopped"));
        }
        if out.len() + dirs.len() >= 250_000 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "more than 250,000 files and folders on the disc",
            ));
        }
        if !safe_backup_name(&e.name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsafe name on the disc: {:?}", e.name),
            ));
        }
        let path = if dir.is_empty() {
            e.name.clone()
        } else {
            format!("{dir}/{}", e.name)
        };
        if e.is_dir {
            dirs.push(path.clone());
            walk(fs, &path, out, dirs, depth + 1, cancel)?;
        } else {
            out.push((path, e.size));
        }
    }
    Ok(())
}

fn prepare_backup_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let md = fs::symlink_metadata(dir)?;
    if crate::vfs::is_link(&md) || !md.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "choose a real folder, not a link or junction",
        ));
    }
    if fs::read_dir(dir)?.next().transpose()?.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "choose a new or empty folder to preserve existing files",
        ));
    }
    Ok(())
}

/// Keep the original protection metadata for archival purposes, outside the
/// path a player would interpret as an instruction to decrypt the video again.
fn backup_path(dir: &Path, path: &str, decrypted: bool) -> PathBuf {
    let (top, rest) = path.split_once('/').unwrap_or((path, ""));
    if decrypted && top.eq_ignore_ascii_case("AACS") {
        dir.join("AACS_backup").join(rest)
    } else {
        dir.join(path)
    }
}

/// Copies every file of a disc into `dir`, then reads each copy back and compares it.
pub fn backup_disc(
    disc: &Disc,
    dir: &Path,
    opts: &RipOptions,
    cancel: &AtomicBool,
    events: &Sender<Event>,
    wake: &dyn Fn(),
) {
    let send = |e: Event| {
        let _ = events.send(e);
        wake();
    };
    let fs = disc.fs.as_ref();
    let finish = |saved: usize, failed: usize| {
        send(Event::Finished {
            saved,
            failed,
            cancelled: cancel.load(AtomicOrdering::Relaxed),
        })
    };
    if cancel.load(AtomicOrdering::Relaxed) {
        return finish(0, 0);
    }
    if !matches!(
        disc.kind,
        bd::DiscKind::BluRay | bd::DiscKind::UltraHd | bd::DiscKind::Avchd
    ) {
        send(Event::Log("Open a Blu-ray disc, disc folder or image to back it up. Use Save titles for individual video files.".into()));
        return finish(0, 1);
    }
    if disc.protection.locked {
        send(Event::Log("This disc is locked (copy-protected). A copy of its files could not be played, so no backup was made.".into()));
        return finish(0, 1);
    }
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    if let Err(e) = walk(fs, "", &mut files, &mut dirs, 0, cancel) {
        if cancel.load(AtomicOrdering::Relaxed) {
            return finish(0, 0);
        }
        send(Event::Log(format!("Cannot list the disc: {e}")));
        return finish(0, 1);
    }
    let Some(total) = files
        .iter()
        .try_fold(0u64, |n, f| n.checked_add(f.1))
        .filter(|&n| n > 0)
    else {
        send(Event::Log(
            "The disc is empty or reports an invalid size. No backup was made.".into(),
        ));
        return finish(0, 1);
    };
    let decrypted = fs.decrypted() && dirs.iter().any(|d| d.eq_ignore_ascii_case("AACS"));
    if decrypted {
        if dirs
            .iter()
            .chain(files.iter().map(|(name, _)| name))
            .any(|p| p.eq_ignore_ascii_case("AACS_backup"))
        {
            send(Event::Log(
                "Cannot preserve the AACS folder because AACS_backup already exists on the source."
                    .into(),
            ));
            return finish(0, 1);
        }
        send(Event::Log("Keeping the original disc protection files in AACS_backup alongside the unlocked video.".into()));
    }
    send(Event::Log(format!(
        "Backing up {} files ({}) to {}",
        files.len(),
        bd::format_size(total),
        dir.display()
    )));
    if let Some(free) = free_space(dir) {
        if free < total {
            send(Event::Log(format!(
                "Not enough room: {} free, {} needed.",
                bd::format_size(free),
                bd::format_size(total)
            )));
            return finish(0, 1);
        }
    }
    if let Err(e) = prepare_backup_dir(dir) {
        send(Event::Log(format!(
            "Cannot back up to {}: {e}",
            dir.display()
        )));
        return finish(0, 1);
    }
    for d in &dirs {
        if cancel.load(AtomicOrdering::Relaxed) {
            return finish(0, 0);
        }
        if let Err(e) = fs::create_dir(backup_path(dir, d, decrypted)) {
            send(Event::Log(format!("Cannot create folder {d}: {e}")));
            return finish(0, 1);
        }
    }
    let buf_size = if opts.buffer_bytes > 0 {
        opts.buffer_bytes
    } else {
        DEFAULT_READ_BYTES
    };
    let mut buf = vec![0u8; buf_size];
    let mut done = 0u64;
    let (mut saved, mut failed) = (0, 0);
    for (path, size) in &files {
        if cancel.load(AtomicOrdering::Relaxed) {
            break;
        }
        let target = backup_path(dir, path, decrypted);
        let label = format!("Copying {path}");
        let mut created = false;
        let mut copy = || -> Result<(), String> {
            let mut src = fs.open(path).map_err(|e| format!("cannot open: {e}"))?;
            let mut dst = fs::File::create_new(&target)
                .map_err(|e| format!("cannot create the copy: {e}"))?;
            created = true;
            let mut hash = WordHash::new();
            let mut pos = 0u64;
            let mut log = |s: String| send(Event::Log(s));
            loop {
                if cancel.load(AtomicOrdering::Relaxed) {
                    return Err("stopped".into());
                }
                let n = read_retry(src.as_mut(), pos, &mut buf, opts, cancel, &mut log)
                    .map_err(|e| format!("read failed at byte {pos}: {e}"))?;
                if n == 0 {
                    break;
                }
                if n as u64 > *size - pos {
                    return Err("the file is larger than the disc reported. Check that the source hasn't changed.".into());
                }
                hash.update(&buf[..n]);
                dst.write_all(&buf[..n])
                    .map_err(|e| format!("write failed: {e}"))?;
                pos += n as u64;
                send(Event::Progress {
                    current: (pos as f64 / (*size).max(1) as f64) as f32 * 0.5,
                    total: ((done + pos / 2) as f64 / total as f64) as f32,
                    label: label.clone(),
                });
            }
            if pos != *size {
                return Err(format!("the disc listed {size} bytes but {pos} were read"));
            }
            dst.sync_all().map_err(|e| format!("write failed: {e}"))?;
            drop(dst);
            // Read the copy back.
            let mut back =
                fs::File::open(&target).map_err(|e| format!("cannot reopen the copy: {e}"))?;
            let mut check = WordHash::new();
            let mut read = 0u64;
            loop {
                if cancel.load(AtomicOrdering::Relaxed) {
                    return Err("stopped".into());
                }
                let n = back
                    .read(&mut buf)
                    .map_err(|e| format!("cannot read the copy back: {e}"))?;
                if n == 0 {
                    break;
                }
                check.update(&buf[..n]);
                read += n as u64;
                send(Event::Progress {
                    current: 0.5 + (read as f64 / (*size).max(1) as f64) as f32 * 0.5,
                    total: ((done + size / 2 + read / 2) as f64 / total as f64) as f32,
                    label: format!("Checking {path}"),
                });
            }
            if read != pos || check.finish() != hash.finish() {
                return Err("the copy does not match what was read from the disc".into());
            }
            Ok(())
        };
        match copy() {
            Ok(()) => saved += 1,
            Err(e) => {
                if created {
                    if let Err(err) = fs::remove_file(&target) {
                        send(Event::Log(format!(
                            "Could not remove unfinished copy {}: {err}",
                            target.display()
                        )));
                    }
                }
                if !cancel.load(AtomicOrdering::Relaxed) {
                    failed += 1;
                    send(Event::Log(format!("{path}: {e}")));
                }
            }
        }
        done += size;
    }
    if failed == 0 && !cancel.load(AtomicOrdering::Relaxed) {
        send(Event::Log(format!(
            "Backup done: {saved} files copied and checked."
        )));
    }
    finish(saved, failed);
}

#[test]
fn subtitle_timing_uses_same_track_and_keeps_clears() {
    let cue = |track, time, objects| Queued {
        track,
        time,
        sort: time,
        seq: 0,
        key: true,
        duration: 0,
        data: vec![0x16, 0, 11, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, objects],
    };
    let visible = cue(0, 100, 1);
    let mut pending = BinaryHeap::from([cue(1, 110, 0)]);
    assert_eq!(subtitle_duration(&visible, &pending), 0);
    pending.push(cue(0, 200, 0));
    pending.push(cue(0, 300, 1));
    assert_eq!(subtitle_duration(&visible, &pending), 100);
    assert_eq!(subtitle_duration(&cue(0, 200, 0), &pending), 0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truehd_and_embedded_ac3_are_separate_lossless_copies() {
        let dir = tempfile::tempdir().unwrap();
        let pid = 0x1100;
        let mut cc = 0;
        let mut source = Vec::new();
        let mut major = vec![0x11; 40];
        major[..12].copy_from_slice(&[0, 20, 0, 0, 0xf8, 0x72, 0x6f, 0xba, 0, 7, 0x80, 0]);
        let mut core = vec![0x22; 768];
        core[..7].copy_from_slice(&[0x0b, 0x77, 0, 0, 0x14, 0x40, 0xe1]);
        for i in 0..8 {
            for (id, data) in [(0x76, &core), (0x72, &major)] {
                let mut payload = vec![1, 0x81, id];
                payload.extend(data);
                let mut packets =
                    crate::ts::tests::packetize(pid, i * 2880, 0xfd, &payload, &mut cc, true);
                let off = packets
                    .windows(4)
                    .position(|v| v == [0, 0, 1, 0xfd])
                    .unwrap();
                packets[off + 7] |= 1;
                packets[off + 8] += 3;
                source.extend(packets);
            }
        }
        let size = source.len() as u64;
        fs::write(dir.path().join("audio.m2ts"), source).unwrap();
        let disc = Disc {
            menu_titles: Vec::new(),
            embedded_title: false,
            cover: None,
            fs: std::sync::Arc::new(crate::vfs::OsFs::new(dir.path(), String::new())),
            kind: bd::DiscKind::Files,
            label: String::new(),
            protection: bd::Protection::default(),
            titles: vec![],
            skipped: vec![],
        };
        let title = Title {
            index: 0,
            source: "a.mpls".into(),
            items: vec![PlayItem {
                path: "audio.m2ts".into(),
                in_time: Some(0),
                out_time: Some(11520),
                size,
            }],
            duration: 11520,
            chapters: vec![],
            size,
            tracks: vec![Track {
                pid,
                codec: Codec::TrueHd,
                kind: Kind::Audio,
                lang: "eng".into(),
                format: 0,
                rate: 0,
                selected: true,
                weight: 0,
                detail: None,
            }],
            selected: true,
            name: "Audio".into(),
            file_name: "Audio.mkv".into(),
            menu_episode: None,
            angles: 1,
        };
        let out = dir.path().join("Audio.mkv");
        let report = save_title(
            &disc,
            &title,
            &out,
            &RipOptions::default(),
            &AtomicBool::new(false),
            &mut |_| {},
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(report.tracks.len(), 2);
        let bytes = fs::read(out).unwrap();
        for (track, frame) in report.tracks.iter().zip([major, core]) {
            assert_eq!(track.frames, 8);
            assert_eq!(
                bytes.windows(frame.len()).filter(|b| *b == frame).count(),
                8
            );
        }
    }

    #[test]
    fn chapter_alignment_is_bounded_and_keeps_distinct_marks() {
        let marks = vec![
            (0, String::new()),
            (1_000_000_000, String::new()),
            (1_080_000_000, String::new()),
        ];
        let mut a = marks.clone();
        for tick in [0, 54_000, 61_200, 90_000, 97_200] {
            align_key(&marks, &mut a, tick, (25, 1));
        }
        assert_eq!(a[1].0, 680_000_000);
        assert_eq!(a[2].0, 1_080_000_000);
    }

    #[test]
    fn audio_tail_requires_a_matching_delay_and_continuity() {
        assert!(delayed_audio(1010, 1000, 20, 1010, 10));
        for (delay, end) in [
            (10, 1010),
            (20, 980),
            (20, i64::MIN),
            (270001, 1010),
            (0, 1010),
        ] {
            assert!(!delayed_audio(1010, 1000, delay, end, 10));
        }
    }

    #[test]
    fn existing_output_requires_approval_for_that_exact_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Film.mkv");
        let staged = || {
            let mut file = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
            file.write_all(b"new").unwrap();
            file
        };
        let file = staged();
        fs::write(&path, b"existing").unwrap();
        assert!(finish_output(file, &path, &[dir.path().join("Other.mkv")]).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"existing");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        finish_output(staged(), &path, std::slice::from_ref(&path)).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        finish_output(staged(), &dir.path().join("Other.mkv"), &[]).unwrap();
    }

    #[test]
    fn only_decrypted_backups_relocate_root_protection_files() {
        let dir = Path::new("copy");
        assert_eq!(backup_path(dir, "AACS", true), dir.join("AACS_backup"));
        assert_eq!(
            backup_path(dir, "aacs/x/file", true),
            dir.join("AACS_backup/x/file")
        );
        assert_eq!(backup_path(dir, "AACS/file", false), dir.join("AACS/file"));
        assert_eq!(
            backup_path(dir, "BDMV/AACS/file", true),
            dir.join("BDMV/AACS/file")
        );
        assert_eq!(
            backup_path(dir, "AACS_docs/file", true),
            dir.join("AACS_docs/file")
        );
    }

    #[test]
    fn backup_rejects_ambiguous_and_unsafe_names() {
        for name in [
            "", ".", "..", "../other", "a\\b", "C:movie", "clip:ads", "NUL", "com1.txt", "LPT²",
            "clip. ", "clip.", "x\0y",
        ] {
            assert!(!safe_backup_name(name), "{name:?}");
        }
        for name in ["BDMV", "00001.m2ts", "Unit_Key_RO.inf", "日本語"] {
            assert!(safe_backup_name(name), "{name:?}");
        }
    }

    #[test]
    fn backup_protects_existing_files_and_removes_cancelled_output() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("backup-test-{}", std::process::id()));
        fs::create_dir_all(root.parent().unwrap()).unwrap();
        fs::create_dir(&root).unwrap();
        let src = root.join("source");
        let dst = root.join("backup");
        fs::create_dir(&src).unwrap();
        let original = src.join("index.bdmv");
        let copy = dst.join("index.bdmv");
        let payload = b"small test file spanning several reads";
        fs::write(&original, payload).unwrap();
        let mut disc = Disc {
            menu_titles: Vec::new(),
            embedded_title: false,
            cover: None,
            fs: std::sync::Arc::new(crate::vfs::OsFs::new(&src, String::new())),
            kind: bd::DiscKind::Files,
            label: String::new(),
            protection: bd::Protection::default(),
            titles: vec![],
            skipped: vec![],
        };
        let run = |d: &Disc, stop: bool| {
            let (tx, rx) = std::sync::mpsc::channel();
            let cancel = AtomicBool::new(false);
            let opts = RipOptions {
                retry_count: 0,
                buffer_bytes: 7,
                ..Default::default()
            };
            backup_disc(d, &dst, &opts, &cancel, &tx, &|| {
                if stop && copy.exists() {
                    cancel.store(true, AtomicOrdering::Relaxed);
                }
            });
            match rx.try_iter().last() {
                Some(Event::Finished {
                    saved,
                    failed,
                    cancelled,
                }) => (saved, failed, cancelled),
                _ => panic!("backup did not report its result"),
            }
        };
        assert_eq!(run(&disc, false), (0, 1, false));
        disc.kind = bd::DiscKind::UltraHd;
        disc.protection.locked = true;
        assert_eq!(run(&disc, false), (0, 1, false));
        assert!(!dst.exists());
        disc.protection.locked = false;
        assert_eq!(run(&disc, true), (0, 0, true));
        assert!(!copy.exists());
        assert_eq!(run(&disc, false), (1, 0, false));
        assert_eq!(fs::read(&copy).unwrap(), payload);
        fs::write(&original, b"different disc").unwrap();
        assert_eq!(run(&disc, false), (0, 1, false));
        assert_eq!(fs::read(&copy).unwrap(), payload);
        fs::remove_file(original).unwrap();
        fs::remove_file(copy).unwrap();
        fs::remove_dir(src).unwrap();
        fs::remove_dir(dst).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn stamps_wrap() {
        assert_eq!(stamp_diff(100, 40), 60);
        assert_eq!(stamp_diff(5, WRAP - 10), 15);
        assert_eq!(stamp_diff(WRAP - 10, 5), -15);
    }

    /// A reader whose every read fails, to stand in for a disc that cannot be read.
    struct AlwaysFails;
    impl std::io::Read for AlwaysFails {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("bad sector"))
        }
    }
    impl std::io::Seek for AlwaysFails {
        fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
            Ok(0)
        }
    }

    #[test]
    fn read_retry_gives_up_at_once_when_stopped() {
        let mut r = AlwaysFails;
        let mut buf = [0u8; 16];
        let cancel = AtomicBool::new(true);
        let mut log = |_: String| {};
        let start = std::time::Instant::now();
        // With Stop already asked, it must return straight away, not sit through the back-off.
        let out = read_retry(
            &mut r,
            0,
            &mut buf,
            &RipOptions::default(),
            &cancel,
            &mut log,
        );
        assert!(out.is_err());
        assert!(
            start.elapsed() < std::time::Duration::from_secs(1),
            "read_retry ignored Stop"
        );
    }

    #[test]
    fn earliest_frame_comes_out_first() {
        let mut h = BinaryHeap::new();
        for (i, s) in [30i64, 10, 20, 10].iter().enumerate() {
            h.push(Queued {
                sort: *s,
                seq: i as u64,
                track: 0,
                time: *s,
                duration: 0,
                key: false,
                data: vec![],
            });
        }
        let order: Vec<(i64, u64)> = std::iter::from_fn(|| h.pop())
            .map(|q| (q.sort, q.seq))
            .collect();
        assert_eq!(order, vec![(10, 1), (10, 3), (20, 2), (30, 0)]);
    }
}

#[cfg(test)]
mod file_name_tests {
    use super::clean_file_name;

    #[test]
    fn typed_names_are_made_safe() {
        assert_eq!(clean_file_name("Film_t00.mkv", 0), "Film_t00.mkv");
        assert_eq!(clean_file_name("  Film  ", 3), "Film.mkv");
        assert_eq!(clean_file_name("a/b\\c:d*e?.MKV", 1), "a_b_c_d_e_.mkv");
        assert_eq!(clean_file_name("", 7), "title07.mkv");
        assert_eq!(clean_file_name("...", 2), "title02.mkv");
        assert_eq!(clean_file_name(".mkv", 12), "title12.mkv");
        assert_eq!(clean_file_name("con", 0), "_con.mkv");
        assert_eq!(clean_file_name("COM1.mkv", 0), "_COM1.mkv");
        assert_eq!(clean_file_name("LPT².mkv", 0), "_LPT².mkv");
        assert_eq!(clean_file_name("CONOUT$.mkv", 0), "_CONOUT$.mkv");
        assert_eq!(clean_file_name("Concert", 0), "Concert.mkv");
    }
}
