//! Reads the structure of a Blu-ray disc: its playlists (the titles), their parts, chapters
//! and tracks. Written from the publicly documented layout of the BDMV folder.

use crate::bits::{be16, be32};
use crate::codecs::{Codec, Kind, TrackInit};
use crate::ts;
use crate::vfs::DiscFs;
use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::Arc;

/// Playlist times count 45 000 units per second.
pub const TICKS_45K: u64 = 45_000;

#[derive(Clone, Debug, PartialEq)]
pub struct PlayItem {
    /// Path of the stream file on the disc, such as `BDMV/STREAM/00001.m2ts`.
    pub path: String,
    /// Start and end inside the stream file, in 45 kHz units; `None` plays the whole file.
    pub in_time: Option<u32>,
    pub out_time: Option<u32>,
    pub size: u64,
}

#[derive(Clone, Debug)]
pub struct Track {
    pub pid: u16,
    pub codec: Codec,
    pub kind: Kind,
    /// Three-letter code in the form MKV uses, or empty.
    pub lang: String,
    /// Picture format or channel layout code from the playlist (0 = not given).
    pub format: u8,
    /// Frame rate or sample rate code from the playlist (0 = not given).
    pub rate: u8,
    pub selected: bool,
    pub weight: i64,
    /// What a look into the stream itself found; `None` when nothing was found.
    pub detail: Option<TrackInit>,
}

#[derive(Clone, Debug)]
pub struct Title {
    /// Number shown to the person and used in file names, from 0.
    pub index: usize,
    /// Episode suggested from matching on-disc menu strings and playlist order.
    pub menu_episode: Option<u16>,
    /// The playlist or file this title comes from, such as `00800.mpls`.
    pub source: String,
    pub items: Vec<PlayItem>,
    pub duration: u64,
    /// Chapter starts from the beginning of the title, in 45 kHz units.
    pub chapters: Vec<u64>,
    pub size: u64,
    pub tracks: Vec<Track>,
    pub selected: bool,
    pub name: String,
    pub file_name: String,
    /// More than one camera angle on the disc; the first one is saved.
    pub angles: u8,
}

