//! File-only optimizer. The window owns its children independently of the disc UI.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

pub type Result<T> = std::result::Result<T, String>;
#[derive(Default, Clone)]
pub struct Job {
    pub checks: Arc<Mutex<BTreeMap<&'static str, bool>>>,
    cancel: Arc<AtomicBool>,
    overlap: Arc<Mutex<Duration>>,
    measured: Arc<Mutex<Option<Measured>>>,
    pub progress: Arc<Mutex<(String, f32)>>,
}
const PARALLEL_LIMIT: u64 = 512 << 20;
impl Job {
    // Large sources are verified sequentially to avoid thrashing external disks.
    fn projected_time(&self, elapsed: Duration, source_bytes: u64) -> f64 {
        if source_bytes > PARALLEL_LIMIT {
            (elapsed + *self.overlap.lock().unwrap()).as_secs_f64()
        } else {
            elapsed.as_secs_f64()
        }
    }
    fn record(&self, name: &'static str, passed: bool) {
        self.checks.lock().unwrap().insert(name, passed);
    }
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
    pub(crate) fn check(&self) -> Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            Err("Cancelled. No output published.".into())
        } else {
            Ok(())
        }
    }
    pub(crate) fn status(&self, s: &str, f: f32) {
        *self.progress.lock().unwrap() = (s.into(), f.clamp(0., 1.));
    }
    // Bound both pipe backlog and line length. Poll even when the encoder stops emitting progress.
    fn run(
        &self,
        c: &mut Command,
        limit: Duration,
        mut line: impl FnMut(&str) -> Result<()>,
    ) -> Result<()> {
        self.check()?;
        if c.get_program().is_empty() {
            return Err("Install FFmpeg and ffprobe together. On Windows use the app folder or PATH. On Mac use Homebrew or PATH.".into());
        }
        let mut child = c
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                format!(
                    "Cannot start {}. Install FFmpeg with ffprobe. {e}",
                    c.get_program().to_string_lossy()
                )
            })?;
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let mut errors = child.stderr.take().unwrap();
        let err = std::thread::spawn(move || {
            let mut msg = Vec::new();
            let _ = errors.by_ref().take(2048).read_to_end(&mut msg);
            let _ = std::io::copy(&mut errors, &mut std::io::sink());
            String::from_utf8_lossy(&msg).trim().to_owned()
        });
        let (tx, rx) = std::sync::mpsc::sync_channel(256);
        std::thread::spawn(move || loop {
            let mut buf = Vec::new();
            match reader.by_ref().take(65536).read_until(b'\n', &mut buf) {
                Ok(0) => break,
                Ok(n) if n < 65536 => {
                    if tx.send(Ok(buf)).is_err() {
                        break;
                    }
                }
                _ => {
                    let _ = tx.send(Err("Invalid or oversized tool output."));
                    break;
                }
            }
        });
        let start = Instant::now();
        let result: Result<std::process::ExitStatus> = (|| loop {
            self.check()?;
            if start.elapsed() > limit {
                return Err("Media tool timed out.".into());
            }
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(bytes) => line(
                    std::str::from_utf8(&bytes?)
                        .map_err(|_| "Invalid tool text.")?
                        .trim_end(),
                )?,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(_) => {
                    if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                        return Ok(status);
                    } else {
                        std::thread::sleep(Duration::from_millis(20))
                    }
                }
            }
        })();
        if result.is_err() {
            let _ = child.kill();
        }
        let _ = child.wait();
        let msg = err.join().unwrap_or_default();
        if !result?.success() || !msg.is_empty() {
            return Err(format!("Media tool failed. {msg}"));
        }
        self.check()
    }
}
// Finder doesn't normally inherit a shell PATH. Windows portable users can
// install both tools alongside the app. Never search the movie directory.
#[cfg(any(windows, target_os = "macos", test))]
fn media_tools(dirs: impl IntoIterator<Item = PathBuf>, suffix: &str) -> Option<PathBuf> {
    dirs.into_iter().find(|dir| {
        dir.is_absolute()
            && ["ffmpeg", "ffprobe"]
                .iter()
                .all(|name| dir.join(format!("{name}{suffix}")).is_file())
    })
}

#[cfg(any(windows, target_os = "macos"))]
fn tool_path(name: &str) -> PathBuf {
    let mut dirs = Vec::new();
    #[cfg(windows)]
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            dirs.extend([parent.to_path_buf(), parent.join("ffmpeg/bin")]);
        }
    }
    #[cfg(target_os = "macos")]
    dirs.extend([
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ]);
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    let suffix = std::env::consts::EXE_SUFFIX;
    let Some(dir) = media_tools(dirs, suffix) else {
        // An empty program fails at spawn, with no implicit working-directory lookup.
        return PathBuf::new();
    };
    dir.join(format!("{name}{suffix}"))
}
fn tool(name: &str) -> Command {
    #[cfg(any(windows, target_os = "macos"))]
    let name = tool_path(name);
    let mut cmd = Command::new(name);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd.env("SVT_LOG", "0")
        .args(["-hide_banner", "-v", "error"]);
    cmd
}
fn input(cmd: &mut Command, file: &Path) {
    cmd.args(["-protocol_whitelist", "file", "-f", "matroska", "-i"])
        .arg(file);
}
#[derive(Clone, Debug)]
pub struct Encoder {
    pub codec: &'static str,
    pub device: Option<PathBuf>,
}
impl Encoder {
    pub fn label(&self) -> String {
        if let Some(path) = &self.device {
            let name = path.file_name().unwrap().to_string_lossy();
            let vendor = fs::read_to_string(format!("/sys/class/drm/{name}/device/vendor"))
                .unwrap_or_default();
            let brand = match vendor.trim() {
                "0x1002" => "AMD",
                "0x8086" => "Intel",
                _ => "GPU",
            };
            format!("{} · {brand} GPU ({name})", self.format())
        } else {
            let device = match self.codec.rsplit_once('_').map(|(_, v)| v) {
                Some("amf") => "AMD Radeon",
                Some("nvenc") => "NVIDIA NVENC",
                Some("qsv") => "Intel Quick Sync",
                Some("videotoolbox") => "Apple VideoToolbox",
                _ if self.codec == "libsvtav1" => "CPU (SVT-AV1)",
                _ => "CPU (x265)",
            };
            format!("{} · {device}", self.format())
        }
    }
    pub fn format(&self) -> &'static str {
        if self.codec.contains("av1") {
            "AV1"
        } else {
            "HEVC (H.265)"
        }
    }
    fn setup(&self, cmd: &mut Command) {
        if let Some(path) = &self.device {
            cmd.arg("-vaapi_device").arg(path);
        }
    }
    fn args(&self, cmd: &mut Command, q: usize, ten: bool, native: bool) {
        let hw = if ten { "p010le" } else { "nv12" };
        let sw = if ten { "yuv420p10le" } else { "yuv420p" };
        cmd.args(["-c:v:0", self.codec]);
        let quality = ["16", "20", "24"][q];
        if self.device.is_some() {
            let val = if self.codec == "av1_vaapi" {
                ["65", "86", "108"][q]
            } else {
                quality
            };
            if !native {
                cmd.args(["-vf", &format!("format={hw},hwupload")]);
            }
            cmd.args(["-rc_mode", "CQP", "-global_quality", val]);
        } else if self.codec.starts_with("lib") {
            let crf = if self.codec == "libsvtav1" {
                ["18", "23", "28"][q]
            } else {
                quality
            };
            cmd.args([
                "-pix_fmt",
                sw,
                "-crf",
                crf,
                "-preset",
                if self.codec == "libsvtav1" {
                    "5"
                } else {
                    "medium"
                },
            ]);
            if self.codec == "libx265" {
                cmd.args(["-x265-params", "log-level=error"]);
            }
        } else {
            cmd.args(["-pix_fmt", hw]);
            if self.codec.ends_with("_amf") {
                cmd.args(["-quality", "quality", "-rc", "cqp"]);
                if self.codec == "av1_amf" {
                    let v = ["65", "86", "108"][q];
                    cmd.args(["-qp_i", v, "-qp_p", v]);
                } else {
                    cmd.args(["-qp_i", quality, "-qp_p", quality]);
                }
            } else if self.codec.ends_with("_nvenc") {
                cmd.args(["-preset", "p6", "-rc", "constqp", "-qp", quality]);
            } else if self.codec.ends_with("_qsv") {
                cmd.args(["-global_quality", quality]);
                if self.codec == "hevc_qsv" {
                    cmd.args(["-bf:v:0", "0"]);
                }
            } else {
                cmd.args(["-q:v", ["85", "75", "65"][q], "-allow_sw", "0"]);
            }
        }
    }
}
pub fn detect(job: &Job) -> Result<Vec<Encoder>> {
    let mut list = String::new();
    job.run(
        tool("ffmpeg").arg("-encoders"),
        Duration::from_secs(10),
        |s| {
            if list.len() > 256000 {
                return Err("Invalid encoder list.".into());
            }
            list.push_str(s);
            list.push('\n');
            Ok(())
        },
    )?;
    job.run(
        tool("ffprobe").arg("-version"),
        Duration::from_secs(10),
        |_| Ok(()),
    )?;
    let mut choices = vec![];
    #[cfg(target_os = "linux")]
    {
        let mut nodes: Vec<_> = fs::read_dir("/dev/dri")
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("renderD"))
            .map(|e| e.path())
            .collect();
        nodes.sort();
        for codec in ["av1_vaapi", "hevc_vaapi"] {
            for node in &nodes {
                choices.push(Encoder {
                    codec,
                    device: Some(node.clone()),
                });
            }
        }
    }
    for codec in [
        "av1_amf",
        "hevc_amf",
        "av1_nvenc",
        "hevc_nvenc",
        "av1_qsv",
        "hevc_qsv",
        "hevc_videotoolbox",
        "libsvtav1",
        "libx265",
    ] {
        choices.push(Encoder {
            codec,
            device: None,
        });
    }
    let mut found = vec![];
    for enc in choices {
        if !list
            .lines()
            .any(|l| l.split_whitespace().nth(1) == Some(enc.codec))
        {
            continue;
        }
        job.status(&format!("Testing {}", enc.label()), 0.);
        let mut c = tool("ffmpeg");
        enc.setup(&mut c);
        c.args([
            "-f",
            "lavfi",
            "-i",
            "color=size=640x360:duration=0.1",
            "-frames:v",
            "1",
        ]);
        enc.args(&mut c, 1, true, false);
        c.args(["-f", "null", "-"]);
        if job.run(&mut c, Duration::from_secs(12), |_| Ok(())).is_ok() {
            found.push(enc);
        }
        job.check()?;
    }
    if found.is_empty() {
        return Err("No working 10-bit encoder found. Check FFmpeg and GPU drivers.".into());
    }
    Ok(found)
}
fn dynamic(s: &str) -> bool {
    let s = s.to_ascii_lowercase();
    [
        "dovi",
        "dolby vision",
        "hdr10+",
        "hdr10plus",
        "smpte2094",
        "smpte 2094",
        "smpte_2094",
        "2094-40",
        "hdr dynamic",
        "dynamic hdr",
        "hdr vivid",
        "film grain",
        "a53 closed captions",
        "dolby_vision",
    ]
    .iter()
    .any(|x| s.contains(x))
}
// Matroska pictures are exposed by FFmpeg as video streams. Only accept
// explicit, single-picture attachments. A second movie must still block.
fn cover(s: &Value) -> bool {
    s["codec_type"] == "video"
        && s["disposition"]["attached_pic"] == 1
        && s["disposition"]["multilayer"] != 1
        && matches!(
            (s["codec_name"].as_str(), s["tags"]["mimetype"].as_str()),
            (Some("mjpeg"), Some("image/jpeg")) | (Some("png"), Some("image/png"))
        )
}
fn movie(s: &Value) -> bool {
    s["codec_type"] == "video" && !cover(s)
}

