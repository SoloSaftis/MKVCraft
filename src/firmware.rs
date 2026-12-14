//! Pinned offline catalogue, read-only drive diagnostics, and isolated update sessions.
//! Never authorize an image by its file name. Only the pinned tool may issue writes.
use crate::source::{self, Drive};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Cursor, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::{Duration, Instant},
};

const FIND: &str = "https://freemkv.org/firmware/find/";
pub const TOOL_URL:&str="https://github.com/freemkv/freemkv-firmware/releases/download/v0.18.4/freemkv-flash-x86_64-windows.zip";
const TOOL_SHA: &str = "941ce2613212566a8cedfa3bacd2c28dc63bcd8bbaaf53818ac41a30ad79f798";
const SDF_SHA: &str = "2d00c35334f203164562bdb1c1f9d1776431ca2b64a0c5c73f1610e3b91ccf63";
const MAX: u64 = 16 << 20;
pub static DEVICE: Mutex<()> = Mutex::new(());
type Result<T> = std::result::Result<T, String>;
pub fn library_folder() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.ancestors().skip(1).take(3).find(|p| {
            (p.join("Cargo.toml").is_file() || Some(*p) == exe.parent())
                && p.join("firmware/catalog.tsv").is_file()
                && p.join("firmware/imported").is_dir()
        }) {
            return dir.join("firmware");
        }
    }
    folder()
}

// Flash sessions and their lock always stay in per-user storage.
fn folder() -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
            .unwrap_or_else(std::env::temp_dir)
            .join("MKVCraft/firmware")
    }
    #[cfg(not(target_os = "linux"))]
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("MKVCraft/firmware")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Image {
    pub hash: &'static str,
    pub size: u64,
    pub family: &'static str,
    maker: &'static str,
    pub model: &'static str,
    pub revision: &'static str,
    platform: &'static str,
    destination: &'static str,
    pub oem: bool,
    raw: &'static str,
    pub name: &'static str,
}
// The publisher inventory can establish the identity of installed firmware.
// It is never itself a list of proposed targets.
fn inventory() -> impl Iterator<Item = Image> {
    include_str!("../firmware/catalog.tsv").lines().filter_map(|row| {
        let fields: [&str; 11] = row.split('\t').collect::<Vec<_>>().try_into().ok()?;
        let [hash, size, family, maker, model, revision, platform, destination, origin, raw, name] = fields;
        Some(Image {
            hash, size: size.parse().ok()?, family, maker, model, revision,
            platform, destination, oem: origin == "oem", raw, name
        })
    })
}
// Exact OEM hashes and identities reviewed against both the MakeMKV SDF
// list and its native UHD drive guide. See README for evidence and limits.
pub fn catalog() -> impl Iterator<Item = Image> {
    static APPROVED: std::sync::LazyLock<Vec<Image>> = std::sync::LazyLock::new(|| {
        let allowed = include_str!("../firmware/libredrive.tsv");
        inventory()
            .filter(|i| {
                i.oem
                    && i.family == "pioneer"
                    && i.maker == "PIONEER"
                    && allowed.lines().any(|line| {
                        line.split('\t').eq([
                            i.hash,
                            i.model,
                            i.revision,
                            i.platform,
                            i.destination,
                        ])
                    })
            })
            .collect()
    });
    APPROVED.iter().copied()
}