/// Position in the original title list, independent of checkboxes or filenames.
/// Some disc playlists replay short clips for longer than the feature. The
/// scanner counts each backing file once in Title::size. Cap the runtime
/// credited to multi-part playlists at a conservative 1 Mbit/s of distinct
/// media. This is a ranking hint only, never a reason to drop a playlist.
pub fn main_title(titles: &[Title]) -> Option<usize> {
    titles
        .iter()
        .enumerate()
        .max_by_key(|(pos, t)| {
            let video = t.tracks.iter().any(|tr| tr.kind == Kind::Video);
            let duration = if t.items.len() > 1 && t.size != 0 && video {
                t.duration.min(t.size.saturating_mul(TICKS_45K) / 125_000)
            } else {
                t.duration
            };
            (video, duration, t.size, std::cmp::Reverse(*pos))
        })
        .map(|(pos, _)| pos)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Protection {
    /// The disc carries key files for the AACS lock.
    pub aacs_files: bool,
    /// The disc carries a BD+ program.
    pub bdplus_files: bool,
    /// The video itself is still locked.
    pub locked: bool,
}

impl Protection {
    pub fn text(&self) -> String {
        if self.locked {
            let mut s = String::from(if self.aacs_files {
                "AACS"
            } else {
                "Video unreadable"
            });
            if self.bdplus_files {
                s.push_str(" and BD+");
            }
            s.push_str(" (locked)");
            s
        } else if self.aacs_files || self.bdplus_files {
            "Video readable".into()
        } else {
            "None".into()
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum DiscKind {
    BluRay,
    UltraHd,
    Avchd,
    Files,
    Dvd,
    Unknown,
}

impl DiscKind {
    pub fn text(&self) -> &'static str {
        match self {
            DiscKind::BluRay => "Blu-ray disc",
            DiscKind::UltraHd => "Ultra HD Blu-ray disc",
            DiscKind::Avchd => "AVCHD disc",
            DiscKind::Files => "Video files",
            DiscKind::Dvd => "DVD",
            DiscKind::Unknown => "Unknown",
        }
    }
}

pub struct Disc {
    pub embedded_title: bool,
    pub menu_titles: Vec<String>,
    pub cover: Option<Arc<crate::movie::Cover>>,
    pub fs: Arc<dyn DiscFs>,
    pub kind: DiscKind,
    pub label: String,
    pub protection: Protection,
    pub titles: Vec<Title>,
    /// Playlists left out, with the reason, for the log.
    pub skipped: Vec<String>,
}

/// A playlist as stored on the disc.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Playlist {
    pub items: Vec<RawItem>,
    /// (index of the part, time inside its stream file)
    pub marks: Vec<(u16, u32)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RawItem {
    pub clip: String,
    pub in_time: u32,
    pub out_time: u32,
    pub angles: u8,
    pub streams: Vec<RawStream>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RawStream {
    pub pid: u16,
    pub coding: u8,
    pub format: u8,
    pub rate: u8,
    pub lang: String,
}

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

/// One stream entry of a playlist's stream table. Returns the stream (only when it lives in
/// the main stream file) and the position after the entry.
fn parse_stream(b: &[u8], at: usize) -> Option<(Option<RawStream>, usize)> {
    let len1 = *b.get(at)? as usize;
    let entry = at + 1;
    let kind = *b.get(entry)?;
    let pid = match kind {
        1 => Some(be16(b, entry + 1)?),
        _ => None,
    };
    let attr = entry + len1;
    let len2 = *b.get(attr)? as usize;
    let a = attr + 1;
    let next = a + len2;
    if next > b.len() {
        return None;
    }
    let coding = *b.get(a)?;
    let mut s = RawStream {
        pid: pid.unwrap_or(0),
        coding,
        ..Default::default()
    };
    let lang_at = match Codec::from_stream_type(coding) {
        Codec::Pgs | Codec::Ig => Some(a + 1),
        Codec::TextSub => Some(a + 2),
        c if c.kind().is_some() => {
            let fr = *b.get(a + 1)?;
            s.format = fr >> 4;
            s.rate = fr & 0x0f;
            if c.kind() == Some(Kind::Audio) {
                Some(a + 2)
            } else {
                None
            }
        }
        _ => None,
    };
    if let Some(l) = lang_at {
        if let Some(code) = b.get(l..l + 3) {
            s.lang = crate::lang::normalize(&String::from_utf8_lossy(code));
        }
    }
    Some((pid.map(|_| s), next))
}

/// Reads a playlist file (`*.mpls`).
pub fn parse_mpls(b: &[u8]) -> io::Result<Playlist> {
    if b.len() < 40 || &b[0..4] != b"MPLS" {
        return Err(bad("not a playlist file"));
    }
    let list_at = be32(b, 8).ok_or_else(|| bad("short playlist"))? as usize;
    let marks_at = be32(b, 12).ok_or_else(|| bad("short playlist"))? as usize;
    let count = be16(b, list_at + 6).ok_or_else(|| bad("playlist table is cut off"))? as usize;
    let mut pl = Playlist::default();
    let mut at = list_at + 10;
    for _ in 0..count {
        let len = be16(b, at).ok_or_else(|| bad("playlist part is cut off"))? as usize;
        let body = b
            .get(at + 2..at + 2 + len)
            .ok_or_else(|| bad("playlist part is cut off"))?;
        if body.len() < 32 {
            return Err(bad("playlist part is too short"));
        }
        let mut item = RawItem {
            clip: String::from_utf8_lossy(&body[0..5]).into_owned(),
            in_time: be32(body, 12).unwrap(),
            out_time: be32(body, 16).unwrap(),
            angles: 1,
            streams: Vec::new(),
        };
        if !item.clip.bytes().all(|c| c.is_ascii_alphanumeric()) {
            return Err(bad("playlist names a stream file with odd characters"));
        }
        let multi_angle = (body[10] >> 4) & 1 == 1;
        let mut stn = 32;
        if multi_angle {
            let n = *body.get(32).ok_or_else(|| bad("angle table is cut off"))? as usize;
            item.angles = n.max(1) as u8;
            stn = 34 + n.saturating_sub(1) * 10;
        }
        // Stream table: counts, then one entry per stream.
        if let (Some(_len), Some(counts)) = (be16(body, stn), body.get(stn + 4..stn + 16)) {
            // Only the primary video, primary audio and presentation-graphics (subtitle)
            // streams are used, and they sit first in the table in that order. The categories
            // after them (interactive graphics, secondary audio/video, picture-in-picture
            // subtitles) are skipped, so only these three counts are walked.
            let (video, audio, pg) = (counts[0] as usize, counts[1] as usize, counts[2] as usize);
            let mut p = stn + 16;
            for _ in 0..video + audio + pg {
                match parse_stream(body, p) {
                    Some((s, next)) => {
                        if let Some(s) = s {
                            item.streams.push(s);
                        }
                        p = next;
                    }
                    None => break,
                }
            }
        }
        pl.items.push(item);
        at += 2 + len;
    }
    if marks_at != 0 {
        if let Some(n) = be16(b, marks_at + 4) {
            for i in 0..n as usize {
                let m = marks_at + 6 + i * 14;
                let Some(e) = b.get(m..m + 14) else { break };
                // Type 1 is a chapter start.
                if e[1] == 1 {
                    pl.marks.push((be16(e, 2).unwrap(), be32(e, 4).unwrap()));
                }
            }
        }
    }
    Ok(pl)
}

/// Whether a stream file is still locked. A locked file keeps only the first 16 bytes of every
/// 6144-byte unit readable, so the packet rhythm inside the unit is gone.
pub fn stream_is_locked(fs: &dyn DiscFs, path: &str) -> io::Result<bool> {
    let data = fs.read_all(path, 6144 * 4)?;

    if let Some((size, at)) = ts::detect_layout(&data) {
        return Ok(data[at..]
            .chunks(size)
            .any(|p| p.len() >= 4 && p[0] == 0x47 && p[3] & 0xc0 != 0));
    }
    if data.len() >= 6144 && data[4] == 0x47 && data[0] & 0xc0 != 0 {
        return Ok(true);
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "cannot verify transport packets",
    ))
}

pub fn format_duration(ticks_45k: u64) -> String {
    let s = ticks_45k / TICKS_45K;
    format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
}

pub fn format_size(bytes: u64) -> String {
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else {
        format!("{:.1} KB", b / 1024.0)
    }
}

pub fn video_format_text(code: u8) -> &'static str {
    match code {
        1 => "480i",
        2 => "576i",
        3 => "480p",
        4 => "1080i",
        5 => "720p",
        6 => "1080p",
        7 => "576p",
        8 => "2160p",
        _ => "",
    }
}

/// Frames per second for a playlist rate code, as a fraction.
pub fn video_rate(code: u8) -> Option<(u32, u32)> {
    Some(match code {
        1 => (24000, 1001),
        2 => (24, 1),
        3 => (25, 1),
        4 => (30000, 1001),
        6 => (50, 1),
        7 => (60000, 1001),
        _ => return None,
    })
}

pub fn audio_format_text(code: u8) -> &'static str {
    match code {
        1 => "Mono",
        3 => "Stereo",
        6 => "Surround",
        12 => "Stereo + surround",
        _ => "",
    }
}

pub struct ScanOptions {
    pub keys_path: String,
    pub min_title_seconds: u32,
    pub preferred_lang: String,
    pub selection_rule: String,
    pub name_template: String,
}

/// The suggested file name (without ending) for one title, from the file name pattern. The
/// pattern words are explained in `names.rs`. Whatever the pattern gives is made safe for
/// Windows as a last step.
pub fn file_name_from_template(
    template: &str,
    disc_name: &str,
    title_index: usize,
    source: &str,
) -> String {
    let facts = crate::names::NameFacts {
        name: disc_name,
        index: title_index,
        source,
        ..Default::default()
    };
    let name = crate::names::suggest(template, &facts);
    let mut clean: String = name
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    clean = clean.trim().trim_end_matches('.').to_string();
    if clean.is_empty() {
        clean = format!("title{title_index:02}");
    }
    clean
}

/// Gives titles that share a suggested name a number, then adds the `.mkv` ending.
pub fn name_titles(titles: &mut [Title]) {
    let mut names: Vec<(usize, String)> = titles
        .iter()
        .map(|t| (t.index, t.file_name.clone()))
        .collect();
    crate::names::make_unique(&mut names);
    for (t, (_, n)) in titles.iter_mut().zip(names) {
        t.file_name = format!("{n}.mkv");
    }
}

type TrackProbe<'a> = dyn FnMut(&dyn DiscFs, &str, &[(u16, Codec)]) -> HashMap<u16, TrackInit> + 'a;

/// Runs the selection rule over a title's tracks and puts them in saving order.
pub fn apply_selection(tracks: &mut [Track], rule: &str, preferred: &str) -> Result<(), String> {
    let snapshot: Vec<(Kind, String, u32)> = tracks
        .iter()
        .map(|t| (t.kind, t.lang.clone(), channels_of(t)))
        .collect();
    // The first video track stays ticked without asking the rule. On Blu-ray playlists video
    // comes first, but tracks built from a program map can list video later, so its real
    // position is found rather than assumed to be index 0.
    let first_video = tracks.iter().position(|t| t.kind == Kind::Video);
    for (i, t) in tracks.iter_mut().enumerate() {
        if Some(i) == first_video {
            // The first video track stays ticked and the rule is not asked. A stream this
            // version cannot save is never ticked.
            t.selected = t.codec.can_save();
            t.weight = 0;
            continue;
        }
        let same = snapshot
            .iter()
            .filter(|(k, l, _)| *k == t.kind && *l == t.lang)
            .count();
        let have_multi = t.kind == Kind::Audio
            && snapshot[i].2 <= 2
            && snapshot
                .iter()
                .any(|(k, l, c)| *k == Kind::Audio && *l == t.lang && *c > 2);
        let facts = crate::select::Facts {
            kind: t.kind,
            codec: t.codec,
            lang: t.lang.clone(),
            channels: snapshot[i].2,
            forced: false,
            special: false,
            single: same == 1,
            have_multi,
        };
        // Any other video track starts unticked; sound and subtitles start ticked.
        let o = crate::select::apply_from(rule, &facts, preferred, t.kind != Kind::Video)?;
        t.selected = o.selected && t.codec.can_save();
        t.weight = o.weight;
    }
    let order = |k: Kind| match k {
        Kind::Video => 0,
        Kind::Audio => 1,
        Kind::Subtitle => 2,
    };
    tracks.sort_by_key(|t| (order(t.kind), t.weight));
    Ok(())
}

pub fn channels_of(t: &Track) -> u32 {
    if let Some(a) = t.detail.as_ref().and_then(|d| d.audio.as_ref()) {
        return a.channels;
    }
    match t.format {
        1 => 1,
        3 => 2,
        6 | 12 => 6,
        _ => 0,
    }
}

fn find_dir(fs: &dyn DiscFs, parent: &str, name: &str) -> Option<String> {
    let e = fs
        .list(parent)
        .ok()?
        .into_iter()
        .find(|e| e.is_dir && e.name.eq_ignore_ascii_case(name))?;
    Some(if parent.is_empty() {
        e.name
    } else {
        format!("{parent}/{}", e.name)
    })
}

fn find_file(fs: &dyn DiscFs, parent: &str, names: &[&str]) -> Option<String> {
    let list = fs.list(parent).ok()?;
    for n in names {
        if let Some(e) = list
            .iter()
            .find(|e| !e.is_dir && e.name.eq_ignore_ascii_case(n))
        {
            return Some(if parent.is_empty() {
                e.name.clone()
            } else {
                format!("{parent}/{}", e.name)
            });
        }
    }
    None
}

/// What kind of disc a source is, without reading its titles.
pub fn identify(fs: &dyn DiscFs) -> (DiscKind, Option<String>) {
    let root = if find_file(fs, "", &["index.bdmv", "INDEX.BDM"]).is_some() {
        Some(String::new())
    } else {
        find_dir(fs, "", "BDMV")
    };
    if let Some(root) = root {
        if let Some(index) = find_file(fs, &root, &["index.bdmv", "INDEX.BDM"]) {
            let head = fs.read_all(&index, 8).unwrap_or_default();
            let kind = if index.to_ascii_uppercase().ends_with(".BDM") {
                DiscKind::Avchd
            } else if head.get(4..8) == Some(b"0300") {
                DiscKind::UltraHd
            } else {
                DiscKind::BluRay
            };
            return (kind, Some(root));
        }
        if find_dir(fs, &root, "PLAYLIST").is_some() {
            return (DiscKind::BluRay, Some(root));
        }
    }
    if find_dir(fs, "", "VIDEO_TS").is_some() || find_file(fs, "", &["VIDEO_TS.IFO"]).is_some() {
        return (DiscKind::Dvd, None);
    }
    (DiscKind::Unknown, None)
}

pub fn check_protection(
    fs: &dyn DiscFs,
    bdmv_root: &str,
    sample_stream: Option<&str>,
) -> Protection {
    let mut p = Protection::default();
    // The key folders sit beside the BDMV folder.
    let beside = match bdmv_root.rfind('/') {
        Some(i) => &bdmv_root[..i],
        None => "",
    };
    for base in [beside, bdmv_root] {
        if let Some(aacs) = find_dir(fs, base, "AACS") {
            if find_file(fs, &aacs, &["Unit_Key_RO.inf", "MKB_RO.inf", "MKB_RW.inf"]).is_some() {
                p.aacs_files = true;
            }
        }
        if let Some(svm) = find_dir(fs, base, "BDSVM") {
            if fs
                .list(&svm)
                .map(|l| l.iter().any(|e| !e.is_dir))
                .unwrap_or(false)
            {
                p.bdplus_files = true;
            }
        }
    }
    if let Some(s) = sample_stream {
        p.locked = stream_is_locked(fs, s).unwrap_or(true);
    } else {
        p.locked = p.aacs_files || p.bdplus_files;
    }
    p
}

/// Reads all titles of a Blu-ray disc. `probe` looks into a stream file and returns what it
/// found per stream id; `log` receives lines for the log window.
pub fn scan_bluray(
    fs: Arc<dyn DiscFs>,
    opts: &ScanOptions,
    probe: &mut TrackProbe<'_>,
    log: &mut dyn FnMut(String),
) -> Result<Disc, String> {
    let (kind, root) = identify(fs.as_ref());
    if kind == DiscKind::Dvd {
        return Err("This is a DVD. This version reads Blu-ray discs, Blu-ray folders and image files; DVDs are not supported yet.".into());
    }
    let root = root.ok_or("No Blu-ray structure was found here (there is no BDMV folder).")?;
    let (label, cover, embedded_title) = crate::movie::read(&*fs, &root, &opts.preferred_lang);
    let playlist_dir =
        find_dir(fs.as_ref(), &root, "PLAYLIST").ok_or("The disc has no PLAYLIST folder.")?;
    let stream_dir =
        find_dir(fs.as_ref(), &root, "STREAM").ok_or("The disc has no STREAM folder.")?;
    let streams: HashMap<String, (String, u64)> = fs
        .list(&stream_dir)
        .map_err(|e| format!("Cannot read the STREAM folder: {e}"))?
        .into_iter()
        .filter(|e| !e.is_dir)
        .filter_map(|e| {
            let upper = e.name.to_ascii_uppercase();
            let (stem, ext) = upper.rsplit_once('.')?;
            if ext == "M2TS" || ext == "MTS" {
                Some((
                    stem.to_string(),
                    (format!("{stream_dir}/{}", e.name), e.size),
                ))
            } else {
                None
            }
        })
        .collect();
    let mut lists: Vec<_> = fs
        .list(&playlist_dir)
        .map_err(|e| format!("Cannot read the PLAYLIST folder: {e}"))?
        .into_iter()
        .filter(|e| {
            !e.is_dir
                && (e.name.to_ascii_uppercase().ends_with(".MPLS")
                    || e.name.to_ascii_uppercase().ends_with(".MPL"))
        })
        .collect();
    lists.sort_by_key(|e| e.name.to_ascii_uppercase());
    log(format!(
        "Found {} playlists and {} stream files.",
        lists.len(),
        streams.len()
    ));

    let mut titles: Vec<Title> = Vec::new();
    let mut skipped = Vec::new();
    let mut seen: Vec<Vec<(String, u32, u32)>> = Vec::new();
    let min_ticks = opts.min_title_seconds as u64 * TICKS_45K;
    for e in &lists {
        let path = format!("{playlist_dir}/{}", e.name);
        let data = match fs.read_all(&path, 16 * 1024 * 1024) {
            Ok(d) => d,
            Err(err) => {
                skipped.push(format!("{}: cannot be read ({err})", e.name));
                continue;
            }
        };
        let pl = match parse_mpls(&data) {
            Ok(p) => p,
            Err(err) => {
                skipped.push(format!("{}: {err}", e.name));
                continue;
            }
        };
        if pl.items.is_empty() {
            skipped.push(format!("{}: empty", e.name));
            continue;
        }
        let duration: u64 = pl
            .items
            .iter()
            .map(|i| i.out_time.saturating_sub(i.in_time) as u64)
            .sum();
        if duration < min_ticks {
            skipped.push(format!(
                "{}: {} is shorter than the minimum of {} seconds",
                e.name,
                format_duration(duration),
                opts.min_title_seconds
            ));
            continue;
        }
        let key: Vec<(String, u32, u32)> = pl
            .items
            .iter()
            .map(|i| (i.clip.clone(), i.in_time, i.out_time))
            .collect();
        if seen.contains(&key) {
            skipped.push(format!("{}: same content as an earlier title", e.name));
            continue;
        }
        let mut items = Vec::new();
        let mut missing = None;
        for i in &pl.items {
            match streams.get(&i.clip.to_ascii_uppercase()) {
                Some((p, size)) => items.push(PlayItem {
                    path: p.clone(),
                    in_time: Some(i.in_time),
                    out_time: Some(i.out_time),
                    size: *size,
                }),
                None => {
                    missing = Some(i.clip.clone());
                    break;
                }
            }
        }
        if let Some(m) = missing {
            skipped.push(format!("{}: stream file {m} is not on the disc", e.name));
            continue;
        }
        seen.push(key);
        // Chapter times from the start of the title.
        let mut starts = Vec::with_capacity(pl.items.len());
        let mut acc = 0u64;
        for i in &pl.items {
            starts.push(acc);
            acc += i.out_time.saturating_sub(i.in_time) as u64;
        }
        let mut chapters: Vec<u64> = pl
            .marks
            .iter()
            .filter_map(|&(item, time)| {
                let i = pl.items.get(item as usize)?;
                let inside = (time as u64).checked_sub(i.in_time as u64)?;
                if time > i.out_time {
                    return None;
                }
                Some(starts[item as usize] + inside)
            })
            .collect();
        chapters.sort_unstable();
        chapters.dedup();
        let mut size = 0;
        let mut counted: Vec<&str> = Vec::new();
        for i in &items {
            if !counted.contains(&i.path.as_str()) {
                counted.push(&i.path);
                size += i.size;
            }
        }
        let tracks: Vec<Track> = pl.items[0]
            .streams
            .iter()
            .filter_map(|s| {
                let codec = Codec::from_stream_type(s.coding);
                Some(Track {
                    pid: s.pid,
                    codec,
                    kind: codec.kind()?,
                    lang: s.lang.clone(),
                    format: s.format,
                    rate: s.rate,
                    selected: false,
                    weight: 0,
                    detail: None,
                })
            })
            .collect();
        // Ignore a terminal navigation stop in the final half second of
        // an HEVC playlist. Keep scan and export chapter counts consistent.
        if tracks.iter().any(|t| t.codec == Codec::Hevc)
            && chapters.len() > 1
            && chapters
                .last()
                .is_some_and(|&c| duration.saturating_sub(c) < TICKS_45K / 2)
        {
            chapters.pop();
        }
        let angles = pl.items.iter().map(|i| i.angles).max().unwrap_or(1);
        titles.push(Title {
            menu_episode: None,
            index: titles.len(),
            source: e.name.clone(),
            items,
            duration,
            chapters,
            size,
            tracks,
            selected: true,
            name: String::new(),
            file_name: String::new(),
            angles,
        });
    }

    // The lock check looks at the longest title and also at the biggest stream file, so a disc
    // whose titles were all left out is still recognised as locked.
    let largest = streams
        .values()
        .max_by_key(|(_, size)| *size)
        .map(|(path, _)| path.clone());
    let sample = titles
        .iter()
        .max_by_key(|t| t.duration)
        .and_then(|t| t.items.first())
        .map(|i| i.path.clone())
        .or_else(|| largest.clone());
    let mut protection = check_protection(fs.as_ref(), &root, sample.as_deref());
    if !protection.locked {
        if let Some(l) = largest.as_ref().filter(|l| Some(*l) != sample.as_ref()) {
            protection.locked = stream_is_locked(fs.as_ref(), l).unwrap_or(true);
        }
    }

    if protection.bdplus_files && protection.aacs_files {
        log("BD+ processing is unavailable. Playback cannot be verified.".into());
        protection.locked = true;
    }
    if protection.locked {
        log(
            "Could not verify readable video. Check the drive and the disc keys before saving."
                .into(),
        );
    } else if fs.decrypted() {
        log("Video sample passed the packet check. Every protected unit will be checked while copying.".into());
    }

    // Look into the first stream file of each title for the facts the playlist does not give.
    let mut cache: HashMap<String, HashMap<u16, TrackInit>> = HashMap::new();
    for t in titles.iter_mut() {
        if !protection.locked {
            let first = t.items[0].path.clone();
            if t.tracks.is_empty() {
                // No stream table in the playlist: use the file's own program table.
                for s in probe_program_table(fs.as_ref(), &first) {
                    let codec = Codec::from_stream_type(s.stream_type);
                    if let Some(kind) = codec.kind() {
                        t.tracks.push(Track {
                            pid: s.pid,
                            codec,
                            kind,
                            lang: crate::lang::normalize(&s.lang),
                            format: 0,
                            rate: 0,
                            selected: false,
                            weight: 0,
                            detail: None,
                        });
                    }
                }
            }
            let wanted: Vec<(u16, Codec)> = t.tracks.iter().map(|x| (x.pid, x.codec)).collect();
            let found = cache
                .entry(first.clone())
                .or_insert_with(|| probe(fs.as_ref(), &first, &wanted));
            for tr in t.tracks.iter_mut() {
                tr.detail = found.get(&tr.pid).cloned();
            }
        }
        apply_selection(&mut t.tracks, &opts.selection_rule, &opts.preferred_lang)?;
        t.name = if label.is_empty() {
            format!("Title {}", t.index + 1)
        } else {
            label.clone()
        };
    }
    let menu_titles = crate::episodes::read_menu(fs.as_ref(), &root, &label, &mut titles);
    crate::movie::rename(&mut titles, &label, &opts.name_template);
    Ok(Disc {
        menu_titles,
        embedded_title,
        cover,
        fs,
        kind,
        label,
        protection,
        titles,
        skipped,
    })
}

/// The streams a transport stream file announces about itself.
pub fn probe_program_table(fs: &dyn DiscFs, path: &str) -> Vec<ts::PmtStream> {
    let Ok(data) = fs.read_all(path, 4 * 1024 * 1024) else {
        return Vec::new();
    };
    let mut d = ts::Demux::new(Some(Vec::new()));
    let mut out = Vec::new();
    d.feed(&data, &mut out);
    d.streams
}

/// First and last time stamp of a stream file (90 kHz units), for files without a playlist.
pub fn measure_file(fs: &dyn DiscFs, path: &str) -> io::Result<Option<(i64, i64)>> {
    let size = fs.size(path)?;
    let mut f = fs.open(path)?;
    let window = 8u64 * 1024 * 1024;
    let mut first = None;
    let mut last = None;
    for (start, want_first) in [
        (0u64, true),
        (size.saturating_sub(window) / 192 * 192, false),
    ] {
        f.seek(SeekFrom::Start(start))?;
        let mut buf = Vec::new();
        f.as_mut().take(window).read_to_end(&mut buf)?;
        let mut d = ts::Demux::new(None);
        let mut out = Vec::new();
        d.feed(&buf, &mut out);
        d.flush(&mut out);
        let stamps = out.iter().filter_map(|p| p.pts);
        if want_first {
            first = stamps.min();
        } else {
            last = stamps.max();
        }
    }
    Ok(match (first, last) {
        (Some(a), Some(b)) if b >= a => Some((a, b)),
        // The clock wrapped around inside the file.
        (Some(a), Some(b)) => Some((a, b + (1i64 << 33))),
        _ => None,
    })
}

/// Builds the title list for loose video files (`.m2ts`, `.mts`, `.ts`) in one folder.
pub fn scan_files(
    fs: Arc<dyn DiscFs>,
    names: &[String],
    opts: &ScanOptions,
    probe: &mut TrackProbe<'_>,
    log: &mut dyn FnMut(String),
) -> Result<Disc, String> {
    let mut titles = Vec::new();
    let mut skipped = Vec::new();
    let mut locked = false;
    for name in names {
        let size = fs.size(name).map_err(|e| format!("{name}: {e}"))?;
        let protected = match stream_is_locked(fs.as_ref(), name) {
            Ok(locked) => locked,
            Err(e) => {
                skipped.push(format!("{name}: cannot verify video ({e})"));
                continue;
            }
        };
        if protected {
            locked = true;
            skipped.push(format!("{name}: the file is locked (copy-protected)"));
            continue;
        }
        let streams = probe_program_table(fs.as_ref(), name);
        if streams.is_empty() {
            skipped.push(format!("{name}: not a transport stream video file"));
            continue;
        }
        let mut tracks: Vec<Track> = streams
            .iter()
            .filter_map(|s| {
                let codec = Codec::from_stream_type(s.stream_type);
                Some(Track {
                    pid: s.pid,
                    codec,
                    kind: codec.kind()?,
                    lang: crate::lang::normalize(&s.lang),
                    format: 0,
                    rate: 0,
                    selected: false,
                    weight: 0,
                    detail: None,
                })
            })
            .collect();
        let wanted: Vec<(u16, Codec)> = tracks.iter().map(|x| (x.pid, x.codec)).collect();
        let found = probe(fs.as_ref(), name, &wanted);
        for t in tracks.iter_mut() {
            t.detail = found.get(&t.pid).cloned();
        }
        apply_selection(&mut tracks, &opts.selection_rule, &opts.preferred_lang)?;
        let duration = match measure_file(fs.as_ref(), name) {
            Ok(Some((a, b))) => ((b - a) / 2) as u64,
            _ => 0,
        };
        let stem = name
            .rsplit_once('.')
            .map(|(s, _)| s)
            .unwrap_or(name)
            .to_string();
        log(format!(
            "{name}: {} tracks, {}",
            tracks.len(),
            format_duration(duration)
        ));
        titles.push(Title {
            menu_episode: None,
            index: titles.len(),
            source: name.clone(),
            items: vec![PlayItem {
                path: name.clone(),
                in_time: None,
                out_time: None,
                size,
            }],
            duration,
            chapters: Vec::new(),
            size,
            tracks,
            selected: true,
            name: stem.clone(),
            file_name: file_name_from_template("{NAME}", &stem, titles.len(), ""),
            angles: 1,
        });
    }
    name_titles(&mut titles);
    Ok(Disc {
        menu_titles: Vec::new(),
        embedded_title: false,
        cover: None,
        fs,
        kind: DiscKind::Files,
        label: String::new(),
        protection: Protection {
            locked: locked && titles.is_empty(),
            ..Default::default()
        },
        titles,
        skipped,
    })
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Builds a playlist file with the given parts `(clip, in, out)`, one video and one audio
    /// stream, and chapter marks `(part, time)`.
    pub fn build_mpls(items: &[(&str, u32, u32)], marks: &[(u16, u32)]) -> Vec<u8> {
        let mut list = Vec::new();
        list.extend_from_slice(&[0, 0]);
        list.extend_from_slice(&(items.len() as u16).to_be_bytes());
        list.extend_from_slice(&[0, 0]);
        for (clip, i, o) in items {
            let mut it = Vec::new();
            it.extend_from_slice(clip.as_bytes());
            it.extend_from_slice(b"M2TS");
            it.extend_from_slice(&[0, 1, 0]);
            it.extend_from_slice(&i.to_be_bytes());
            it.extend_from_slice(&o.to_be_bytes());
            it.extend_from_slice(&[0; 12]);
            // Stream table.
            let mut stn = vec![0, 0, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            stn.extend_from_slice(&[9, 1, 0x10, 0x11, 0, 0, 0, 0, 0, 0, 5, 0x1b, 0x61, 0, 0, 0]);
            stn.extend_from_slice(&[
                9, 1, 0x11, 0x00, 0, 0, 0, 0, 0, 0, 5, 0x81, 0x61, b'd', b'e', b'u',
            ]);
            stn.extend_from_slice(&[
                9, 1, 0x12, 0x00, 0, 0, 0, 0, 0, 0, 5, 0x90, b'e', b'n', b'g', 0,
            ]);
            it.extend_from_slice(&(stn.len() as u16).to_be_bytes());
            it.extend_from_slice(&stn);
            list.extend_from_slice(&(it.len() as u16).to_be_bytes());
            list.extend_from_slice(&it);
        }
        let mut b = Vec::new();
        b.extend_from_slice(b"MPLS0200");
        let list_at = 40u32;
        let marks_at = list_at + 4 + list.len() as u32;
        b.extend_from_slice(&list_at.to_be_bytes());
        b.extend_from_slice(&marks_at.to_be_bytes());
        b.resize(40, 0);
        b.extend_from_slice(&(list.len() as u32).to_be_bytes());
        b.extend_from_slice(&list);
        b.extend_from_slice(&((2 + marks.len() * 14) as u32).to_be_bytes());
        b.extend_from_slice(&(marks.len() as u16).to_be_bytes());
        for (item, time) in marks {
            b.extend_from_slice(&[0, 1]);
            b.extend_from_slice(&item.to_be_bytes());
            b.extend_from_slice(&time.to_be_bytes());
            b.extend_from_slice(&[0xff, 0xff, 0, 0, 0, 0]);
        }
        b
    }

    #[test]
    fn playlist_fields() {
        let b = build_mpls(
            &[("00001", 1000, 46000), ("00002", 500, 90500)],
            &[(0, 1000), (1, 45500)],
        );
        let pl = parse_mpls(&b).unwrap();
        assert_eq!(pl.items.len(), 2);
        assert_eq!(pl.items[1].clip, "00002");
        assert_eq!((pl.items[1].in_time, pl.items[1].out_time), (500, 90500));
        assert_eq!(pl.items[0].streams.len(), 3);
        let a = &pl.items[0].streams[1];
        assert_eq!(
            (a.pid, a.coding, a.format, a.rate, a.lang.as_str()),
            (0x1100, 0x81, 6, 1, "ger")
        );
        let v = &pl.items[0].streams[0];
        assert_eq!((v.pid, v.coding, v.format, v.rate), (0x1011, 0x1b, 6, 1));
        assert_eq!(pl.items[0].streams[2].lang, "eng");
        assert_eq!(pl.marks, vec![(0, 1000), (1, 45500)]);
    }

    #[test]
    fn cut_playlists_do_not_panic() {
        let b = build_mpls(&[("00001", 0, 45000)], &[(0, 0)]);
        for n in 0..b.len() {
            let _ = parse_mpls(&b[..n]);
        }
        let mut junk = b.clone();
        for i in (40..junk.len()).step_by(3) {
            junk[i] = 0xff;
            let _ = parse_mpls(&junk);
        }
    }

    #[test]
    fn which_tracks_start_ticked() {
        let track = |codec: Codec, kind: Kind, lang: &str| Track {
            pid: 0,
            codec,
            kind,
            lang: lang.into(),
            format: 0,
            rate: 0,
            selected: false,
            weight: 0,
            detail: None,
        };
        let fresh = || {
            vec![
                track(Codec::H264, Kind::Video, ""),
                track(Codec::H264, Kind::Video, "eng"),
                track(Codec::Ac3, Kind::Audio, "eng"),
                track(Codec::Pgs, Kind::Subtitle, "fre"),
            ]
        };
        let ticks = |rule: &str, preferred: &str| {
            let mut t = fresh();
            apply_selection(&mut t, rule, preferred).unwrap();
            t.iter().map(|x| x.selected).collect::<Vec<bool>>()
        };
        // With no rule at all: the first video and all sound and subtitles are ticked, a
        // second video track is not.
        assert_eq!(ticks("", ""), [true, false, true, true]);
        // The first video track stays ticked even when the rule unticks everything.
        assert_eq!(ticks("-sel:all", ""), [true, false, false, false]);
        // The rule can tick a second video track.
        assert_eq!(ticks("-sel:all,+sel:video", ""), [true, true, false, false]);
        // The default rule with a preferred language keeps that language only. Language
        // words say nothing about video, so only the first video track is ticked.
        let default_rule = "-sel:all,+sel:(favlang|nolang),-sel:mvcvideo,=100:all,-10:favlang";
        assert_eq!(ticks(default_rule, "eng"), [true, false, true, false]);
        // A second-eye 3D stream cannot be saved and is never ticked, even in first place.
        let mut t = vec![
            track(Codec::Mvc, Kind::Video, ""),
            track(Codec::Ac3, Kind::Audio, "eng"),
        ];
        apply_selection(&mut t, "+sel:all", "").unwrap();
        assert!(!t[0].selected && t[1].selected);
    }

    #[test]
    fn file_names() {
        let t = "{NAME1}{-:CMNT1}{-:DT}{title:+DFLT}{_t:N2}";
        assert_eq!(
            file_name_from_template(t, "MY_DISC", 3, "00003.mpls"),
            "MY_DISC_t03"
        );
        assert_eq!(file_name_from_template(t, "", 0, ""), "title_t00");
        assert_eq!(
            file_name_from_template("{NAME1}", "a/b:c<d>e", 0, ""),
            "a_b-c_d_e"
        );
        assert_eq!(
            file_name_from_template("{SN}", "x", 0, "00800.mpls"),
            "00800"
        );
    }

    #[test]
    fn sizes_and_times() {
        assert_eq!(format_duration(45000 * 3725), "1:02:05");
        assert_eq!(format_size(1536 * 1024 * 1024), "1.5 GB");
    }
}