#[derive(Clone)]
pub struct Media {
    pub tracks: Vec<crate::track_menu::Row>,
    file: PathBuf,
    pub len: u64,
    modified: std::time::SystemTime,
    info: Value,
    video: usize,
    pub duration: f64,
    pub summary: String,
    pub blocked: Option<String>,
}
impl Media {
    #[cfg(test)]
    pub(crate) fn layout_fixture() -> Self {
        Self {
            tracks: Vec::new(),
            file: PathBuf::new(),
            len: 1 << 30,
            modified: std::time::UNIX_EPOCH,
            info: json!({"streams":[{"codec_type":"video","width":3840,"height":2160,"pix_fmt":"yuv420p10le","color_transfer":"smpte2084"}]}),
            video: 0,
            duration: 3600.,
            summary: "3840 × 2160 · HEVC · 10-bit · HDR (PQ)".into(),
            blocked: None,
        }
    }
    fn keeps(&self, i: usize) -> bool {
        !self.tracks.iter().any(|r| r.id == i as u64 && !r.keep)
    }
    fn map_sample(&self, c: &mut Command) {
        c.args(["-map", &format!("0:{}", self.video)]);
        for i in 0..self.streams().len() {
            if self.tracks.iter().any(|r| r.id == i as u64 && r.keep) {
                c.args(["-map", &format!("0:{i}")]);
            }
        }
    }
    pub fn checklist(&self) -> Vec<(&'static str, String)> {
        let v = &self.streams()[self.video];
        let depth = match v["pix_fmt"].as_str() {
            Some("yuv420p10le") => "10-bit",
            Some("yuv420p") => "8-bit",
            _ => "unknown depth",
        };
        let mut rows = vec![
            (
                "size",
                format!("{} × {} · {depth}", v["width"], v["height"]),
            ),
            ("time", "Frame timing and count".into()),
            (
                "hdr",
                match v["color_transfer"].as_str() {
                    Some("smpte2084" | "arib-std-b67") => "HDR metadata and colour",
                    _ => "Colour and reported metadata",
                }
                .into(),
            ),
        ];
        for kind in ["audio", "subtitle"] {
            let count = self
                .streams()
                .iter()
                .enumerate()
                .filter(|(i, t)| self.keeps(*i) && t["codec_type"] == kind)
                .count();
            if count > 0 {
                rows.push((
                    kind,
                    format!("{count} {kind} track{}", if count == 1 { "" } else { "s" }),
                ));
            }
        }
        for t in self
            .output_order()
            .into_iter()
            .map(|i| &self.streams()[i])
            .filter(|t| t["codec_type"] == "audio")
        {
            let name = match t["codec_name"].as_str() {
                Some("truehd" | "eac3" | "dts" | "flac") => t["profile"]
                    .as_str()
                    .or(t["codec_name"].as_str())
                    .unwrap_or("Audio"),
                _ => continue,
            };
            let label = format!(
                "{} {}",
                name.chars()
                    .filter(|c| !c.is_control())
                    .take(60)
                    .collect::<String>(),
                t["channel_layout"].as_str().unwrap_or("")
            );
            if !rows.iter().any(|(_, s)| *s == label) {
                rows.push(("audio", label));
            }
        }
        let chapters = self.info["chapters"].as_array().map_or(0, Vec::len);
        rows.push(("layout", format!("{chapters} chapters and track flags")));
        if self
            .streams()
            .iter()
            .any(|t| cover(t) || t["codec_type"] == "attachment")
        {
            rows.push(("artwork", "Cover art and attachments".into()))
        }
        rows
    }
    fn streams(&self) -> &[Value] {
        self.info["streams"].as_array().unwrap()
    }
    fn input(&self, cmd: &mut Command) {
        if self.streams()[self.video]["codec_name"] == "vc1" {
            cmd.args(["-fflags", "+genpts"]);
        }
        input(cmd, &self.file);
    }
    fn unchanged(&self) -> Result<()> {
        let m = fs::symlink_metadata(&self.file).map_err(|e| e.to_string())?;
        if m.is_file() && m.len() == self.len && m.modified().ok() == Some(self.modified) {
            Ok(())
        } else {
            Err("Source changed. Analyze it again.".into())
        }
    }
    // Matroska muxers write new attachments last. Compare in the same
    // order without changing the order of any playable tracks.
    fn output_order(&self) -> Vec<usize> {
        let mut order: Vec<_> = (0..self.streams().len())
            .filter(|&i| self.keeps(i))
            .collect();
        order.sort_by_key(|&i| cover(&self.streams()[i]));
        order
    }
    fn layout(&self) -> Value {
        let tracks: Vec<_> = self
            .output_order()
            .into_iter()
            .map(|i| {
                let s = &self.streams()[i];
                let mut t = json!([
                    s["codec_type"],
                    s["tags"]["language"],
                    s["tags"]["title"],
                    s["disposition"]
                ]);
                if i != self.video {
                    t.as_array_mut().unwrap().push(json!([
                        s["codec_name"],
                        s["channels"],
                        s["sample_rate"],
                        s["extradata_hash"],
                        s["tags"]["filename"],
                        s["tags"]["mimetype"]
                    ]));
                } else {
                    t.as_array_mut()
                        .unwrap()
                        .push(json!([s["sample_aspect_ratio"], s["chroma_location"]]));
                }
                t
            })
            .collect();
        json!([tracks, self.info["chapters"]])
    }
}
fn vc1_limited_default(video: &Value) -> bool {
    // VC-1 decodes to YUV samples even when the stream omits its colour
    // description. Supply only the missing video range. Never infer a matrix
    // from dimensions or normalize a partially specified profile.
    let unknown = |key: &str| video[key].is_null() || video[key] == "unknown";
    let tags = ["color_transfer", "color_space", "color_primaries"];
    video["codec_name"] == "vc1"
        && video["pix_fmt"] == "yuv420p"
        && unknown("color_range")
        && (tags.iter().all(|key| video[*key] == "bt709") || tags.iter().all(|key| unknown(key)))
}
fn full_vc1_x265(video: &Value, encoder: &str) -> bool {
    encoder == "libx265"
        && video["codec_name"] == "vc1"
        && video["pix_fmt"] == "yuv420p"
        && video["color_range"] == "pc"
}

fn full_hevc_alias(video: &Value) -> bool {
    video["codec_name"] == "hevc" && video["pix_fmt"] == "yuvj420p" && video["color_range"] == "pc"
}

pub fn analyze(job: &Job, path: &Path) -> Result<Media> {
    inspect_media(job, path, false)
}