pub fn change_needed(d: &Drive, report: &Libre) -> Result<()> {
    if report.values[0].eq_ignore_ascii_case("enabled") {
        return Err("LibreDrive is already enabled. Keep the installed firmware.".into());
    }
    if catalog().any(|i| matches_drive(i, d) && i.revision == d.info.firmware) {
        return Err("The installed revision is listed for LibreDrive on UHD hardware. Keep it and check the current MakeMKV SDF data first.".into());
    }
    if !matches!(report.values[0].as_str(), "Not supported" | "Unsupported")
        || report.values[5] == "Yes"
        || report.values[6] == "Yes"
    {
        return Err(
            "No confirmed need for a firmware change. Check MakeMKV and current SDF data first."
                .into(),
        );
    }
    Ok(())
}
fn digest(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}
pub(crate) fn bounded(path: &Path, max: u64) -> Result<Vec<u8>> {
    let md = fs::symlink_metadata(path).map_err(|_| "Cannot find the selected file.")?;
    if !md.is_file() || crate::vfs::is_link(&md) || md.len() > max || md.len() == 0 {
        return Err("Choose a regular file within the size limit.".into());
    }
    let mut buf = Vec::new();
    File::open(path)
        .and_then(|f| f.take(max + 1).read_to_end(&mut buf))
        .map_err(|e| e.to_string())?;
    if buf.len() as u64 != md.len() {
        return Err("File changed while reading.".into());
    }
    Ok(buf)
}
fn create(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut f =
        File::create_new(path).map_err(|e| format!("Cannot create {}. {e}", path.display()))?;
    if let Err(e) = f.write_all(bytes).and_then(|_| f.sync_all()) {
        drop(f);
        let _ = fs::remove_file(path);
        return Err(e.to_string());
    }
    Ok(())
}
pub struct Bundled {
    pub name: &'static str,
    pub hash: &'static str,
    data: &'static [u8],
}
static BUNDLED: &[Bundled] = include!(concat!(env!("OUT_DIR"), "/firmware_pack.rs"));
pub fn bundled() -> impl Iterator<Item = &'static Bundled> {
    BUNDLED
        .iter()
        .filter(|b| catalog().any(|i| i.hash == b.hash && i.name == b.name))
}

/// The local pack manifest confirms copy integrity only. The catalogue and
/// OEM checks in identify and Plan still govern eligibility for a write.
pub fn unpack(dir: &Path, stop: &AtomicBool) -> Result<String> {
    if bundled().next().is_none() {
        return Err("This build contains no bundled images.".into());
    }
    fs::create_dir_all(dir).map_err(|_| "Cannot create firmware library.")?;
    if crate::vfs::is_link(&fs::symlink_metadata(dir).map_err(|_| "Cannot inspect library.")?) {
        return Err("Choose a normal directory for the firmware library.".into());
    }
    for item in bundled() {
        if stop.load(Ordering::Relaxed) {
            return Err("Stopped. Previously extracted images are retained.".into());
        }
        if digest(item.data) != item.hash {
            return Err("Embedded image checksum mismatch.".into());
        }
        let file = dir.join(item.name);
        if !file
            .try_exists()
            .map_err(|_| "Cannot inspect existing firmware.")?
        {
            let mut tmp = tempfile::NamedTempFile::new_in(dir)
                .map_err(|_| "Cannot create a temporary image.")?;
            tmp.write_all(item.data)
                .and_then(|_| tmp.as_file().sync_all())
                .map_err(|_| "Cannot write firmware image.")?;
            tmp.persist_noclobber(&file)
                .map_err(|_| "Cannot save firmware. Existing files are preserved.")?;
        }
        if digest(&bounded(&file, MAX)?) != item.hash {
            return Err(format!("{} differs. Nothing overwritten.", item.name));
        }
    }
    Ok(format!(
        "Verified {} offline images. Device safety checks still apply.",
        bundled().count()
    ))
}

pub fn matches_drive(i: Image, d: &Drive) -> bool {
    let maker = d.info.maker.trim();
    let mut model = d.info.model.trim();
    for prefix in ["BD-RW", "BD-RE", "BD-ROM", "BDR RW", "BDR RE"] {
        if let Some(m) = model.strip_prefix(prefix) {
            model = m.trim();
            break;
        }
    }
    maker.eq_ignore_ascii_case(i.maker) && model.eq_ignore_ascii_case(i.model)
}
pub fn identify(path: &Path) -> Result<Image> {
    let bytes = bounded(path, MAX)?;
    let hash = digest(&bytes);
    let mut candidates = catalog().filter(|i| {
        (i.hash == hash && bytes.len() as u64 == i.size)
            || (i.raw == hash && bytes.len() == 2097152)
    });
    let item = candidates
        .next()
        .ok_or("No verified LibreDrive UHD match. This file is blocked.")?;
    if candidates.next().is_some() {
        return Err("Ambiguous image identity. Select a complete package.".into());
    }
    Ok(item)
}

