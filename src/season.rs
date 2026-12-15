//! Copy compatible MKV episodes into one indexed timeline without re-encoding.
use super::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

pub struct Plan {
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
    label: String,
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
        tracks.push(Track {
            num,
            label: format!(
                "#{num} {} {}",
                lang,
                codec.trim_start_matches("A_").trim_start_matches("S_")
            ),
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
    let mut gaps = vec![];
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
        gaps.push(
            master
                .iter()
                .filter(|t| !used.contains(&t.num))
                .map(|t| t.label.as_str())
                .collect::<Vec<_>>()
                .join(", "),
        );
        maps.push(map);
        headers.push(config);
    }
    Ok(Plan {
        items,
        template,
        maps,
        headers,
        gaps,
    })
}
pub fn prepare(job: &Job, paths: &[PathBuf]) -> io::Result<Plan> {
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
        ep.keys = keys;
        if let Some((first, b)) = &reference {
            compare(job, &mut ep, first, &a, b)?;
        } else {
            reference = Some((ep, a));
            continue;
        }
        items.push(Arc::new(ep));
    }
    items.insert(0, Arc::new(reference.unwrap().0));
    layout(items)
}
impl Plan {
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
pub fn save_movie(
    job: &Job,
    plan: &Plan,
    choices: &[Selection],
    names: &[String],
    path: &Path,
) -> io::Result<u64> {
    check(job)?;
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
    let mut writer = first.writer(
        BufWriter::new(temp.as_file_mut()),
        duration,
        &title,
        &chapters,
        &master.tracks,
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
                remap: Some(&plan.maps[i]),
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
        || saved.tracks != master.tracks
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
        |n, t, flags, d| {
            hash(&mut actual, n, t, flags, d);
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