fn inspect_media(job: &Job, path: &Path, full_x265_output: bool) -> Result<Media> {
    let m = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !m.is_file()
        || !path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("mkv"))
    {
        return Err("Choose a regular MKV file.".into());
    }
    let file = path.canonicalize().map_err(|e| e.to_string())?;
    let mut cmd = tool("ffprobe");
    cmd.args([
        "-show_streams",
        "-show_format",
        "-show_chapters",
        "-show_data_hash",
        "sha256",
        "-of",
        "json",
    ]);
    input(&mut cmd, &file);
    let mut text = String::new();
    job.run(&mut cmd, Duration::from_secs(90), |s| {
        text.push_str(s);
        if text.len() > 8 << 20 {
            Err("Metadata too large.".into())
        } else {
            Ok(())
        }
    })?;
    let info: Value = serde_json::from_str(&text).map_err(|_| "Invalid MKV metadata.")?;
    let tracks = info["streams"].as_array().ok_or("No tracks.")?;
    let video = tracks.iter().position(movie).ok_or("No video.")?;
    let v = &tracks[video];
    let mut blocked = None;
    // Hashes and paths can contain 2094. Check video metadata only.
    if tracks.iter().filter(|s| movie(s)).any(|s| {
        dynamic(&s["side_data_list"].to_string())
            || dynamic(&s["profile"].to_string())
            || dynamic(&s["tags"].to_string())
    }) || tracks.iter().filter(|s| movie(s)).count() != 1
        || v["disposition"]["multilayer"] == 1
        || v["disposition"]["attached_pic"] == 1
    {
        blocked=Some("Possible dynamic HDR, grain metadata, captions or multiple video layers. Keep the original MKV.".into());
    } else if !(matches!(v["pix_fmt"].as_str(), Some("yuv420p" | "yuv420p10le"))
        || (full_x265_output && full_hevc_alias(v)))
    {
        blocked =
            Some("Only 8-bit and 10-bit 4:2:0 sources are supported. Keep this original.".into());
    }
    let duration = info["format"]["duration"]
        .as_str()
        .and_then(|t| t.parse::<f64>().ok())
        .unwrap_or(0.);
    let audio = tracks
        .iter()
        .filter(|s| s["codec_type"] == "audio")
        .filter_map(|s| s["codec_name"].as_str())
        .collect::<Vec<_>>();
    let subs = tracks
        .iter()
        .filter(|s| s["codec_type"] == "subtitle")
        .count();
    let mut names = Vec::new();
    for track in tracks.iter().filter(|s| s["codec_type"] == "audio") {
        let name = match track["codec_name"].as_str().unwrap_or("?") {
            "truehd"
                if track["profile"]
                    .as_str()
                    .is_some_and(|p| p.contains("Atmos")) =>
            {
                "TrueHD + Atmos"
            }
            "truehd" => "Dolby TrueHD",
            "ac3" => "Dolby Digital",
            "eac3" => "Dolby Digital Plus",
            "dts" => track["profile"].as_str().unwrap_or("DTS"),
            "flac" => "FLAC",
            s => s,
        };
        if !names.contains(&name) {
            names.push(name)
        }
    }
    let hdr = match v["color_transfer"].as_str() {
        Some("smpte2084") => "HDR (PQ)",
        Some("arib-std-b67") => "HDR (HLG)",
        Some("bt709") if vc1_limited_default(v) => "SDR · VC-1 range unspecified, assuming limited",
        _ if vc1_limited_default(v) => "Colour unspecified · assuming limited VC-1 range",
        Some("bt709") => "SDR",
        _ => "Transfer unspecified",
    };
    let summary=format!("{} × {}  ·  {}  ·  {}-bit  ·  {hdr}  ·  {}  ·  {}\n{} audio tracks ({})  ·  {} subtitles  ·  {} chapters",
        v["width"],v["height"],v["codec_name"].as_str().unwrap_or("?").to_uppercase(),if v["pix_fmt"]=="yuv420p10le"{10}else{8},clock(duration),size(m.len()),audio.len(),if names.is_empty(){"none".into()}else{names.join(", ")},subs,info["chapters"].as_array().map_or(0,Vec::len));
    let choices = tracks
        .iter()
        .enumerate()
        .filter_map(|(i, t)| {
            let audio = match t["codec_type"].as_str()? {
                "audio" => true,
                "subtitle" => false,
                _ => return None,
            };
            let codec = t["codec_name"].as_str().unwrap_or("Unknown");
            let profile = t["profile"]
                .as_str()
                .filter(|p| p.contains("Atmos") || p.contains("DTS-HD"))
                .unwrap_or(codec);
            let mut r = crate::track_menu::Row::new(
                i as u64,
                audio,
                t["tags"]["language"].as_str().unwrap_or("und"),
                profile,
            );
            r.title = t["tags"]["title"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(64)
                .collect();
            r.channels = t["channels"].as_u64().unwrap_or(0) as u32;
            let d = &t["disposition"];
            r.original |= d["original"] == 1;
            r.default = d["default"] == 1;
            r.forced = d["forced"] == 1;
            r.commentary = d["comment"] == 1;
            Some(r)
        })
        .collect();
    Ok(Media {
        tracks: choices,
        file,
        len: m.len(),
        modified: m.modified().map_err(|e| e.to_string())?,
        info,
        video,
        duration,
        summary,
        blocked,
    })
}
const LONG: Duration = Duration::from_secs(7 * 86400);
// Attached pictures are emitted once at the start. Waiting for FFmpeg to
// demux a second packet can read the entire movie on large Matroska files.
fn picture(job: &Job, m: &Media, index: usize, path: Option<&Path>) -> Result<u64> {
    let mut cmd = tool("ffprobe");
    let count = m.streams().iter().filter(|s| cover(s)).count();
    let mut selected = false;
    cmd.args([
        "-read_intervals",
        &format!("%+#{count}"),
        "-show_packets",
        "-show_entries",
        if path.is_some() {
            "packet=stream_index,size,data,data_hash"
        } else {
            "packet=stream_index,size"
        },
        "-of",
        "default=nw=1",
    ]);
    if path.is_some() {
        cmd.args(["-show_data", "-show_data_hash", "sha256"]);
    }
    m.input(&mut cmd);
    let mut size = None;
    let mut bytes = Vec::new();
    let mut hash = String::new();
    job.run(&mut cmd, Duration::from_secs(60), |line| {
        if let Some(i) = line.strip_prefix("stream_index=") {
            selected = i.parse::<usize>() == Ok(index);
            return Ok(());
        }
        if !selected {
            return Ok(());
        }
        if let Some(n) = line.strip_prefix("size=") {
            let n = n.parse::<usize>().map_err(|_| "Invalid artwork size.")?;
            if !(1..=33554432).contains(&n) || size.replace(n).is_some() {
                return Err("Missing or oversized artwork.".into());
            }
        } else if let Some(s) = line.strip_prefix("data_hash=SHA256:") {
            hash = s.to_owned()
        } else if !line.is_empty() && line != "data=" {
            let (offset, data) = line.split_once(": ").ok_or("Unexpected artwork data.")?;
            if usize::from_str_radix(offset, 16) != Ok(bytes.len()) {
                return Err("Incorrect artwork offset.".into());
            }
            let left = size
                .ok_or("Missing artwork size.")?
                .checked_sub(bytes.len())
                .ok_or("Artwork too large.")?;
            let count = left.min(16);
            let digits: String = data
                .chars()
                .filter(|c| !c.is_ascii_whitespace())
                .take(count * 2)
                .collect();
            if count == 0 || digits.len() != count * 2 {
                return Err("Invalid artwork bytes.".into());
            }
            bytes.extend(hex::decode(digits).map_err(|_| "Invalid artwork bytes.")?);
        }
        Ok(())
    })?;
    let n = size.ok_or("No attached picture packet.")?;
    if let Some(path) = path {
        if bytes.len() != n || hex::encode(Sha256::digest(&bytes)) != hash {
            return Err("Cover picture verification failed.".into());
        }
        fs::write(path, &bytes).map_err(|e| e.to_string())?;
    }
    Ok(n as u64)
}

// Extract exactly one compressed packet. Output names are generated inside a
// private directory, never derived from untrusted Matroska attachment names.
fn packet(job: &Job, m: &Media, index: usize, path: &Path) -> Result<()> {
    let mut c = tool("ffmpeg");
    c.args(["-n", "-nostdin", "-xerror"]);
    m.input(&mut c);
    c.args([
        "-map",
        &format!("0:{index}"),
        "-c",
        "copy",
        "-frames:v",
        "1",
        "-fs",
        "33554432",
        "-f",
        "data",
    ])
    .arg(path);
    job.run(&mut c, Duration::from_secs(60), |_| Ok(()))?;
    let size = fs::metadata(path).map_err(|e| e.to_string())?.len();
    if !(1..=33554432).contains(&size) {
        return Err("Missing or oversized media packet.".into());
    }
    Ok(())
}

// AV1 low-overhead bitstream. Skip payloads by their declared length so
// compressed picture data can never be mistaken for an HDR metadata OBU.
pub(crate) fn leb(data: &mut &[u8]) -> Option<usize> {
    let mut n = 0u64;
    for shift in (0..56).step_by(7) {
        let (&v, rest) = data.split_first()?;
        *data = rest;
        n |= u64::from(v & 127) << shift;
        if v & 128 == 0 {
            return usize::try_from(n).ok();
        }
    }
    None
}
fn zero_cll(mut data: &[u8]) -> Option<bool> {
    let mut found = false;
    let mut pictures = 0;
    while !data.is_empty() {
        let header = data[0];
        // Only a single, non-scalable frame with explicit OBU sizes.
        if header & 0x87 != 2 {
            return None;
        }
        data = &data[1..];
        let size = leb(&mut data)?;
        let (mut payload, rest) = data.split_at_checked(size)?;
        data = rest;
        match header >> 3 {
            3 | 6 => pictures += 1,
            5 if leb(&mut payload)? == 1 => {
                if found || payload != [0, 0, 0, 0, 0x80] {
                    return Some(false);
                }
                found = true;
            }
            _ => {}
        }
    }
    Some(found && pictures == 1)
}