const PUBLIC: &str = "https://pub-10fe57a98db44568abcfb5db130d3b3f.r2.dev";
fn published_list(page: &str) -> Result<Vec<(Image, String)>> {
    let public = PUBLIC;
    if page.contains("id=\"firmware-download-config\"") || !page.contains(&format!("\"{public}\""))
    {
        return Err("Direct downloads are unavailable. Open the publisher’s finder and select your downloaded TAR here.".into());
    }
    let published = page
        .split_once("\"packages\"")
        .and_then(|(_, tail)| {
            serde_json::Deserializer::from_str(tail.trim_start().strip_prefix(':')?)
                .into_iter::<Vec<serde_json::Value>>()
                .next()?
                .ok()
        })
        .ok_or("The catalogue format changed. Use the publisher’s download page.")?;
    let keys: std::collections::HashSet<_> = published
        .iter()
        .filter_map(|v| v.get("k")?.as_str())
        .collect();
    let list: Vec<_> = catalog()
        .filter_map(|i| {
            let key = format!("fw/{}/{}.tar", i.family, i.hash);
            keys.contains(key.as_str()).then_some((i, key))
        })
        .collect();
    if list.is_empty() {
        return Err("No direct downloads match the trusted catalogue.".into());
    }
    Ok(list)
}

pub fn sync(dest: &Path, stop: &AtomicBool, progress: impl Fn(usize, usize)) -> Result<String> {
    // Only the public catalogue and publisher-provided downloads are used.
    if stop.load(Ordering::Relaxed) {
        return Err("Stopped before downloading.".into());
    }
    let Ok(html) = crate::updates::fetch(FIND, 16 << 20) else {
        return crate::firmware_archive::download(dest, stop, progress);
    };
    let page = std::str::from_utf8(&html).map_err(|_| "Unreadable firmware directory.")?;
    // The publisher also distributes a complete public release archive.
    // Never derive individual URLs from the gated finder.
    let Ok(list) = published_list(page) else {
        return crate::firmware_archive::download(dest, stop, progress);
    };
    if list.len() != catalog().count() {
        return crate::firmware_archive::download(dest, stop, progress);
    }
    let mut count = 0;
    for (i, key) in &list {
        if stop.load(Ordering::Relaxed) {
            return Ok(format!("Stopped after verifying {count} packages."));
        }
        let path = dest.join(i.name);
        if !path.exists() {
            let bytes = crate::updates::fetch(&format!("{PUBLIC}/{key}"), i.size)?;
            if digest(&bytes) != i.hash || bytes.len() as u64 != i.size {
                return Err(format!(
                    "Checksum mismatch for {}. Download stopped.",
                    i.name
                ));
            }
            create(&path, &bytes)?;
            std::thread::sleep(Duration::from_millis(500));
        }
        if digest(&bounded(&path, MAX)?) != i.hash {
            return Err(format!(
                "{} differs from the catalogue. Nothing overwritten.",
                i.name
            ));
        }
        count += 1;
        progress(count, list.len());
    }
    Ok(format!(
        "{count} published packages checked in {}.",
        dest.display()
    ))
}

fn command(exe: &Path) -> Command {
    let mut c = Command::new(exe);
    c.current_dir(exe.parent().unwrap()).stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x08000000);
    }
    c
}
fn read_command(mut c: Command, seconds: u64) -> Result<String> {
    let mut child = c
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let stdout = child.stdout.take().unwrap();
    let out = std::thread::spawn(move || {
        let mut b = Vec::new();
        stdout.take(131073).read_to_end(&mut b).map(|_| b)
    });
    let now = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            if !status.success() {
                return Err(format!("Tool refused the request or failed ({status})."));
            }
            let bytes = out
                .join()
                .map_err(|_| "Tool output interrupted.")?
                .map_err(|e| e.to_string())?;
            if bytes.len() > 131072 {
                return Err("Unexpected tool output size.".into());
            }
            return Ok(String::from_utf8_lossy(&bytes).into_owned());
        }
        if now.elapsed() > Duration::from_secs(seconds) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Read-only check timed out.".into());
        }
        std::thread::sleep(Duration::from_millis(80));
    }
}

