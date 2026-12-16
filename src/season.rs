//! Copy compatible MKV episodes into one indexed timeline without re-encoding.
use super::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use crate::track_menu::Row;
#[derive(Clone)]
pub struct Plan {
    playlist_only: bool,
    pub rows: Vec<Row>,
    pub items: Vec<Arc<Episode>>,
    template: usize,
    maps: Vec<BTreeMap<u64, u64>>,
    headers: Vec<Option<Vec<u8>>>,
    pub gaps: Vec<String>,
}
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Selection {
    Unresolved,
    NoIntro,
    Remove(usize, usize),
}

struct Track {
    num: u64,
    row: Option<Row>,
    signature: Vec<u8>,
    hevc: Option<Vec<u8>>,
}
fn tracks(ep: &Episode) -> io::Result<Vec<Track>> {
    let mut tracks = Vec::new();
    fields(&ep.tracks, |id, entry| {
        if id != 0xae {
            return Ok(());
        }
        let mut num = 0;
        let mut hevc = false;
        let mut lang = String::new();
        let mut codec = String::new();
        fields(entry, |k, v| {
            match k {
                0xd7 => num = uint(v)?,
                0x86 => {
                    hevc = v == b"V_MPEGH/ISO/HEVC";
                    codec = String::from_utf8_lossy(&v[..v.len().min(48)]).into_owned();
                }
                0x22b59c => lang = String::from_utf8_lossy(&v[..v.len().min(12)]).into_owned(),
                _ => (),
            }
            Ok(())
        })?;
        let mut config = None;
        let mut signature = vec![];
        fields(entry, |k, v| {
            match k {
                0xd7 | 0x73c5 | 0xbf => (),
                0x63a2 if hevc => {
                    if v.len() < 23 || v[0] != 1 || v[21] & 3 != 3 {
                        return Err(bad("Unsupported HEVC decoder configuration."));
                    }
                    signature.extend(el(k, &v[..22]));
                    config = Some(v.to_vec());
                }
                _ => signature.extend(el(k, v)),
            }
            Ok(())
        })?;
        let mut row = Row::new(num, ep.kinds[&num] == Kind::Audio, &lang, &codec);
        row.default = true;
        fields(entry, |k, v| {
            match k {
                0x536e => row.title = String::from_utf8_lossy(&v[..v.len().min(128)]).into_owned(),
                0x88 => row.default = uint(v)? != 0,
                0x55aa => row.forced = uint(v)? != 0,
                0x55ae => row.original |= uint(v)? != 0,
                0x55af => row.commentary = uint(v)? != 0,
                0xe1 => fields(v, |key, val| {
                    if key == 0x9f {
                        row.channels = uint(val)? as u32
                    }
                    Ok(())
                })?,
                _ => (),
            }
            Ok(())
        })?;
        tracks.push(Track {
            num,
            row: (num != ep.video).then_some(row),
            signature,
            hevc: config,
        });
        Ok(())
    })?;
    Ok(tracks)
}
// MKVCraft writes parameter sets into HEVC keyframes. At a configuration
// change require the new sets in the actual stream before the first slice.
pub(super) fn check_headers(mut block: &[u8], config: &[u8]) -> io::Result<()> {
    let invalid = || bad("HEVC parameters changed without a self-contained restart frame.");
    let mut sets = BTreeSet::new();
    while block.len() >= 6 {
        let n = u32::from_be_bytes(block[..4].try_into().unwrap()) as usize;
        let (nal, rest) = block[4..].split_at_checked(n).ok_or_else(invalid)?;
        let ty = (nal.first().ok_or_else(invalid)? >> 1) & 63;
        if ty < 32 {
            break;
        }
        if (32..=34).contains(&ty) {
            sets.insert(nal);
        }
        block = rest;
    }
    let mut p = config
        .get(22..)
        .filter(|p| !p.is_empty())
        .ok_or_else(invalid)?;
    let count = p[0];
    p = &p[1..];
    let mut seen = 0;
    for _ in 0..count {
        if p.len() < 3 {
            return Err(invalid());
        }
        let ty = p[0] & 63;
        let n = u16::from_be_bytes([p[1], p[2]]);
        p = &p[3..];
        for _ in 0..n {
            if p.len() < 2 {
                return Err(invalid());
            }
            let size = u16::from_be_bytes([p[0], p[1]]) as usize;
            let (nal, rest) = p[2..].split_at_checked(size).ok_or_else(invalid)?;
            if (32..=34).contains(&ty) && sets.contains(nal) {
                seen |= 1u8 << (ty - 32)
            }
            p = rest;
        }
    }
    if seen != 7 {
        return Err(invalid());
    }
    Ok(())
}
fn layout(items: Vec<Arc<Episode>>) -> io::Result<Plan> {
    let template = items
        .iter()
        .position(|ep| ep.kinds.len() == items.iter().map(|e| e.kinds.len()).max().unwrap())
        .ok_or_else(|| bad("No episodes."))?;
    let master = tracks(&items[template])?;
    let mut maps = vec![];
    let mut headers = vec![];

    let mut previous = master
        .iter()
        .find(|t| t.num == items[template].video)
        .and_then(|t| t.hevc.clone());
    for (i, ep) in items.iter().enumerate() {
        let mut used = BTreeSet::new();
        let mut map = BTreeMap::new();
        let mut config = None;
        for track in tracks(ep)? {
            let Some(dest) = master
                .iter()
                .find(|t| t.signature == track.signature && !used.contains(&t.num))
            else {
                return Err(bad(&format!("Episode {} track {} has incompatible settings. Choose episodes with matching video and a compatible set of audio and subtitle tracks.",i+1,track.num)));
            };
            used.insert(dest.num);
            map.insert(track.num, dest.num);
            if track.num == ep.video {
                if track.hevc != previous || track.hevc != dest.hevc {
                    config = track.hevc.clone();
                }
                previous = track.hevc;
            }
        }
        maps.push(map);
        headers.push(config);
    }
    let rows = master
        .into_iter()
        .filter_map(|t| t.row)
        .map(|mut row| {
            row.partial = maps.iter().any(|m| !m.values().any(|&v| v == row.id));
            row
        })
        .collect();
    let mut plan = Plan {
        playlist_only: false,
        rows: vec![],
        items,
        template,
        maps,
        headers,
        gaps: vec![],
    };
    plan.select(rows)?;
    Ok(plan)
}
pub fn prepare(job: &Job, paths: &[PathBuf]) -> io::Result<Plan> {
    layout(scan_items(job, paths)?)
}
pub fn prepare_playlist(job: &Job, paths: &[PathBuf]) -> io::Result<Plan> {
    let items = scan_items(job, paths)?;
    // Playback uses each file's own tracks. No common mux layout is required.
    Ok(Plan {
        playlist_only: true,
        gaps: vec![String::new(); items.len()],
        items,
        template: 0,
        rows: vec![],
        maps: vec![],
        headers: vec![],
    })
}
fn scan_items(job: &Job, paths: &[PathBuf]) -> io::Result<Vec<Arc<Episode>>> {
    if !(2..=64).contains(&paths.len()) {
        return Err(bad("Choose 2 to 64 finished episodes."));
    }
    let mut seen = BTreeSet::new();
    let mut items = Vec::new();
    let mut reference = None;
    for (i, path) in paths.iter().enumerate() {
        let stage = format!("Scanning episode {} of {}", i + 1, paths.len());
        job.status(&stage, 0.);
        let mut ep =
            Episode::open(path, job).map_err(|e| bad(&format!("Episode {} — {e}", i + 1)))?;
        if !seen.insert(ep.source.file.clone()) {
            return Err(bad("Duplicate episode. Choose each file once."));
        }
        if i > 0 {
            ep.art = Vec::new();
        }
        if ep.kinds.len() > 256 || ep.tracks.len() > 1 << 20 || ep.chapters.len() > 1 << 20 {
            return Err(bad("Episode metadata exceeds the season limits."));
        }
        let (keys, a) = scan(&ep, job, &stage)?;
        ep.set_keys(keys);
        if let Some((first, b)) = &reference {
            compare(job, &mut ep, first, &a, b)?;
        } else {
            reference = Some((ep, a));
            continue;
        }
        items.push(Arc::new(ep));
    }
    items.insert(0, Arc::new(reference.unwrap().0));
    Ok(items)
}
impl Plan {
    pub fn select(&mut self, rows: Vec<Row>) -> io::Result<()> {
        let mut gaps = Vec::new();
        for (i, map) in self.maps.iter().enumerate() {
            let present: BTreeSet<_> = map.values().copied().collect();
            if rows.iter().any(|r| r.audio && present.contains(&r.id))
                && !rows
                    .iter()
                    .any(|r| r.audio && r.keep && present.contains(&r.id))
            {
                return Err(bad(&format!(
                    "Keep an audio track available in episode {}.",
                    i + 1
                )));
            }
            gaps.push(
                rows.iter()
                    .filter(|r| r.keep && !present.contains(&r.id))
                    .map(|r| format!("#{} {} {}", r.id, r.language, r.codec))
                    .collect::<Vec<_>>()
                    .join(", "),
            );
        }
        self.rows = rows;
        self.gaps = gaps;
        Ok(())
    }
    pub fn selected_map(&self, i: usize, preview: bool) -> BTreeMap<u64, u64> {
        let mut map = self.maps[i].clone();
        map.retain(|_, dst| !self.rows.iter().any(|r| !r.keep && r.id == *dst));
        if preview {
            for (src, dst) in &mut map {
                *dst = *src
            }
        }
        map
    }