fn frame_values(s: &str, av1: bool) -> Result<BTreeMap<&str, String>> {
    if dynamic(s) || s.contains("interlaced_frame=1") {
        return Err("Dynamic HDR, embedded captions, grain metadata or interlacing detected. Keep the original.".into());
    }
    let mut values = BTreeMap::new();
    for field in s.split('|') {
        let Some((key, value)) = field.split_once('=') else {
            continue;
        };
        let key = key.rsplit(':').next().unwrap();
        match key {
            "stream_index" | "side_data_type" => continue,
            "pts_time" if value == "N/A" => return Err("Missing video timestamps.".into()),
            "red_x" | "red_y" | "blue_x" | "blue_y" | "green_x" | "green_y" | "white_point_x"
            | "white_point_y" | "min_luminance" | "max_luminance" => {
                let (n, d) = value.split_once('/').ok_or("Unknown HDR value.")?;
                let ratio = n.parse::<f64>().map_err(|_| "HDR numerator")?
                    / d.parse::<f64>().map_err(|_| "HDR denominator")?;
                let scale = if !av1 {
                    1e9
                } else {
                    match key {
                        "min_luminance" => 16384.,
                        "max_luminance" => 256.,
                        _ => 65536.,
                    }
                };
                if !ratio.is_finite() {
                    return Err("Invalid HDR value.".into());
                }
                values.insert(key, format!("{:.0}", ratio * scale));
            }
            _ => {
                values.insert(key, value.to_owned());
            }
        }
    }
    if !values.contains_key("pts_time") {
        return Err("No frame timestamp.".into());
    }
    Ok(values)
}
fn frame_key(s: &str, av1: bool) -> Result<[String; 3]> {
    checked_frame_key(s, av1, false)
}

fn checked_frame_key(s: &str, av1: bool, full_hevc: bool) -> Result<[String; 3]> {
    let mut values = frame_values(s, av1)?;
    // FFmpeg can label decoded full-range HEVC as yuvj420p. Only the
    // storage layout is equivalent. Keep range in the separate colour hash.
    if full_hevc {
        if !values.get("color_range").is_some_and(|v| v == "pc") {
            return Err("Inconsistent full-range frame metadata.".into());
        }
        if values.get("pix_fmt").is_some_and(|v| v == "yuvj420p") {
            values.insert("pix_fmt", "yuv420p".into());
        }
    }
    let mut groups = [String::new(), String::new(), String::new()];
    for (key, value) in values {
        let index = match key {
            "pts_time" => 0,
            "width" | "height" | "pix_fmt" | "interlaced_frame" => 1,
            _ => 2,
        };
        groups[index].push_str(&format!("{key}={value:?};"));
    }
    Ok(groups)
}
#[derive(Clone)]
struct Measured {
    frames: u64,
    duration: f64,
    subtitle_tracks: usize,
}

#[derive(Debug, PartialEq)]
struct Audit {
    hdr: crate::mkv::qsv_hdr::StaticHdr,
    frames: u64,
    video: [[u8; 32]; 3],
    other: BTreeMap<usize, [u8; 32]>,
}
fn dts_duration<'a>(duration: &'a str, samples: Option<&str>) -> &'a str {
    match (duration, samples) {
        ("0.010000" | "0.011000", Some("512")) => "512/48000",
        _ => duration,
    }
}
fn empty_probe_record(line: &str) -> bool {
    // Some ffprobe builds append a separator to an empty decoded subtitle
    // record. The packet records still carry the timestamps and hashes.
    matches!(line, "" | "subtitle" | "subtitle|")
}