#[derive(Clone, Debug, Default)]
pub struct Libre {
    pub values: [String; 8],
}
pub const LABELS: [&str; 8] = [
    "Status",
    "Drive platform",
    "Firmware type",
    "Firmware version",
    "DVD all regions",
    "BD raw data read",
    "BD raw metadata read",
    "Unrestricted read speed",
];
fn parse_info(text: &str) -> Result<Libre> {
    let section = text
        .split("Embedded Info Strings:")
        .skip(1)
        .filter_map(|s| s.split("\n[").next())
        .find(|s| s.contains("8000:"))
        .ok_or("No LibreDrive report.")?;
    let mut report = Libre::default();
    let mut lines = section.lines().map(str::trim).filter(|s| !s.is_empty());
    while let Some(line) = lines.next() {
        let Some((code, _)) = line.split_once(':') else {
            continue;
        };
        let Some(ix) = [
            "8013", "8001", "8002", "8003", "8005", "8006", "8007", "8009",
        ]
        .iter()
        .position(|c| *c == code) else {
            continue;
        };
        if let Some((_, value)) = lines.next().and_then(|v| v.split_once(':')) {
            report.values[ix] = value.chars().filter(|c| !c.is_control()).take(96).collect();
        }
    }
    if report.values[0].is_empty() {
        return Err("The drive did not report its status.".into());
    }
    Ok(report)
}
pub fn libre(d: &Drive) -> Result<Libre> {
    if !cfg!(windows) {
        return Err(
            "LibreDrive status requires the verified Windows helper. You can still open the disc."
                .into(),
        );
    }
    let exe = Path::new(r"C:\Program Files (x86)\MakeMKV\sdftool64.exe");
    let _lock = pin(exe, SDF_SHA, MAX).map_err(|_| {
        "The installed drive information tool is missing or its version is unverified."
    })?;
    let mut c = command(exe);
    c.args(["-d", &d.letter, "--info"]);
    parse_info(&read_command(c, 15)?)
}

pub fn compatible(d: &Drive, i: Image, report: &Libre) -> Result<()> {
    change_needed(d, report)?;
    if !catalog().any(|x| x == i) {
        return Err("No verified LibreDrive UHD target.".into());
    }
    if d.disc_present() {
        return Err("Remove the disc and close the empty tray first.".into());
    }
    if !matches!(d.letter.as_bytes(), [b'A'..=b'Z', b':']) {
        return Err("Invalid drive letter.".into());
    }
    if d.info.serial.trim().is_empty()
        || d.info.firmware.is_empty()
        || d.info.bus.is_empty()
        || d.info.bus == "virtual drive"
        || !d.info.reads_known
        || !d.info.reads_bluray
    {
        return Err("Cannot confirm a physical drive with a serial number and revision.".into());
    }
    if !matches_drive(i, d) || !i.oem {
        return Err("Only an exact-model OEM image is permitted.".into());
    }
    if !matches!(i.family, "pioneer" | "mediatek")
        || i.destination.is_empty()
        || i.revision.is_empty()
    {
        return Err("Incomplete catalogue identity.".into());
    }
    if i.revision == d.info.firmware {
        return Err("The drive already reports this revision.".into());
    }
    if i.revision < d.info.firmware.as_str() {
        return Err("Firmware downgrades are blocked.".into());
    }
    let platform = report.values[1]
        .split_whitespace()
        .last()
        .unwrap_or_default();
    if platform != i.platform || platform.is_empty() {
        return Err("Drive platform mismatch or missing hardware evidence.".into());
    }
    if i.family == "pioneer" && report.values[3] != format!("{}/{}", d.info.firmware, i.destination)
    {
        return Err("Pioneer destination identity mismatch.".into());
    }
    if !inventory().any(|x| {
        x.family == i.family
            && matches_drive(x, d)
            && x.revision == d.info.firmware
            && x.platform == i.platform
            && x.destination == i.destination
    }) {
        return Err("Installed firmware identity is not in the same hardware family.".into());
    }
    Ok(())
}