    pub fn initial(&self) -> Vec<Selection> {
        self.items
            .iter()
            .skip(1)
            .map(|e| match e.suggestion {
                Some((a, b)) => Selection::Remove(a, b),
                None => Selection::Unresolved,
            })
            .collect()
    }
    pub fn total(&self) -> u64 {
        self.items.iter().map(|e| e.source.len).sum()
    }
    pub fn missing(&self) -> bool {
        self.gaps.iter().any(|s| !s.is_empty())
    }
    pub fn timeline(&self, choices: &[Selection]) -> io::Result<(Vec<u64>, u64, u64)> {
        if choices.len() + 1 != self.items.len() {
            return Err(bad("Episode list changed. Scan again."));
        }
        let mut starts = Vec::new();
        let mut offset = 0;
        let mut saved = 0;
        for (i, ep) in self.items.iter().enumerate() {
            starts.push(offset);
            let (a, b) = self.range(i, choices)?;
            offset += ep.duration - (b - a);
            saved += ep.estimate(a, b);
        }
        if offset > 604800000 {
            return Err(bad("Combined runtime exceeds seven days."));
        }
        Ok((starts, offset, saved))
    }
    fn range(&self, i: usize, choices: &[Selection]) -> io::Result<(u64, u64)> {
        if i == 0 {
            return Ok((0, 0));
        }
        let ep = &self.items[i];
        match choices[i - 1] {
            Selection::NoIntro => Ok((0, 0)),
            Selection::Remove(l, r) if l < r && r < ep.keys.len() && ep.keys[r] < ep.duration => {
                Ok((ep.keys[l], ep.keys[r]))
            }
            _ => Err(bad(&format!("Review the intro in episode {}.", i + 1))),
        }
    }
}
fn chapter_table(starts: &[u64], names: &[String]) -> io::Result<Vec<u8>> {
    if starts.len() != names.len() {
        return Err(bad("Name each episode."));
    }
    let mut edition = el_uint(0x45db, 1);
    for (i, (time, name)) in starts.iter().zip(names).enumerate() {
        let name = name.trim();
        if name.is_empty() || name.len() > 512 || name.chars().any(char::is_control) {
            return Err(bad("Use a short, non-empty name for each chapter."));
        }
        let mut chapter = el_uint(0x73c4, (i + 1) as u64);
        chapter.extend(el_uint(0x91, time * TIMESTAMP_SCALE_NS));
        let mut display = el_str(0x85, name);
        display.extend(el_str(0x437c, "und"));
        chapter.extend(el(0x80, &display));
        edition.extend(el(0xb6, &chapter));
    }
    Ok(el(0x45b9, &edition))
}
// Keep paths relative to the season directory. VLC resolves M3U8 lines as URLs.
fn relative_uri(file: &Path) -> io::Result<String> {
    use std::fmt::Write as _;
    let name = file
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| bad("Use UTF-8 episode filenames."))?;
    if name.contains(['/', '\\']) || name.chars().any(char::is_control) {
        return Err(bad(
            "Choose an episode filename without control characters or slashes.",
        ));
    }
    let mut out = String::from("./");
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(char::from(byte))
        } else {
            write!(out, "%{byte:02X}").unwrap()
        }
    }
    Ok(out)
}
fn playlist_item(
    text: &mut String,
    file: &Path,
    name: &str,
    start: u64,
    end: u64,
    duration: u64,
) -> io::Result<()> {
    use std::fmt::Write as _;
    if name.trim().is_empty()
        || name.len() > 512
        || name
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
        || start > end
        || end >= duration
    {
        return Err(bad("Review the episode name and intro range."));
    }
    let uri = relative_uri(file)?;
    let label = name.trim();
    if start < end && start > 0 {
        writeln!(text, "#EXTINF:-1,{label} (before intro)").unwrap();
        writeln!(
            text,
            "#EXTVLCOPT:stop-time={}.{:03}",
            start / 1000,
            start % 1000
        )
        .unwrap();
        writeln!(text, "{uri}").unwrap();
    }
    writeln!(text, "#EXTINF:-1,{label}").unwrap();
    if end > start {
        writeln!(
            text,
            "#EXTVLCOPT:start-time={}.{:03}",
            end / 1000,
            end % 1000
        )
        .unwrap();
    }
    writeln!(text, "{uri}").unwrap();
    Ok(())
}
pub fn save_playlist(
    job: &Job,
    plan: &Plan,
    choices: &[Selection],
    names: &[String],
    path: &Path,
) -> io::Result<u64> {
    check(job)?;
    if !path
        .extension()
        .is_some_and(|s| s.eq_ignore_ascii_case("m3u8"))
        || path.try_exists()?
    {
        return Err(bad(
            "Choose a new .m3u8 filename. Existing files stay untouched.",
        ));
    }
    let folder = path
        .parent()
        .ok_or_else(|| bad("Choose the season folder."))?
        .canonicalize()?;
    if names.len() != plan.items.len() {
        return Err(bad("Check the episode names."));
    }
    plan.timeline(choices)?;
    let mut text = String::from("#EXTM3U\n");
    for (i, (ep, name)) in plan.items.iter().zip(names).enumerate() {
        check(job)?;
        ep.source.verify()?;
        if ep.source.file.parent() != Some(folder.as_path()) {
            return Err(bad(
                "Save the playlist in the folder containing all the episodes.",
            ));
        }
        let (start, end) = plan.range(i, choices)?;
        playlist_item(&mut text, &ep.source.file, name, start, end, ep.duration)?;
    }
    let mut tmp = tempfile::NamedTempFile::new_in(folder)?;
    std::io::Write::write_all(&mut tmp, text.as_bytes())?;
    tmp.as_file().sync_all()?;
    check(job)?;
    tmp.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(text.len() as u64)
}