fn scan(job: &Job, m: &Media, stage: &str, av1: bool) -> Result<Audit> {
    job.status(stage, 0.);
    let mut cmd = tool("ffprobe");
    cmd.args(["-threads", "8"]);
    cmd.args(["-show_entries","packet=stream_index,pts_time,duration_time,data_hash:frame=nb_samples,stream_index,pts_time,pix_fmt,width,height,color_range,color_space,color_primaries,color_transfer,interlaced_frame:frame_side_data=side_data_type,red_x,red_y,blue_x,blue_y,green_x,green_y,white_point_x,white_point_y,min_luminance,max_luminance,max_content,max_average","-show_data_hash","sha256","-of","compact"]);
    m.input(&mut cmd);
    let mut frames = 0u64;
    let mut hdr = crate::mkv::qsv_hdr::StaticHdr::default();
    let mut first = None;
    let mut last = 0.;
    let mut pictures = vec![0usize; m.streams().len()];
    let mut out_index = vec![usize::MAX; m.streams().len()];
    for (out, i) in m.output_order().into_iter().enumerate() {
        out_index[i] = out;
    }
    let mut video = [Sha256::new(), Sha256::new(), Sha256::new()];
    let mut record_frame = |fields: [String; 3]| {
        for (hash, group) in video.iter_mut().zip(fields) {
            hash.update((group.len() as u64).to_be_bytes());
            hash.update(group);
        }
    };
    let mut hashes = BTreeMap::<usize, Sha256>::new();
    let mut pending_dts = BTreeMap::<usize, (String, String)>::new();
    let limited = vc1_limited_default(&m.streams()[m.video]);
    let alias = full_hevc_alias(&m.streams()[m.video]);
    job.run(&mut cmd, LONG, |line| {
        if empty_probe_record(line) {
            return Ok(());
        }
        let field = |key: &str| line.split('|').find_map(|v| v.strip_prefix(key));
        let Some(i) = field("stream_index=").and_then(|v| v.parse::<usize>().ok()) else {
            return Err("Unexpected ffprobe record. Please update FFmpeg.".into());
        };
        if line.starts_with("frame|") && i == m.video {
            if frames == 0 && av1 {
                hdr = crate::mkv::qsv_hdr::StaticHdr::from_values(&frame_values(line, true)?);
            }
            // Some VAAPI packets put a zero-valued CLL OBU after the first
            // tile. Only restore both absent fields when the packet proves it.
            if frames == 0
                && m.streams()[i]["codec_name"] == "av1"
                && !line.contains("max_content=")
                && !line.contains("max_average=")
                && line.contains("max_luminance=")
            {
                let temp = tempfile::tempdir().map_err(|e| e.to_string())?;
                let path = temp.path().join("first.obu");
                packet(job, m, i, &path)?;
                let raw = fs::read(path).map_err(|e| e.to_string())?;
                if zero_cll(&raw) == Some(true) {
                    hdr.light = Some([0; 4]);
                    record_frame(frame_key(
                        &format!("{line}|max_content=0|max_average=0"),
                        av1,
                    )?);
                } else {
                    record_frame(frame_key(line, av1)?);
                }
            } else if alias {
                record_frame(checked_frame_key(line, av1, true)?);
            } else if limited && field("color_range=") == Some("unknown") {
                record_frame(frame_key(
                    &line.replace("|color_range=unknown", "|color_range=tv"),
                    av1,
                )?);
            } else {
                record_frame(frame_key(line, av1)?);
            }
            let t = field("pts_time=")
                .and_then(|v| v.parse::<f64>().ok())
                .filter(|t| t.is_finite())
                .ok_or("Invalid frame time.")?;
            first.get_or_insert(t);
            last = t;
            frames += 1;
            if frames.is_multiple_of(24) && m.duration > 0. {
                let t = field("pts_time=")
                    .and_then(|v| v.parse::<f64>().ok())
                    .unwrap_or_default();
                job.status(stage, (t / m.duration) as f32);
            }
        } else if line.starts_with("frame|") {
            if let Some((pts, duration)) = pending_dts.remove(&i) {
                let samples = field("nb_samples=").filter(|_| field("pts_time=") == Some(&pts));
                hashes
                    .entry(out_index[i])
                    .or_default()
                    .update(dts_duration(&duration, samples));
            }
        } else if line.starts_with("packet|") && i != m.video {
            let stream = m.streams().get(i).ok_or("Invalid stream number.")?;
            if out_index[i] == usize::MAX {
                return Ok(());
            }
            if cover(stream) {
                pictures[i] += 1;
            }
            let h = field("data_hash=SHA256:")
                .filter(|v| v.len() == 64)
                .ok_or("Missing stream checksum.")?;
            let entry = hashes.entry(out_index[i]).or_default();
            if let Some((_, duration)) = pending_dts.remove(&i) {
                entry.update(duration);
            }
            let pts = field("pts_time=").ok_or("Missing packet timestamp.")?;
            let duration = field("duration_time=").unwrap_or("");
            entry.update(pts);
            entry.update(h);
            if stream["codec_name"] == "dts"
                && stream["sample_rate"] == "48000"
                && stream["time_base"] == "1/1000"
                && pts != "N/A"
                && matches!(duration, "0.010000" | "0.011000")
            {
                pending_dts.insert(i, (pts.to_owned(), duration.to_owned()));
            } else {
                entry.update(duration);
            }
        }
        Ok(())
    })?;
    for (index, (_, duration)) in pending_dts {
        hashes.entry(out_index[index]).or_default().update(duration);
    }
    if frames == 0 {
        return Err("No decodable video frames.".into());
    }
    for (i, t) in m.streams().iter().enumerate() {
        if !m.keeps(i) {
            continue;
        }
        if cover(t) && pictures[i] != 1 {
            return Err("Expected one packet per cover image.".into());
        }
        if t["codec_type"] == "audio" && !hashes.contains_key(&out_index[i]) {
            return Err("Empty audio track.".into());
        }
        if t["codec_type"] == "attachment" && t["extradata_hash"].is_null() {
            return Err("Cannot verify attachment.".into());
        }
    }
    let duration = if frames > 1 {
        (last - first.unwrap()) * frames as f64 / (frames - 1) as f64
    } else {
        0.
    };
    let subtitle_tracks = m
        .streams()
        .iter()
        .enumerate()
        .filter(|(i, t)| t["codec_type"] == "subtitle" && hashes.contains_key(&out_index[*i]))
        .count();
    *job.measured.lock().unwrap() = Some(Measured {
        duration,
        frames,
        subtitle_tracks,
    });
    Ok(Audit {
        hdr,
        frames,
        video: video.map(|h| h.finalize().into()),
        other: hashes
            .into_iter()
            .map(|(k, h)| (k, h.finalize().into()))
            .collect(),
    })
}
pub fn size(n: u64) -> String {
    if n >= 1 << 30 {
        format!("{:.2} GiB", n as f64 / 1073741824.)
    } else {
        format!("{:.1} MiB", n as f64 / 1048576.)
    }
}
pub fn clock(s: f64) -> String {
    let n = s.round() as u64;
    match n {
        0 => "—".into(),
        1..=59 => format!("{n}s"),
        60..=3599 => format!("{}m {:02}s", n / 60, n % 60),
        _ => format!("{}h {:02}m", n / 3600, n % 3600 / 60),
    }
}
pub fn delta(before: u64, after: u64) -> String {
    if before == after {
        return "No space saved".into();
    }
    let diff = before.abs_diff(after);
    format!(
        "{} {}  ({:.1}%)",
        if after < before { "Save" } else { "Adds" },
        size(diff),
        100. * diff as f64 / before.max(1) as f64
    )
}
pub fn timestamp(text: &str) -> Result<u64> {
    let bad = "Enter a start time like 00:12:30, 12:30 or 750 seconds.";
    let parts: Vec<_> = text.trim().split(':').collect();
    if parts.len() > 3 {
        return Err(bad.into());
    }
    let mut time = 0u64;
    for (i, s) in parts.iter().enumerate() {
        if s.is_empty() || !s.bytes().all(|c| c.is_ascii_digit()) {
            return Err(bad.into());
        }
        let n = s.parse::<u64>().map_err(|_| bad)?;
        if i > 0 && n >= 60 {
            return Err(bad.into());
        }
        time = time
            .checked_mul(60)
            .and_then(|v| v.checked_add(n))
            .ok_or(bad)?;
    }
    Ok(time)
}
pub fn timecode(t: u64) -> String {
    format!("{:02}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
}

#[derive(Clone, Copy)]
pub struct Scene {
    pub start: u64,
    pub length: u32,
}
impl Scene {
    pub fn validate(self, duration: f64) -> Result<()> {
        if !(1..=120).contains(&self.length) {
            return Err("Choose 1 to 120 seconds.".into());
        }
        if !duration.is_finite()
            || self.start as f64 >= duration
            || self.start as f64 + self.length as f64 > duration + 0.001
        {
            return Err(
                "The sample must fit in the movie. Choose an earlier time or shorter length."
                    .into(),
            );
        }
        Ok(())
    }
}
#[derive(Debug)]
pub struct Sample {
    pub folder: PathBuf,
    pub original: u64,
    pub optimized: u64,
    pub actual_start: f64,
    pub duration: f64,
    pub frames: u64,
    pub subtitle_tracks: usize,
    pub estimate: Estimate,
}
// Stream copy may include the preceding random access point. Verify the first packet
// against the source at the requested seek, rather than claiming frame-accurate cuts.
fn first_packet(job: &Job, m: &Media, start: u64, expected: Option<&str>) -> Result<(f64, String)> {
    let mut c = tool("ffprobe");
    let interval = if expected.is_some() {
        format!("{}%+17", start.saturating_sub(15))
    } else {
        format!("{start}%+#1")
    };
    c.args([
        "-select_streams",
        &m.video.to_string(),
        "-read_intervals",
        &interval,
        "-show_packets",
        "-show_entries",
        "packet=pts_time,flags,data_hash",
        "-show_data_hash",
        "sha256",
        "-of",
        "compact",
    ]);
    m.input(&mut c);
    let mut key = None;
    job.run(&mut c, Duration::from_secs(45), |s| {
        let get = |name: &str| s.split('|').find_map(|part| part.strip_prefix(name));
        if let (Some(t), Some(hash), Some(flags)) =
            (get("pts_time="), get("data_hash=SHA256:"), get("flags="))
        {
            if flags.contains('K') && hash.len() == 64 && expected.is_none_or(|value| hash == value)
            {
                if key.is_some() {
                    return Err("Ambiguous sample keyframe.".into());
                }
                key = Some((
                    t.parse::<f64>().map_err(|_| "Invalid keyframe time.")?,
                    hash.to_owned(),
                ));
            }
        }
        Ok(())
    })?;
    key.ok_or_else(|| "Cannot verify the starting keyframe. Try another position.".into())
}

pub struct Settings<'a> {
    pub encoder: &'a Encoder,
    pub quality: usize,
    pub gpu: bool,
}
pub fn sample(
    job: &Job,
    m: &Media,
    parent: &Path,
    scene: Scene,
    settings: Settings<'_>,
) -> Result<Sample> {
    scene.validate(m.duration)?;
    if let Some(reason) = &m.blocked {
        return Err(reason.clone());
    }
    m.unchanged()?;
    job.status("Locating the selected scene", 0.);
    let (mut actual_start, hash) = first_packet(job, m, scene.start, None)?;
    if !actual_start.is_finite() || (actual_start - scene.start as f64).abs() > 15. {
        return Err("No nearby keyframe. Choose a different start time.".into());
    }
    let name = format!(
        "Sample-{}-{}s-",
        timecode(scene.start).replace(':', "-"),
        scene.length
    );
    let tmp = tempfile::Builder::new()
        .prefix(&name)
        .tempdir_in(parent)
        .map_err(|_| "Cannot create a sample folder beside the chosen output.")?;
    let src = tmp.path().join("Original.mkv");
    let dst = tmp.path().join("Optimized.mkv");
    job.status("Copying the original scene and its tracks", 0.);
    let mut c = tool("ffmpeg");
    c.args(["-nostdin", "-n", "-xerror", "-ss", &scene.start.to_string()]);
    m.input(&mut c);
    m.map_sample(&mut c);
    c.args([
        "-map_chapters",
        "-1",
        "-c",
        "copy",
        "-avoid_negative_ts",
        "make_zero",
        "-t",
        &scene.length.to_string(),
        "-fs",
        "4294967296",
    ])
    .arg(&src);
    job.run(&mut c, Duration::from_secs(600), |_| Ok(()))?;
    let clip = analyze(job, &src)?;
    let clip_hash = first_packet(job, &clip, 0, None)?.1;
    if clip_hash != hash && m.streams()[m.video]["codec_name"] == "vc1" {
        actual_start = first_packet(job, m, scene.start, Some(&clip_hash))?.0;
        if !actual_start.is_finite() || !(0.0..=15.0).contains(&(scene.start as f64 - actual_start))
        {
            return Err("No nearby VC-1 keyframe.".into());
        }
    } else if clip_hash != hash {
        return Err("Unexpected starting frame. Try another position.".into());
    }
    if clip.len >= 4294967296 {
        return Err("Incomplete excerpt or unexpected starting frame. Choose a shorter scene or another position.".into());
    }
    let start = Instant::now();
    encode(
        job,
        &clip,
        &dst,
        settings.encoder,
        settings.quality,
        settings.gpu,
    )?;
    let measured = job
        .measured
        .lock()
        .unwrap()
        .clone()
        .ok_or("Missing sample measurements.")?;
    if measured.duration + 0.15 < scene.length as f64 + (scene.start as f64 - actual_start).max(0.)
    {
        return Err("Video ended before the requested scene was complete.".into());
    }
    let optimized = fs::metadata(&dst).map_err(|e| e.to_string())?.len();
    let estimate = project(
        m.duration,
        &[(
            measured.duration,
            optimized,
            job.projected_time(start.elapsed(), m.len),
        )],
        0,
    )?;
    m.unchanged()?;
    job.check()?;
    Ok(Sample {
        folder: tmp.keep(),
        original: clip.len,
        optimized,
        actual_start,
        duration: measured.duration,
        frames: measured.frames,
        subtitle_tracks: measured.subtitle_tracks,
        estimate,
    })
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Estimate {
    pub bytes: u64,
    pub seconds: f64,
    pub scenes: usize,
    pub sampled: f64,
    pub low: u64,
    pub high: u64,
}
fn project(duration: f64, measurements: &[(f64, u64, f64)], fixed: u64) -> Result<Estimate> {
    if !duration.is_finite() || duration <= 0. || measurements.is_empty() {
        return Err("No reliable duration for this estimate.".into());
    }
    let (mut sampled, mut total, mut elapsed) = (0., 0., 0.);
    let (mut lo, mut hi) = (f64::INFINITY, 0_f64);
    for &(length, bytes, time) in measurements {
        if !length.is_finite() || length <= 0. || bytes == 0 || !time.is_finite() || time <= 0. {
            return Err("Incomplete sample.".into());
        }
        let rate = bytes as f64 / length;
        lo = lo.min(rate);
        hi = hi.max(rate);
        sampled += length;
        total += bytes as f64;
        elapsed += time;
    }
    let scaled = |rate: f64| fixed.saturating_add((duration * rate).round() as u64);
    Ok(Estimate {
        bytes: scaled(total / sampled),
        seconds: elapsed * duration / sampled,
        scenes: measurements.len(),
        sampled,
        low: scaled(lo),
        high: scaled(hi),
    })
}
pub fn estimate(job: &Job, m: &Media, enc: &Encoder, q: usize, gpu: bool) -> Result<Estimate> {
    if let Some(reason) = &m.blocked {
        return Err(reason.clone());
    }
    m.unchanged()?;
    if !m.duration.is_finite() || m.duration <= 0. {
        return Err("Unknown duration. Cannot estimate this file.".into());
    }
    let points: &[f64] = if m.duration <= 20. {
        &[0.]
    } else {
        &[0.12, 0.48, 0.83]
    };
    let mut measures = Vec::new();
    let mut fixed = 0u64;
    for (i, t) in m.streams().iter().enumerate() {
        if cover(t) {
            fixed += picture(job, m, i, None)?;
        } else if t["codec_type"] == "attachment" {
            fixed = fixed.saturating_add(t["extradata_size"].as_u64().unwrap_or(0));
        }
    }
    for (n, point) in points.iter().enumerate() {
        job.check()?;
        job.status(
            &format!("Sampling scene {} of {}", n + 1, points.len()),
            n as f32 / points.len() as f32,
        );
        let tmp = tempfile::tempdir().map_err(|e| e.to_string())?;
        let src = tmp.path().join("sample.mkv");
        let dst = tmp.path().join("encoded.mkv");
        let mut c = tool("ffmpeg");
        c.args([
            "-nostdin",
            "-n",
            "-ss",
            &format!("{:.3}", m.duration * point),
        ]);
        m.input(&mut c);
        m.map_sample(&mut c);
        c.args([
            "-map_chapters",
            "-1",
            "-c",
            "copy",
            "-avoid_negative_ts",
            "make_zero",
            "-t",
            if points.len() == 1 { "20" } else { "6" },
            "-fs",
            "536870912",
        ])
        .arg(&src);
        job.run(&mut c, Duration::from_secs(120), |_| Ok(()))?;
        let clip = analyze(job, &src)?;
        if clip.len >= 536870912 {
            return Err("Sample too large for a reliable estimate.".into());
        }
        // Use the very same encode and verification path, including the audio copies.
        let sub = Job {
            cancel: job.cancel.clone(),
            ..Default::default()
        };
        let start = Instant::now();
        encode(&sub, &clip, &dst, enc, q, gpu)?;
        if sub
            .checks
            .lock()
            .unwrap()
            .contains_key("cpu_decode_fallback")
        {
            job.record("cpu_decode_fallback", true);
        }
        let bytes = fs::metadata(dst).map_err(|e| e.to_string())?.len();
        measures.push((
            clip.duration,
            bytes,
            sub.projected_time(start.elapsed(), m.len),
        ));
    }
    m.unchanged()?;
    job.check()?;
    project(m.duration, &measures, fixed)
}

pub fn encode(
    job: &Job,
    m: &Media,
    dest: &Path,
    enc: &Encoder,
    q: usize,
    gpu_decode: bool,
) -> Result<String> {
    if let Some(reason) = &m.blocked {
        return Err(reason.clone());
    }
    if q > 2
        || !dest.is_absolute()
        || !dest
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("mkv"))
        || dest.symlink_metadata().is_ok()
    {
        return Err("Choose a new .mkv file. Existing files are never replaced.".into());
    }
    m.unchanged()?;
    let av1 = enc.codec.contains("av1");
    // Small samples fit in the file cache. Audit them while the hardware
    // encoder runs. Keep large HDD reads sequential and bounded.
    *job.overlap.lock().unwrap() = Duration::ZERO;
    let parallel = m.len <= PARALLEL_LIMIT
        && !enc.codec.starts_with("lib")
        && std::thread::available_parallelism().is_ok_and(|n| n.get() >= 8);
    let audit = || scan(job, m, "Checking original frames and tracks", av1);
    let before = if parallel { None } else { Some(audit()?) };

    m.unchanged()?;
    let dir = tempfile::tempdir_in(dest.parent().ok_or("Choose an output folder.")?)
        .map_err(|e| e.to_string())?;
    let tmp = dir.path().join("output.mkv");
    let mut c = tool("ffmpeg");
    c.args([
        "-n",
        "-nostdin",
        "-xerror",
        "-progress",
        "pipe:1",
        "-nostats",
        "-copyts",
    ]);
    enc.setup(&mut c);
    let mut native = gpu_decode && enc.device.is_some();
    if native && m.streams()[m.video]["codec_name"] == "vc1" {
        // A VAAPI encoder does not imply VC-1 decode support. A null sink
        // alone also accepts software frames after a failed driver setup.
        job.status("Testing VAAPI VC-1 decoding", 0.);
        let mut probe = tool("ffmpeg");
        enc.setup(&mut probe);
        probe.args([
            "-nostdin",
            "-xerror",
            "-hwaccel",
            "vaapi",
            "-hwaccel_output_format",
            "vaapi",
        ]);
        m.input(&mut probe);
        probe.args([
            "-map",
            &format!("0:{}", m.video),
            "-frames:v",
            "1",
            "-vf",
            "hwdownload,format=nv12",
            "-f",
            "null",
            "-",
        ]);
        if job
            .run(&mut probe, Duration::from_secs(15), |_| Ok(()))
            .is_err()
        {
            job.check()?;
            job.record("cpu_decode_fallback", true);
            native = false;
        }
    }
    if native {
        c.args(["-hwaccel", "vaapi", "-hwaccel_output_format", "vaapi"]);
    } else if gpu_decode && enc.device.is_none() && !enc.codec.starts_with("lib") {
        let backend = if enc.codec == "hevc_videotoolbox" {
            "videotoolbox"
        } else if cfg!(windows) {
            "d3d11va"
        } else {
            "auto"
        };
        let mut use_gpu = true;
        if cfg!(windows)
            && enc.codec.ends_with("_qsv")
            && m.streams()[m.video]["codec_name"] == "vc1"
        {
            job.status("Testing Intel VC-1 decoding", 0.);
            let mut probe = tool("ffmpeg");
            probe.args([
                "-nostdin",
                "-xerror",
                "-hwaccel",
                backend,
                "-hwaccel_output_format",
                "d3d11",
            ]);
            m.input(&mut probe);
            probe.args([
                "-map",
                &format!("0:{}", m.video),
                "-frames:v",
                "1",
                "-f",
                "null",
                "-",
            ]);
            if job
                .run(&mut probe, Duration::from_secs(15), |_| Ok(()))
                .is_err()
            {
                job.check()?;
                job.record("cpu_decode_fallback", true);
                use_gpu = false;
            }
        }
        if use_gpu {
            c.args(["-hwaccel", backend]);
        }
    }
    m.input(&mut c);
    let mut covers = Vec::new();
    for (i, stream) in m.streams().iter().enumerate() {
        if !m.keeps(i) {
            continue;
        }
        if cover(stream) {
            let name = stream["tags"]["filename"].as_str().unwrap_or("");
            if name.is_empty()
                || name.len() > 255
                || name.contains(['/', '\\', ':'])
                || name == "."
                || name == ".."
                || name.chars().any(char::is_control)
            {
                return Err("Unsupported cover attachment name.".into());
            }
            let path = dir.path().join(format!("cover-{i}.img"));
            picture(job, m, i, Some(&path))?;
            covers.push((stream, path));
        } else {
            c.args(["-map", &format!("0:{i}")]);
        }
    }
    c.args([
        "-map_metadata",
        "0",
        "-map_chapters",
        "0",
        "-c",
        "copy",
        "-enc_time_base:v:0",
        "demux",
        "-fps_mode:v:0",
        "passthrough",
        "-avoid_negative_ts",
        "disabled",
    ]);
    enc.args(
        &mut c,
        q,
        m.streams()[m.video]["pix_fmt"] == "yuv420p10le",
        native,
    );
    // SVT omits the CLL OBU for an explicit 0/0. Reserve its fixed-size
    // slot only in the private staging file, then restore the source bytes
    // before the normal per-frame audit and atomic publication.
    let reserve_light =
        enc.codec == "libsvtav1" && before.as_ref().is_some_and(|a| a.hdr.light == Some([0; 4]));
    if reserve_light {
        c.args(["-svtav1-params", "content-light=1,1"]);
    }
    let full_x265 = full_vc1_x265(&m.streams()[m.video], enc.codec);
    if full_x265 {
        c.args(["-color_range:v:0", "pc"]);
    } else if vc1_limited_default(&m.streams()[m.video]) {
        c.args(["-color_range:v:0", "tv"]);
    }
    for (offset, (art, path)) in covers.iter().enumerate() {
        let out = m.output_order().len() - covers.len() + offset;
        c.arg("-attach").arg(path);
        for tag in ["filename", "mimetype", "title", "language"] {
            if let Some(value) = art["tags"][tag].as_str() {
                c.arg(format!("-metadata:s:{out}"))
                    .arg(format!("{tag}={value}"));
            }
        }
    }
    for (i, stream) in m
        .output_order()
        .into_iter()
        .map(|i| &m.streams()[i])
        .filter(|s| !cover(s))
        .enumerate()
    {
        c.arg(format!("-disposition:{i}"))
            .arg(if stream["disposition"]["default"] == 1 {
                "+default"
            } else {
                "-default"
            });
    }
    c.arg(&tmp);
    job.status("Encoding video and copying tracks", 0.);
    let mut run_encoder = || {
        job.run(&mut c, LONG, |s| {
            if let Some(t) = s
                .strip_prefix("out_time_us=")
                .and_then(|s| s.parse::<f64>().ok())
            {
                job.status(
                    "Encoding video and copying tracks",
                    (t / 1e6 / m.duration.max(0.001)) as f32,
                );
            }
            Ok(())
        })
    };
    let before = if let Some(before) = before {
        run_encoder()?;
        before
    } else {
        std::thread::scope(|scope| -> Result<Audit> {
            let audit_job = Job {
                cancel: job.cancel.clone(),
                ..Default::default()
            };
            let wall = Instant::now();
            let handle = scope.spawn(move || {
                let start = Instant::now();
                let checked = scan(&audit_job, m, "Checking source", av1);
                (checked, start.elapsed())
            });
            let start = Instant::now();
            let encoded = run_encoder();
            let encoding = start.elapsed();
            let (checked, auditing) = handle
                .join()
                .map_err(|_| "Source verification stopped unexpectedly.")?;
            *job.overlap.lock().unwrap() = (encoding + auditing).saturating_sub(wall.elapsed());
            encoded?;
            checked
        })?
    };
    job.record("encode", true);
    if reserve_light || (enc.codec == "av1_qsv" && before.hdr.has_metadata()) {
        job.status("Restoring AV1 static HDR metadata", 0.);
        before
            .hdr
            .restore(&tmp, job)
            .map_err(|error| error.to_string())?;
    }
    if native {
        job.record("hardware", true);
    }
    job.status("Checking output metadata", 0.);
    let output = inspect_media(job, &tmp, full_x265)?;
    if full_x265 && output.streams()[output.video]["color_range"] != "pc" {
        job.record("hdr", false);
        return Err("The VC-1 video lost its full range. Output discarded.".into());
    }
    let layout = output.layout() == m.layout();
    job.record("layout", layout);
    if output.blocked.is_some()
        || !layout
        || output.streams()[output.video]["codec_name"] != if av1 { "av1" } else { "hevc" }
    {
        return Err(
            "Track layout, flags, attachments, geometry or chapters changed. Output discarded."
                .into(),
        );
    }
    let after = scan(job, &output, "Verifying frames, HDR and stream hashes", av1)?;
    let mut failed = Vec::new();
    for (i, (id, label)) in [
        ("time", "frame timing"),
        ("size", "resolution or bit depth"),
        ("hdr", "colour or HDR metadata"),
    ]
    .into_iter()
    .enumerate()
    {
        let same = before.video[i] == after.video[i] && before.frames == after.frames;
        job.record(id, same);
        if !same {
            failed.push(label);
        }
    }
    for kind in ["audio", "subtitle", "artwork"] {
        let mut present = false;
        let same = m
            .output_order()
            .into_iter()
            .enumerate()
            .filter(|(_, index)| {
                let t = &m.streams()[*index];
                if kind == "artwork" {
                    cover(t) || t["codec_type"] == "attachment"
                } else {
                    t["codec_type"] == kind
                }
            })
            .all(|(i, _)| {
                present = true;
                before.other.get(&i) == after.other.get(&i)
            });
        if present {
            job.record(kind, same);
        }
    }
    if before.other != after.other {
        return Err("Copied track data or timing changed. Output discarded.".into());
    }
    if before != after {
        return Err(format!(
            "Verification failed for {}. Output discarded.",
            failed.join(", ")
        ));
    }
    m.unchanged()?;
    job.check()?;
    // A same-filesystem hard link publishes the complete file atomically without replacing a race winner.
    fs::hard_link(&tmp, dest)
        .map_err(|e| format!("Cannot safely publish on this filesystem. {e}"))?;
    Ok(format!(
        "Saved {}  ·  {} frames checked  ·  {} → {}  ·  {}.\n{}",
        if av1 { "AV1" } else { "HEVC" },
        after.frames,
        size(m.len),
        size(output.len),
        delta(m.len, output.len),
        dest.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn discover_paired_tools_without_searching_relative_paths() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_owned();
        for suffix in [".exe", ""] {
            let dirs = [PathBuf::from("."), root.clone()];
            fs::write(root.join(format!("ffmpeg{suffix}")), []).unwrap();
            assert!(media_tools(dirs.clone(), suffix).is_none());
            fs::write(root.join(format!("ffprobe{suffix}")), []).unwrap();
            assert_eq!(media_tools(dirs, suffix), Some(root.clone()));
        }
    }
    #[test]
    fn dts_rounding_requires_a_matching_decoded_frame() {
        assert_eq!(
            dts_duration("0.010000", Some("512")),
            dts_duration("0.011000", Some("512"))
        );
        for samples in [None, Some("1024")] {
            assert_ne!(
                dts_duration("0.010000", samples),
                dts_duration("0.011000", samples)
            );
        }
        assert_ne!(
            dts_duration("0.012000", Some("512")),
            dts_duration("0.011000", Some("512"))
        );
    }
    #[test]
    fn only_empty_subtitle_markers_and_blank_lines_are_skipped() {
        for line in ["", "subtitle", "subtitle|"] {
            assert!(empty_probe_record(line));
        }
        for line in [
            "subtitle||",
            "subtitle|stream_index=2",
            "subtitle|unexpected",
            "packet|stream_index=2|pts_time=1.000000|data_hash=SHA256:bad",
            "frame|stream_index=0",
        ] {
            assert!(!empty_probe_record(line), "{line}");
        }
    }
    #[test]
    fn x265_full_range_requires_explicit_stream_and_frame_signals() {
        let mut src = json!({"codec_name":"vc1","pix_fmt":"yuv420p","color_range":"pc"});
        assert!(full_vc1_x265(&src, "libx265"));
        assert!(!full_vc1_x265(&src, "hevc_vaapi"));
        let mut dst = json!({"codec_name":"hevc","pix_fmt":"yuvj420p","color_range":"pc"});
        assert!(full_hevc_alias(&dst));
        let base = frame_key("frame|pts_time=0|pix_fmt=yuv420p|color_range=pc", false).unwrap();
        let alias = "frame|pts_time=0|pix_fmt=yuvj420p";
        assert_eq!(
            base,
            checked_frame_key(&format!("{alias}|color_range=pc"), false, true).unwrap()
        );
        assert_ne!(
            base,
            frame_key(&format!("{alias}|color_range=pc"), false).unwrap()
        );
        assert!(checked_frame_key(alias, false, true).is_err());
        for range in ["tv", "unknown"] {
            src["color_range"] = json!(range);
            dst["color_range"] = json!(range);
            assert!(!full_vc1_x265(&src, "libx265"));
            assert!(!full_hevc_alias(&dst));
            assert!(
                checked_frame_key(&format!("{alias}|color_range={range}"), false, true).is_err()
            );
            assert_ne!(
                base[2],
                frame_key(
                    &format!("frame|pts_time=0|pix_fmt=yuv420p|color_range={range}"),
                    false
                )
                .unwrap()[2]
            );
        }
        for fmt in ["yuv420p10le", "yuvj422p"] {
            assert_ne!(
                base[1],
                frame_key(
                    &format!("frame|pts_time=0|pix_fmt={fmt}|color_range=pc"),
                    false
                )
                .unwrap()[1]
            );
        }
    }
    #[test]
    fn vc1_missing_colour_only_defaults_the_range() {
        let mut v = json!({"codec_name":"vc1","pix_fmt":"yuv420p"});
        assert!(vc1_limited_default(&v));
        for key in [
            "color_range",
            "color_space",
            "color_transfer",
            "color_primaries",
        ] {
            v[key] = json!("unknown");
        }
        assert!(vc1_limited_default(&v));
        for (key, value) in [
            ("codec_name", "h264"),
            ("pix_fmt", "yuv420p10le"),
            ("color_range", "pc"),
            ("color_range", "tv"),
            ("color_transfer", "smpte2084"),
            ("color_transfer", "arib-std-b67"),
            ("color_space", "bt709"),
            ("color_primaries", "bt709"),
        ] {
            let mut other = v.clone();
            other[key] = json!(value);
            assert!(!vc1_limited_default(&other), "{key}={value}");
        }
    }
    #[test]
    fn limited_default_for_bt709_vc1() {
        let mut video = json!({"codec_name":"vc1","pix_fmt":"yuv420p","color_space":"bt709","color_transfer":"bt709","color_primaries":"bt709"});
        assert!(vc1_limited_default(&video));
        video["color_range"] = json!("pc");
        assert!(!vc1_limited_default(&video));
        video["color_range"] = json!("unknown");
        video["codec_name"] = json!("hevc");
        assert!(!vc1_limited_default(&video));
    }
    #[test]
    fn intel_hevc_preserves_decode_order_for_irregular_timestamps() {
        for codec in ["hevc_qsv", "av1_qsv", "hevc_nvenc"] {
            let encoder = Encoder {
                codec,
                device: None,
            };
            for ten_bit in [false, true] {
                let mut command = Command::new("ffmpeg");
                encoder.args(&mut command, 1, ten_bit, false);
                let args: Vec<_> = command.get_args().collect();
                assert_eq!(
                    args.windows(2)
                        .any(|pair| pair[0] == "-bf:v:0" && pair[1] == "0"),
                    codec == "hevc_qsv"
                );
            }
        }
    }
    #[test]
    fn platform_encoders_use_ten_bit_surfaces() {
        for codec in [
            "av1_amf",
            "hevc_amf",
            "av1_nvenc",
            "av1_qsv",
            "hevc_qsv",
            "hevc_videotoolbox",
        ] {
            let enc = Encoder {
                codec,
                device: None,
            };
            let mut cmd = Command::new("ffmpeg");
            enc.args(&mut cmd, 1, true, false);
            let args = cmd.get_args().collect::<Vec<_>>();
            assert!(args
                .windows(2)
                .any(|a| a[0] == "-pix_fmt" && a[1] == "p010le"));
            if codec == "hevc_videotoolbox" {
                assert!(args.windows(2).any(|a| a[0] == "-allow_sw" && a[1] == "0"));
            }
        }
    }
    #[test]
    fn pictures_are_not_video_layers() {
        let mut pic = json!({"codec_type":"video","codec_name":"mjpeg","disposition":{"attached_pic":1},"tags":{"mimetype":"image/jpeg"}});
        assert!(cover(&pic) && !movie(&pic));
        pic["disposition"]["attached_pic"] = json!(0);
        assert!(movie(&pic));
        pic["disposition"]["attached_pic"] = json!(1);
        pic["codec_name"] = json!("hevc");
        assert!(movie(&pic));
        pic["codec_name"] = json!("png");
        pic["tags"]["mimetype"] = json!("image/png");
        assert!(cover(&pic));
        pic["disposition"]["multilayer"] = json!(1);
        assert!(movie(&pic));
    }

    #[test]
    fn first_packet_requires_explicit_zero_light_levels() {
        let packet = [0x1a, 1, 0x10, 0x22, 1, 0, 0x2a, 6, 1, 0, 0, 0, 0, 0x80];
        assert_eq!(zero_cll(&packet), Some(true));
        for end in 0..packet.len() {
            assert_ne!(zero_cll(&packet[..end]), Some(true));
        }
        for i in 9..13 {
            let mut changed = packet;
            changed[i] = 1;
            assert_ne!(zero_cll(&changed), Some(true));
        }
        assert_ne!(
            zero_cll(&[packet.as_slice(), &packet[6..]].concat()),
            Some(true)
        );
        assert_ne!(
            zero_cll(&[packet.as_slice(), packet.as_slice()].concat()),
            Some(true)
        );
        let mut hidden = packet;
        hidden[4] = 9;
        assert_ne!(zero_cll(&hidden), Some(true));
        assert_ne!(
            frame_key("frame|pts_time=0|max_content=0|max_average=0", true).unwrap(),
            frame_key("frame|pts_time=0|max_content=1|max_average=0", true).unwrap()
        );
    }

    #[test]
    #[ignore = "requires a supplied local MKV and working encoder"]
    fn verified_sample_pair() {
        let job = Job::default();
        let path = PathBuf::from(std::env::var_os("MKVCRAFT_TEST_VIDEO").unwrap());
        let m = analyze(&job, &path).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let list = detect(&job).unwrap();
        let enc = list
            .iter()
            .find(|e| e.codec == std::env::var("MKVCRAFT_ENCODER").unwrap())
            .unwrap();
        let run = |job: &Job, t| {
            sample(
                job,
                &m,
                dir.path(),
                Scene {
                    start: t,
                    length: 3,
                },
                Settings {
                    encoder: enc,
                    quality: 1,
                    gpu: enc.device.is_some(),
                },
            )
        };
        let cancelled = Job::default();
        cancelled.cancel();
        assert!(run(&cancelled, 0).is_err());
        assert!(run(&job, u64::MAX).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        let result = run(&job, 1).unwrap();
        assert!(result.frames > 0 && result.duration >= 2.85);
        assert_eq!(fs::read_dir(&result.folder).unwrap().count(), 2);
        for file in ["Original.mkv", "Optimized.mkv"] {
            assert!(result.folder.join(file).is_file());
        }
        for k in ["encode", "time", "size", "hdr"] {
            assert_eq!(job.checks.lock().unwrap().get(k), Some(&true));
        }
        m.unchanged().unwrap();
    }
    #[test]
    fn scene_bounds_and_timestamp() {
        assert_eq!(timestamp("01:02:03").unwrap(), 3723);
        assert_eq!(timestamp("65:02").unwrap(), 3902);
        for s in [
            "00:60:02",
            "5:",
            ":20",
            "-1",
            "1.3",
            "1:2:3:4",
            "18446744073709551615:59",
        ] {
            assert!(timestamp(s).is_err())
        }
        assert!(Scene {
            start: 5,
            length: 5
        }
        .validate(10.)
        .is_ok());
        for (start, length) in [(0, 0), (0, 121), (10, 1), (9, 2)] {
            assert!(Scene { start, length }.validate(10.).is_err())
        }
    }
    #[test]
    fn projections_count_fixed_attachments_once() {
        let e = project(60., &[(5., 500, 3.), (10., 2000, 6.)], 40).unwrap();
        assert_eq!(
            (e.bytes, e.low, e.high, e.seconds),
            (10040, 6040, 12040, 36.)
        );
        assert!(project(f64::NAN, &[], 0).is_err());
        assert!(project(60., &[(0., 1, 2.)], 0).is_err());
        assert!(delta(300, 400).contains("Adds"));
        assert!(delta(400, 300).contains("25.0%"));
    }
    #[test]
    fn separate_preservation_results() {
        let base = frame_key("frame|pts_time=0|width=3840|max_content=1000", true).unwrap();
        let hdr = frame_key("frame|pts_time=0|width=3840|max_content=500", true).unwrap();
        assert_eq!(base[..2], hdr[..2]);
        assert_ne!(base[2], hdr[2]);
        let timing = frame_key("frame|pts_time=1|width=3840|max_content=1000", true).unwrap();
        assert_ne!(base[0], timing[0]);
        assert_eq!(base[1..], timing[1..]);
    }
    #[test]
    fn timestamps_are_not_hdr_metadata() {
        assert!(frame_key("frame|pts_time=2094.000000|width=3840", true).is_ok());
        assert!(frame_key("frame|pts_time=0|side_data_type=SMPTE 2094-40", true).is_err());
        assert!(frame_key(
            "frame|pts_time=0|side_data_type=HDR Dynamic Metadata SMPTE2094-40",
            true
        )
        .is_err());
    }
    #[test]
    fn preserve() {
        for label in [
            "DOVI configuration record",
            "Dolby Vision RPU Data",
            "HDR Dynamic Metadata SMPTE2094-40",
            "Film grain parameters",
            "A53 Closed Captions",
        ] {
            assert!(dynamic(label));
        }
        let key = |v: &str| frame_key(&format!("frame|pts_time=0|red_x={v}"), true).unwrap();
        assert_eq!(key("34000/50000"), key("17/25"));
        assert_ne!(key("34000/50000"), key("16/25"));
        assert!(frame_key("frame|pts_time=0|interlaced_frame=1", true).is_err());
        let job = Job::default();
        job.cancel();
        assert!(job.check().is_err());
    }
    #[test]
    #[ignore = "requires a synthetic MKV and a local encoder"]
    fn synthetic() {
        let job = Job::default();
        let found = detect(&job).unwrap();
        println!("{found:?}");
        let path = PathBuf::from(std::env::var_os("MKVCRAFT_TEST_VIDEO").unwrap());
        let mut m = analyze(&job, &path).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("movie.mkv");
        let encoder = found
            .iter()
            .find(|e| e.codec == std::env::var("MKVCRAFT_ENCODER").unwrap_or_default())
            .expect("Requested encoder unavailable");
        let gpu = std::env::var_os("GPU_DECODE").is_some();
        let predicted = estimate(&job, &m, encoder, 1, gpu).unwrap();
        assert!(predicted.bytes > 0 && predicted.seconds > 0.);
        println!("Estimate {predicted:?}");
        assert!(encode(&job, &m, &path, encoder, 0, gpu).is_err());
        assert!(m.blocked.is_none(), "{:?}", m.blocked);
        m.blocked = Some("Blocked".into());
        assert!(encode(&job, &m, &dest, encoder, 0, gpu).is_err());
        m.blocked = None;
        let cancelled = Job::default();
        let stop = cancelled.clone();
        let cancel = std::thread::spawn(move || {
            for _ in 0..500 {
                if stop.progress.lock().unwrap().0.starts_with("Encoding") {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            stop.cancel();
        });
        assert!(encode(&cancelled, &m, &dest, encoder, 1, gpu)
            .unwrap_err()
            .contains("Cancelled"));
        cancel.join().unwrap();
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        println!("{}", encode(&job, &m, &dest, encoder, 1, gpu).unwrap());
        let report = job.checks.lock().unwrap().clone();
        println!("Checks {report:?}");
        for (key, _) in m.checklist() {
            assert_eq!(report.get(key), Some(&true));
        }
        assert_eq!(report.get("encode"), Some(&true));
        assert!(encode(&job, &m, &dest, encoder, 1, gpu).is_err());
    }
}

#[test]
#[ignore = "requires an MKV excerpt with TrueHD and subtitles, plus VAAPI AV1"]
fn filtered_tracks_optimizer() -> Result<()> {
    let job = Job::default();
    let src = PathBuf::from(std::env::var_os("TRACK_FIRST").unwrap());
    let dir = tempfile::tempdir().unwrap();
    let mut m = analyze(&job, &src)?;
    let enc = detect(&job)?
        .into_iter()
        .find(|e| e.codec == "av1_vaapi")
        .unwrap();
    for r in &mut m.tracks {
        r.keep = r.codec.to_lowercase().contains("truehd")
    }
    m.tracks.iter_mut().rev().find(|r| !r.audio).unwrap().keep = true;
    assert_eq!(
        m.output_order().len(),
        3 + m
            .streams()
            .iter()
            .filter(|s| cover(s) || s["codec_type"] == "attachment")
            .count()
    );
    assert!(estimate(&job, &m, &enc, 1, true)?.bytes > 0);
    let clip = sample(
        &job,
        &m,
        dir.path(),
        Scene {
            start: 2,
            length: 5,
        },
        Settings {
            encoder: &enc,
            quality: 1,
            gpu: true,
        },
    )?;
    for name in ["Original.mkv", "Optimized.mkv"] {
        assert_eq!(analyze(&job, &clip.folder.join(name))?.tracks.len(), 2);
    }
    let dst = dir.path().join("Full.mkv");
    encode(&job, &m, &dst, &enc, 1, true)?;
    let result = analyze(&job, &dst)?;
    assert_eq!(result.tracks.len(), 2);
    assert!(result.tracks[0].lossless);
    assert_eq!(result.tracks[1].language, m.tracks.last().unwrap().language);
    Ok(())
}