fn validate_drive(expected: &Drive, image: Image) -> Result<()> {
    let drives = source::optical_drives();
    let current = drives
        .iter()
        .find(|d| d.letter == expected.letter)
        .ok_or("Drive disconnected.")?;
    if current != expected
        || drives
            .iter()
            .filter(|d| d.info.serial == expected.info.serial)
            .count()
            != 1
    {
        return Err("Drive or media changed. Start the checks again.".into());
    }
    if current.disc_present() {
        return Err("Remove the disc and close the empty tray.".into());
    }
    compatible(current, image, &libre(current)?)
}

fn helper(archive: &Path) -> Result<Vec<u8>> {
    let data = bounded(archive, 128 << 20)?;
    if digest(&data) != TOOL_SHA {
        return Err(
            "The portable ZIP does not match the published Windows x64 v0.18.4 checksum.".into(),
        );
    }
    let mut zip = zip::ZipArchive::new(Cursor::new(data)).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    zip.by_name("freemkv-flash.exe")
        .map_err(|_| "Missing command-line tool.")?
        .take(64 << 20)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() >= 64 << 20 || !bytes.starts_with(b"MZ") {
        return Err("Invalid command-line tool.".into());
    }
    Ok(bytes)
}

fn pin(path: &Path, hash: &str, max: u64) -> Result<File> {
    let mut opts = File::options();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.share_mode(1);
    }
    let handle = opts.open(path).map_err(|e| e.to_string())?;
    if digest(&bounded(path, max)?) != hash {
        return Err("File changed since verification.".into());
    }
    Ok(handle)
}

// Serialize update sessions, including across multiple copies of the window.
fn session_lock() -> Result<(File, PathBuf)> {
    let folder = folder();
    let root = folder.join("sessions");
    fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    for path in [&folder, &root] {
        let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
        if !meta.is_dir() || crate::vfs::is_link(&meta) {
            return Err("Choose a local installation without redirected firmware folders.".into());
        }
    }
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .read(true)
        .open(root.join("device.lock"))
        .map_err(|e| e.to_string())?;
    lock.try_lock()
        .map_err(|_| "Another firmware session is active.")?;
    Ok((lock, root))
}
#[cfg(windows)]
fn require_power() -> Result<()> {
    #[repr(C)]
    #[derive(Default)]
    struct PowerStatus {
        ac: u8,
        battery: u8,
        percent: u8,
        flags: u8,
        remaining: u32,
        full: u32,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetSystemPowerStatus(status: *mut PowerStatus) -> i32;
    }
    let mut status = PowerStatus::default();
    // SAFETY: writable SYSTEM_POWER_STATUS with the Windows ABI, live for the call.
    if unsafe { GetSystemPowerStatus(&mut status) } == 0 || status.ac != 1 {
        return Err("Connect the computer to mains power before updating.".into());
    }
    Ok(())
}
#[cfg(not(windows))]
fn require_power() -> Result<()> {
    Err("Flashing requires Windows x64.".into())
}