pub fn save_movie(
    job: &Job,
    plan: &Plan,
    choices: &[Selection],
    names: &[String],
    path: &Path,
) -> io::Result<u64> {
    check(job)?;
    if plan.playlist_only {
        return Err(bad("Check tracks before creating a single movie."));
    }
    let (starts, duration, savings) = plan.timeline(choices)?;
    let chapters = chapter_table(&starts, names)?;
    let folder = path.parent().ok_or_else(|| bad("Choose a destination."))?;
    if !path
        .extension()
        .is_some_and(|x| x.eq_ignore_ascii_case("mkv"))
        || path.try_exists()?
    {
        return Err(bad(
            "Choose a new MKV filename. Existing files are never replaced.",
        ));
    }
    if crate::rip::free_space(folder).is_some_and(|free| free < plan.total() - savings) {
        return Err(bad("Not enough available space for the estimated movie."));
    }
    for ep in &plan.items {
        ep.source.verify()?
    }
    let first = &plan.items[0];
    let master = &plan.items[plan.template];
    let title = path.file_stem().unwrap_or_default().to_string_lossy();
    let mut temp = tempfile::Builder::new()
        .suffix(".mkv")
        .tempfile_in(folder)?;
    let tracks = selected_header(master, Some(&plan.selected_map(plan.template, true)))?;
    let mut writer = first.writer(
        BufWriter::new(temp.as_file_mut()),
        duration,
        &title,
        &chapters,
        &tracks,
    )?;
    let mut expected = Sha256::new();
    for (i, ep) in plan.items.iter().enumerate() {
        let (start, end) = plan.range(i, choices)?;
        let cut = Cut {
            from: 0,
            start,
            end,
            to: ep.duration,
        };
        let stage = format!("Copying episode {} of {}", i + 1, plan.items.len());
        append(
            job,
            ep,
            &mut writer,
            &mut expected,
            Piece {
                cut,
                offset: starts[i],
                remap: Some(&plan.selected_map(i, false)),
                headers: plan.headers[i].as_deref(),
                stage: &stage,
                uncut: start == end,
            },
        )?;
        writer.flush_cluster()?;
    }
    let (out, summary) = writer.finish()?;
    drop(out);
    temp.as_file().sync_all()?;
    job.status("Checking season chapters and tracks", 0.);
    let saved = Episode::open(temp.path(), job)?;
    if saved.duration != duration
        || saved.tracks != tracks
        || saved.art != first.art
        || saved.chapters != chapters
        || saved.source.len != summary.bytes
    {
        return Err(bad("Season metadata verification failed."));
    }
    let mut actual = Sha256::new();
    saved.walk(
        job,
        duration,
        "Verifying season packet hashes",
        |n, t, flags, d, group| {
            hash(&mut actual, n, t, flags, d, group.as_deref());
            Ok(())
        },
    )?;
    if expected.finalize() != actual.finalize() {
        return Err(bad("Season packet verification failed."));
    }
    for ep in &plan.items {
        ep.source.verify()?
    }
    check(job)?;
    temp.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(summary.bytes)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn portable_playlist_preserves_cold_opens_and_encodes_paths() {
        let mut text = String::new();
        let file = Path::new("Æ #2 100%.mkv");
        playlist_item(&mut text, file, "First", 0, 0, 10000).unwrap();
        playlist_item(&mut text, file, "Second", 2000, 7125, 10000).unwrap();
        playlist_item(&mut text, file, "Third", 0, 3000, 10000).unwrap();
        assert_eq!(text.matches("./%C3%86%20%232%20100%25.mkv").count(), 4);
        assert_eq!(text.matches("#EXTVLCOPT:stop-time=").count(), 1);
        assert!(text.contains("stop-time=2.000\n"));
        assert!(text.contains("start-time=7.125\n"));
        assert!(text.contains("start-time=3.000\n"));
        assert!(playlist_item(&mut text, file, "Bad\n#EXTVLCOPT:foo", 0, 2, 3).is_err());
        assert!(playlist_item(&mut text, file, "Bad", 0, 3, 3).is_err());
    }
    #[test]
    fn chapters_require_names() {
        assert!(chapter_table(&[0, 10000], &["Pilot".into(), " ".into()]).is_err());
        assert!(chapter_table(&[0, 10000], &["Pilot".into(), "Second".into()]).is_ok());
        assert!(check_headers(&[0; 10], &[0; 23]).is_err());
    }
    #[test]
    #[ignore = "requires completed test excerpts"]
    fn movie() -> io::Result<()> {
        let dir = PathBuf::from(std::env::var_os("SEASON_TEST").unwrap());
        let paths = [1, 2, 3].map(|i| dir.join(format!("{i}.mkv")));
        let job = Job::default();
        let plan = prepare(&job, &paths)?;
        let choices = plan.initial();
        assert!(choices.iter().all(|c| matches!(c, Selection::Remove(..))));
        assert!(plan
            .timeline(&[Selection::Unresolved, Selection::NoIntro])
            .is_err());
        assert!(plan
            .timeline(&[Selection::Remove(1, 1), Selection::NoIntro])
            .is_err());
        let names = [
            "Opening excerpt".into(),
            "Second excerpt".into(),
            "Third excerpt".into(),
        ];
        let temp = tempfile::tempdir_in(&dir)?;
        let out = temp.path().join("Movie.mkv");
        eprintln!("timeline {:?}", plan.timeline(&choices)?);
        save_movie(&job, &plan, &choices, &names, &out)?;
        assert!(save_movie(&job, &plan, &choices, &names, &out).is_err());
        job.cancel();
        assert!(save_movie(&job, &plan, &choices, &names, &dir.join("cancelled.mkv")).is_err());
        Ok(())
    }
}