pub struct Plan {
    drive: Drive,
    start: Instant,
    dir: PathBuf,
    tool: PathBuf,
    input: PathBuf,
    tool_hash: String,
    target_hash: String,
    image: Image,
    pub preview: String,
}
impl Plan {
    pub fn valid(&self, d: Option<&Drive>) -> bool {
        d == Some(&self.drive) && self.start.elapsed() < Duration::from_secs(300)
    }
    pub fn phrase(&self) -> String {
        format!("FLASH {} {}", self.image.model, self.image.revision)
    }
    fn preview(&self) -> Result<String> {
        let mut cmd = command(&self.tool);
        cmd.args(["flash", &self.drive.letter, "-i"])
            .arg(&self.input);
        let preview = read_command(cmd, 900)?;
        if preview.trim().is_empty() {
            return Err("No readable preview. Update blocked.".into());
        }
        Ok(preview)
    }
    pub fn prepare(d: Drive, archive: PathBuf, path: PathBuf) -> Result<Self> {
        let _guard = DEVICE.lock().map_err(|_| "Drive busy.")?;
        if !cfg!(all(windows, target_arch = "x86_64")) {
            return Err("The verified helper requires Windows x64.".into());
        }
        self_test()?;
        let (_lock, root) = session_lock()?;
        let image = identify(&path)?;
        validate_drive(&d, image)?;
        let tool_bytes = helper(&archive)?;
        let data = bounded(&path, MAX)?;
        let target_hash = digest(&data);
        let ext = if target_hash == image.hash {
            "tar"
        } else if target_hash == image.raw {
            "bin"
        } else {
            return Err("The target file changed.".into());
        };

        if crate::rip::free_space(&root).is_none_or(|free| free < 256 << 20) {
            return Err("Need 256 MiB free for the tool and backup.".into());
        }
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos();
        let dir = root.join(format!("update-{stamp}"));
        fs::create_dir(&dir).map_err(|e| e.to_string())?;
        let tool = dir.join("freemkv-flash.exe");
        let input = dir.join(format!("target.{ext}"));
        create(&tool, &tool_bytes)?;
        create(&input, &data)?;
        let tool_hash = digest(&tool_bytes);
        let _tool = pin(&tool, &tool_hash, 64 << 20)?;
        let _input = pin(&input, &target_hash, MAX)?;
        let mut check = command(&tool);
        check.arg("check").arg(&input);
        read_command(check, 60)?;
        let mut plan = Self {
            drive: d,
            start: Instant::now(),
            dir,
            tool,
            input,
            tool_hash,
            target_hash,
            image,
            preview: String::new(),
        };
        plan.preview = plan.preview()?;
        plan.start = Instant::now();
        Ok(plan)
    }
    pub fn execute(self, phrase: &str, confirmed: bool) -> Result<String> {
        let _guard = DEVICE.lock().map_err(|_| "Drive busy.")?;
        if !confirmed || phrase != self.phrase() || !self.valid(Some(&self.drive)) {
            return Err("Confirmation missing or expired.".into());
        }
        require_power()?;
        let (_lock, root) = session_lock()?;
        if self.dir.parent() != Some(root.as_path())
            || fs::symlink_metadata(&self.dir)
                .map_or(true, |m| crate::vfs::is_link(&m) || !m.is_dir())
        {
            return Err("The update folder has changed.".into());
        }
        let _tool = pin(&self.tool, &self.tool_hash, 64 << 20)?;
        let _input = pin(&self.input, &self.target_hash, MAX)?;
        validate_drive(&self.drive, self.image)?;
        let ext = if self.image.family == "pioneer" {
            "tar"
        } else {
            "bin"
        };
        let backup = self.dir.join(format!("original.{ext}"));
        let mut capture = command(&self.tool);
        capture
            .args(["backup", &self.drive.letter, "-o"])
            .arg(&backup);
        read_command(capture, 1200)?;
        let backup_hash = digest(&bounded(&backup, MAX)?);
        let _backup = pin(&backup, &backup_hash, MAX)?;
        let mut check = command(&self.tool);
        check.arg("check").arg(&backup);
        read_command(check, 60)?;
        create(&self.dir.join("original.sha256"), backup_hash.as_bytes())?;
        self.preview()?;
        validate_drive(&self.drive, self.image)?;
        if !self.valid(Some(&self.drive)) {
            return Err("Confirmation expired during backup. Review the drive again.".into());
        }
        require_power()?;
        // The pinned CLI additionally requires its own backup and tray check.
        // Closed stdin cannot approve a failed backup. Never time out a write.
        let mut cmd = command(&self.tool);
        cmd.args(["flash", &self.drive.letter, "-i"])
            .arg(&self.input)
            .arg("--backup")
            .arg(self.dir.join(format!("preflash.{ext}")))
            .args(["--execute", "--i-understand-risk"])
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let status = cmd.status().map_err(|e| e.to_string())?;
        if !status.success() {
            return Err(format!(
                "Update did not finish successfully. Keep power connected. Backup folder at {}",
                self.dir.display()
            ));
        }
        let verified = source::optical_drives().into_iter().any(|d| {
            d.info.serial == self.drive.info.serial
                && matches_drive(self.image, &d)
                && d.info.firmware == self.image.revision
        });
        if !verified {
            return Err("Tool finished but the installed revision is unconfirmed. Do not retry automatically.".into());
        }
        Ok(format!(
            "Drive reports {}. Backup stored in {}",
            self.image.revision,
            self.dir.display()
        ))
    }
}