#[test]
#[ignore = "requires two compatible MKV excerpts with TrueHD, AC3 and subtitles"]
fn filtered_tracks_season() -> io::Result<()> {
    let paths =
        ["TRACK_FIRST", "TRACK_SECOND"].map(|v| PathBuf::from(std::env::var_os(v).unwrap()));
    let dir = tempfile::tempdir()?;
    let job = Job::default();
    let mut p = prepare(&job, &paths)?;
    let names = ["First".into(), "Second".into()];
    let mut rows = p.rows.clone();
    for r in &mut rows {
        r.keep = false
    }
    assert!(p.select(rows.clone()).is_err());
    for (i, codec) in ["Dolby TrueHD", "Dolby Digital"].iter().enumerate() {
        let mut selected = rows.clone();
        selected
            .iter_mut()
            .find(|r| r.codec == *codec)
            .unwrap()
            .keep = true;
        if i == 0 {
            selected
                .iter_mut()
                .rev()
                .find(|r| !r.audio && !r.partial)
                .unwrap()
                .keep = true;
        }
        p.select(selected)?;
        let output = dir.path().join(format!("film{i}.mkv"));
        save_movie(&job, &p, &[Selection::NoIntro], &names, &output)?;
        let filtered = Episode::open(&output, &job)?;
        assert_eq!(filtered.kinds.len(), 3 - i);
        assert_eq!(filtered.truehd.len(), 1 - i);
        let preview = dir.path().join(format!("join{i}.mkv"));
        save_filtered(
            &job,
            &p.items[0],
            1,
            2,
            &preview,
            Export::Preview,
            Some(&p.selected_map(0, true)),
        )?;
        assert_eq!(Episode::open(&preview, &job)?.kinds, filtered.kinds);
    }
    Ok(())
}