// Fixed inputs for the offline diagnostic. This path cannot create a Plan,
// invoke an external tool or enumerate local drives.
fn example() -> Result<(Drive, Image, Libre)> {
    let d = Drive {
        root: "E:\\".into(),
        letter: "E:".into(),
        label: String::new(),
        has_disc: false,
        info: source::DriveInfo {
            maker: "PIONEER".into(),
            model: "BD-RW  BDR-S12JX".into(),
            firmware: "1.02".into(),
            serial: "test-only".into(),
            reads_known: true,
            reads_bluray: true,
            bus: "USB".into(),
            ..Default::default()
        },
        media: source::Media::Unknown,
        media_name: String::new(),
        file_system: String::new(),
    };
    let i = catalog()
        .find(|i| matches_drive(*i, &d) && i.revision == "1.03")
        .ok_or("Catalogue is missing the diagnostic image.")?;
    let report=parse_info("Embedded Info Strings:\n8000:LibreDrive Information\n8013:Status\n8102:Not supported\n8001:Drive platform\n:RS8F01\n8003:Firmware version\n:1.02/ID72\n8006:BD raw data read\n8101:No\n[Other] Embedded Info Strings:\n8000:Other\n8013:Status\n:Possible")?;
    Ok((d, i, report))
}

pub fn self_test() -> Result<String> {
    let (drive, image, report) = example()?;
    compatible(&drive, image, &report).map_err(|e| format!("Valid control failed. {e}"))?;
    let mut passed = 1;
    for (case, invalid) in [
        (
            "wrong model",
            Image {
                model: "OTHER",
                ..image
            },
        ),
        (
            "wrong platform",
            Image {
                platform: "OTHER",
                ..image
            },
        ),
        (
            "wrong destination",
            Image {
                destination: "ID00",
                ..image
            },
        ),
        (
            "same revision",
            Image {
                revision: "1.02",
                ..image
            },
        ),
        (
            "unknown family",
            Image {
                family: "unknown",
                ..image
            },
        ),
        (
            "community image",
            Image {
                oem: false,
                ..image
            },
        ),
    ] {
        if compatible(&drive, invalid, &report).is_ok() {
            return Err(format!("Unexpected approval for {case}."));
        }
        passed += 1;
    }
    for case in [
        "disc present",
        "serial missing",
        "virtual drive",
        "no capabilities",
        "invalid drive letter",
        "unknown revision",
        "missing report",
        "already enabled",
        "possible",
        "working revision",
        "inconsistent status",
        "unlisted target",
    ] {
        let mut d = drive.clone();
        let mut r = report.clone();
        let mut target = image;
        match case {
            "disc present" => d.has_disc = true,
            "serial missing" => d.info.serial.clear(),
            "virtual drive" => d.info.bus = "virtual drive".into(),
            "no capabilities" => d.info.reads_known = false,
            "invalid drive letter" => d.letter = "--help".into(),
            "unknown revision" => d.info.firmware = "0.00".into(),
            "already enabled" => r.values[0] = "Enabled".into(),
            "possible" => r.values[0] = "Possible, not yet enabled".into(),
            "working revision" => {
                d.info.firmware = "1.01".into();
                r.values[3] = "1.01/ID72".into();
            }
            "inconsistent status" => r.values[5] = "Yes".into(),
            "unlisted target" => {
                target = inventory()
                    .find(|x| matches_drive(*x, &d) && x.revision == "1.04")
                    .ok_or("Missing blocked control.")?
            }
            _ => r = Libre::default(),
        }
        if compatible(&d, target, &r).is_ok() {
            return Err(format!("Unexpected approval for {case}."));
        }
        passed += 1;
    }
    Ok(format!("{passed} offline checks passed. One compatible case accepted, {} unsafe cases blocked. No drive was accessed by this test.",passed-1))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn example() -> (Drive, Image, Libre) {
        super::example().unwrap()
    }
    #[test]
    fn offline_diagnostic_is_complete() {
        assert!(self_test()
            .unwrap()
            .starts_with("19 offline checks passed."));
    }
    #[test]
    fn read_only_report_uses_current_block() {
        let r=parse_info("Embedded Info Strings:\n8000:LibreDrive Information\n8013:Status\n8105:Enabled\n8001:Drive platform\n:RS8F01\n8003:Firmware version\n:1.01/ID72\n8006:BD raw data read\n8100:Yes\n[Other] Embedded Info Strings:\n8000:Other\n8013:Status\n:Possible").unwrap();
        assert_eq!(r.values[0], "Enabled");
        assert_eq!(r.values[5], "Yes");
        assert_eq!(r.values[7], "");
        assert!(parse_info("No report").is_err());
    }
    #[test]
    fn rejects_wrong_identity_unsupported_media_and_missing_evidence() {
        let (d, i, r) = example();
        compatible(&d, i, &r).unwrap();
        for bad in [
            Image {
                model: "BDR-S12",
                ..i
            },
            Image { oem: false, ..i },
            Image {
                revision: "1.01",
                ..i
            },
            Image {
                destination: "ID73",
                ..i
            },
            Image {
                platform: "RS8F02",
                ..i
            },
        ] {
            assert!(compatible(&d, bad, &r).is_err());
        }
        for change in 0..6 {
            let mut bad = d.clone();
            match change {
                0 => bad.info.serial.clear(),
                1 => bad.info.bus = "virtual drive".into(),
                2 => bad.has_disc = true,
                3 => bad.info.reads_known = false,
                4 => bad.info.firmware = "1.00".into(),
                _ => bad.media = source::Media::BluRay,
            }
            assert!(compatible(&bad, i, &r).is_err());
        }
        assert!(compatible(&d, i, &Libre::default()).is_err());
    }
    #[test]
    fn public_downloads_require_known_paths_and_no_challenge() {
        let (_, i, _) = example();
        let page = format!(
            r#"const base = "{PUBLIC}"; const finder = {{"packages" : [{{"k":"fw/pioneer/{}.tar"}},{{"k":"../external.bin"}}]}};"#,
            i.hash
        );
        let found = published_list(&page).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0.hash, i.hash);
        assert!(published_list(&page.replace(PUBLIC, "")).is_err());
        assert!(published_list(&format!("{page}<div id=\"firmware-download-config\">")).is_err());
    }
    #[test]
    fn only_reviewed_uhd_revisions_are_visible() {
        let (drive, _, _) = example();
        let revisions: Vec<_> = catalog()
            .filter(|i| matches_drive(*i, &drive))
            .map(|i| i.revision)
            .collect();
        assert_eq!(revisions, ["1.01", "1.03", "1.05"]);
        let supported: Vec<_> = catalog().collect();
        assert_eq!(supported.len(), 58);
        assert_eq!(
            supported.len(),
            include_str!("../firmware/libredrive.tsv").lines().count()
        );
        assert!(supported.iter().all(|i| i.oem && i.family == "pioneer"));
        assert!(bundled().all(|b| catalog().any(|i| i.hash == b.hash && i.name == b.name)));
    }
    #[test]
    fn package_names_unique_and_hashes_complete() {
        let mut names = std::collections::HashSet::new();
        for i in inventory() {
            assert!(names.insert(i.name.to_lowercase()));
            assert!(!i.name.contains(['/', '\\', ':']) && i.name.ends_with(".tar"));
            assert_eq!(hex::decode(i.hash).unwrap().len(), 32);
            assert!((1..=MAX).contains(&i.size));
        }
        assert_eq!(names.len(), 831);
    }
    #[test]
    fn rejects_unrecognized_tool_and_image() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("firmware/catalog.tsv");
        assert!(identify(&path).is_err());
        assert!(helper(&path).is_err());
    }
    #[test]
    fn no_write_without_fresh_consent() {
        let (d, i, _) = example();
        let plan = |start| Plan {
            drive: d.clone(),
            image: i,
            start,
            dir: PathBuf::new(),
            tool: PathBuf::new(),
            input: PathBuf::new(),
            tool_hash: String::new(),
            target_hash: String::new(),
            preview: String::new(),
        };
        let phrase = plan(Instant::now()).phrase();
        for (age, confirm, entered) in [
            (0, false, phrase.as_str()),
            (0, true, "FLASH"),
            (301, true, phrase.as_str()),
        ] {
            let result = plan(Instant::now() - Duration::from_secs(age)).execute(entered, confirm);
            assert_eq!(result.unwrap_err(), "Confirmation missing or expired.");
        }
    }
}
