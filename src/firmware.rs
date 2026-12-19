//! Pinned offline catalogue, read-only drive diagnostics, and isolated update sessions.
//! Never authorize an image by its file name. DriveCraft rechecks the device before any transfer.
use crate::source::{self, Drive};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::{Duration, Instant},
};

const FIND: &str = "https://freemkv.org/firmware/find/";
pub const PERSONAL: bool = false;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
const SDF_SHA: &str = "2d00c35334f203164562bdb1c1f9d1776431ca2b64a0c5c73f1610e3b91ccf63";
// Unmodified sdftool.exe installed by the publisher's Setup_MakeMKV_v2.1.0.exe.
// MakeMKV 2.0.0 renamed the 64-bit tool. See docs/DOWNLOADS.md for provenance.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
const SDF_210_SHA: &str = "2cc7a2da9e39292faaf6710ff4f603436caee42044575882dba6f9ec22c9b3c9";
const MAX: u64 = 16 << 20;
pub static DEVICE: Mutex<()> = Mutex::new(());
type Result<T> = std::result::Result<T, String>;
pub fn library_folder() -> PathBuf {
    #[cfg(not(target_os = "macos"))]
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
    #[cfg(target_os = "macos")]
    let base = crate::macos::application_support();
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(not(target_os = "linux"))]
    base.unwrap_or_else(std::env::temp_dir)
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

// Only use identity fields from the pinned catalogue, never a remote archive path.
pub(crate) fn package_path(root: &Path, image: Image, create_dirs: bool) -> Result<PathBuf> {
    let maker = match image.maker {
        "PIONEER" => "Pioneer",
        name => name,
    };
    if ![maker, image.model, image.name]
        .into_iter()
        .all(crate::rip::safe_backup_name)
    {
        return Err("Invalid package identity.".into());
    }
    let mut path = root.to_owned();
    for part in ["", maker, image.model] {
        if !part.is_empty() {
            path.push(part);
            if create_dirs {
                match fs::create_dir(&path) {
                    Ok(()) => (),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
                    Err(_) => return Err("Cannot create manufacturer or model folder.".into()),
                }
            }
        }
        let md =
            fs::symlink_metadata(&path).map_err(|_| "Package folder missing or inaccessible.")?;
        if !md.is_dir() || crate::vfs::is_link(&md) {
            return Err("Choose a library without linked folders.".into());
        }
    }
    Ok(path.join(image.name))
}
pub fn local_package(root: &Path, image: Image) -> Option<PathBuf> {
    let nested = package_path(root, image, false).ok();
    let legacy = root.join(image.name);
    nested.into_iter().chain([legacy]).find(|path| {
        fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && !crate::vfs::is_link(&m))
    })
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
        let image = catalog()
            .find(|i| i.name == item.name && i.hash == item.hash)
            .ok_or("Missing reviewed package identity.")?;
        let file = package_path(dir, image, true)?;
        if !file
            .try_exists()
            .map_err(|_| "Cannot inspect existing firmware.")?
        {
            let mut tmp = tempfile::NamedTempFile::new_in(file.parent().unwrap())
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
    identify_bytes(&bounded(path, MAX)?)
}
fn identify_bytes(bytes: &[u8]) -> Result<Image> {
    let hash = digest(bytes);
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
        let path = package_path(dest, *i, true)?;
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

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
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
pub(crate) fn read_command(mut c: Command, seconds: u64) -> Result<String> {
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
    pub values: [String; 9],
}
impl Libre {
    pub fn live_revision<'a>(&'a self, d: &'a Drive) -> &'a str {
        self.values[3]
            .split('/')
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&d.info.firmware)
    }
}
pub const LABELS: [&str; 9] = [
    "Status",
    "Drive platform",
    "Firmware type",
    "Firmware version",
    "DVD all regions",
    "BD raw data read",
    "BD raw metadata read",
    "Unrestricted read speed",
    "Firmware name",
];
pub(crate) fn parse_info(text: &str) -> Result<Libre> {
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
            "8013", "8001", "8002", "8003", "8005", "8006", "8007", "8009", "8015",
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
#[cfg(target_os = "linux")]
pub use crate::linux_libre::libre;

#[cfg(any(target_os = "linux", target_os = "macos", test))]
pub(crate) fn parse_live(text: &str, revision: &str) -> Result<Libre> {
    // Identification SDF can describe potential support and must never be
    // presented as live drive-specific evidence.
    let mut blocks = text
        .split("[Drive Specific SDF] Embedded Info Strings:")
        .skip(1);
    let block = blocks.next().ok_or(
        "No live LibreDrive report. Check drive permissions and MakeMKV's local SDF data.",
    )?;
    if blocks.next().is_some() {
        return Err("Ambiguous drive report. Refresh and try again.".into());
    }
    let section = block.split("\n[").next().unwrap_or_default();
    if !section
        .lines()
        .any(|s| s.trim() == "8000:LibreDrive Information")
        || section
            .lines()
            .filter(|s| s.trim().starts_with("8013:"))
            .count()
            != 1
    {
        return Err("Missing or conflicting LibreDrive status.".into());
    }
    let report = parse_info(&format!("Embedded Info Strings:{section}"))?;
    let version = report.values[3]
        .split('/')
        .next()
        .unwrap_or_default()
        .trim();
    if !revision.is_empty() && !version.is_empty() && version != revision {
        return Err(
            "Firmware revision differs from the selected drive. Refresh and try again.".into(),
        );
    }
    Ok(report)
}

#[cfg(target_os = "macos")]
pub use crate::mac_libre::libre;
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn libre(d: &Drive) -> Result<Libre> {
    if !cfg!(windows) {
        return Err(
            "LibreDrive status requires the verified Windows helper. You can still open the disc."
                .into(),
        );
    }
    let folder = Path::new(r"C:\Program Files (x86)\MakeMKV");
    let (exe, _lock) = [("sdftool.exe", SDF_210_SHA), ("sdftool64.exe", SDF_SHA)]
        .iter()
        .find_map(|(name, hash)| {
            let path = folder.join(name);
            pin(&path, hash, MAX).ok().map(|lock| (path, lock))
        })
        .ok_or(
            "The installed drive information tool is missing or its version is unverified. Install MakeMKV 2.1.0 with the included Setup_MakeMKV_v2.1.0.exe.",
        )?;
    let mut c = command(&exe);
    c.args(["-d", &d.letter, "--info"]);
    parse_info(&read_command(c, 15)?)
}

pub fn compatible(d: &Drive, i: Image, report: &Libre) -> Result<()> {
    #[cfg(target_os = "linux")]
    if crate::linux_drive::optical_name(&d.letter) && !qualified(d, i) {
        return Err(
            "No verified Linux update and recovery record for this drive and USB adapter.".into(),
        );
    }
    if !preservation_approved(d, i, report) {
        change_needed(d, report)?;
    }
    check_identity(d, i, report)
}

fn check_identity(d: &Drive, i: Image, report: &Libre) -> Result<()> {
    if !catalog().any(|x| x == i) {
        return Err("No verified LibreDrive UHD target.".into());
    }
    if d.disc_present() {
        return Err("Remove the disc and close the empty tray first.".into());
    }
    check_fields(d, i, report)
}
fn check_fields(d: &Drive, i: Image, report: &Libre) -> Result<()> {
    let valid_selector = matches!(d.letter.as_bytes(), [b'A'..=b'Z', b':']);
    #[cfg(target_os = "linux")]
    let valid_selector = valid_selector || crate::linux_drive::optical_name(&d.letter);
    if !valid_selector {
        return Err("Invalid drive selector.".into());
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

pub fn can_capture(d: &Drive) -> bool {
    #[cfg(target_os = "macos")]
    if crate::mac_drive::selector(&d.letter) {
        return false;
    }
    // Linux may retain the previous sector count after removal. Allow a
    // status query in this ambiguous case. same_drive requires CDS_NO_DISC.
    let candidate = !d.disc_present();
    #[cfg(target_os = "linux")]
    let candidate = candidate
        || (!d.has_disc
            && d.media == source::Media::Other(0)
            && crate::linux_drive::optical_name(&d.letter));
    candidate
        && !d.info.serial.trim().is_empty()
        && !d.info.firmware.trim().is_empty()
        && d.info.reads_known
        && d.info.reads_bluray
        && !d.info.bus.is_empty()
        && d.info.bus != "virtual drive"
        && catalog().any(|i| matches_drive(i, d))
}

fn same_drive(d: &Drive) -> Result<()> {
    let current = source::optical_drives();
    let mut matching = current.iter().filter(|x| x.info.serial == d.info.serial);
    if !can_capture(d) || matching.next() != Some(d) || matching.next().is_some() {
        return Err(
            "Cannot verify the selected drive and empty tray. Refresh and check the drive.".into(),
        );
    }
    #[cfg(target_os = "linux")]
    crate::linux_drive::verify_empty(&d.letter)?;
    Ok(())
}

fn current_reference(d: &Drive, root: &Path) -> Result<tempfile::TempDir> {
    let snapshot = tempfile::Builder::new()
        .prefix("reference-")
        .tempdir_in(root)
        .map_err(|e| e.to_string())?;
    for i in catalog().filter(|i| matches_drive(*i, d) && i.revision == d.info.firmware) {
        if let Some(matched) = bundled().find(|b| b.hash == i.hash) {
            if digest(matched.data) != i.hash {
                return Err("Invalid embedded reference.".into());
            }
            create(&snapshot.path().join(i.name), matched.data)?;
        } else if root.join(i.name).is_file() {
            let bytes = bounded(&root.join(i.name), MAX)?;
            if digest(&bytes) != i.hash {
                return Err("Changed original reference.".into());
            }
            create(&snapshot.path().join(i.name), &bytes)?;
        }
    }
    Ok(snapshot)
}

/// This route has no mode argument. It only opens a read port and captures
/// the installed firmware. Even a verified capture cannot authorize an update.
pub fn capture_current(d: &Drive, parent: &Path) -> Result<String> {
    let _guard = DEVICE.lock().map_err(|_| "Drive busy.")?;
    let (_lock, root) = session_lock()?;
    same_drive(d)?;
    let metadata = fs::symlink_metadata(parent).map_err(|e| e.to_string())?;
    if !parent.is_absolute() || !metadata.is_dir() || crate::vfs::is_link(&metadata) {
        return Err("Select a local backup folder.".into());
    }
    if crate::rip::free_space(parent).is_none_or(|n| n < 64 << 20) {
        return Err("Need at least 64 MiB for a backup.".into());
    }
    let snapshot = current_reference(d, &root)?;
    let folder = tempfile::Builder::new()
        .prefix("MKVCraft-backup-")
        .tempdir_in(parent)
        .map_err(|e| e.to_string())?;
    let path = folder.path().join("original.tar");
    let backend = drivecraft::Backend::new().with_firmware_directory(snapshot.path());
    let response = backend
        .run(&drivecraft::Operation::Capture {
            kind: drivecraft::Capture::Backup,
            device: Some(d.letter.clone()),
            out: Some(path.clone()),
        })
        .map_err(|e| e.to_string())?;
    let output = checked_output(response)?;
    let bytes = bounded(&path, MAX)?;
    let hash = digest(&bytes);
    if !output
        .lines()
        .any(|s| s.strip_prefix("sha256: ") == Some(&hash))
    {
        return Err("Captured file failed digest verification.".into());
    }
    let details = drivecraft::Firmware::from_bytes(bytes)
        .and_then(|fw| fw.validate())
        .map_err(|e| e.to_string())?;
    if details.family != "Pioneer" || details.revision != d.info.firmware {
        return Err("Captured firmware does not match the installed revision.".into());
    }
    same_drive(d)?;
    let exact =
        catalog().any(|i| i.hash == hash && matches_drive(i, d) && i.revision == d.info.firmware);
    let provenance = if exact {
        "Exact reviewed archive, both images matched."
    } else {
        "Reconstructed backup. Original signing data may be unavailable."
    };
    create(
        &folder.path().join("SHA256SUMS"),
        format!("{hash}  original.tar\n").as_bytes(),
    )?;
    create(&folder.path().join("README.txt"),format!("DriveCraft read-only backup\nRevision {}\n{provenance}\nThis file does not establish that restoration is possible.\n",details.revision).as_bytes())?;
    let dir = folder.keep();
    Ok(format!(
        "Backup verified. {provenance} Saved in {}",
        dir.display()
    ))
}

#[cfg(test)]
#[test]
#[ignore = "only with explicit authorization and an empty physical drive"]
fn authorized_read_only_backup() {
    let get = |k: &str| std::env::var(k).expect("missing explicit backup parameters");
    let selected = get("MKVCRAFT_BACKUP_DEVICE");
    let model = get("MKVCRAFT_BACKUP_MODEL");
    let revision = get("MKVCRAFT_BACKUP_REVISION");
    let parent = PathBuf::from(get("MKVCRAFT_BACKUP_DEST"));
    let d = source::optical_drives()
        .into_iter()
        .find(|d| {
            d.letter == selected
                && d.info.firmware == revision
                && catalog().any(|i| i.model == model && matches_drive(i, d))
        })
        .expect("expected optical drive unavailable");
    same_drive(&d).unwrap();
    let status = libre(&d).unwrap();
    assert_eq!(status.values[0], "Enabled");
    let answer = capture_current(&d, &parent).unwrap();
    same_drive(&d).unwrap();
    let after = libre(&d).unwrap();
    assert_eq!(after.values[0], status.values[0]);
    assert_eq!(after.values[3], status.values[3]);
    println!(
        "{} {}. LibreDrive enabled before and after. {answer}",
        model, revision
    );
}

// An identified transport may preview. Only the observed bridge may write.
fn linux_selector(d: &Drive) -> bool {
    #[cfg(target_os = "linux")]
    {
        crate::linux_drive::optical_name(&d.letter)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = d;
        false
    }
}
pub fn observed_bridge(d: &Drive) -> bool {
    linux_selector(d) && qualification_connection(d).as_deref() == Some("USB:152d:0578:0415")
}
fn trial_hardware(d: &Drive, i: Image, connection: Option<&str>) -> bool {
    cfg!(target_os = "linux")
        && linux_selector(d)
        && connection.is_some()
        && !d.info.serial.trim().is_empty()
        && d.info.firmware == "1.01"
        && matches_drive(i, d)
        && i.model == "BDR-S12JX"
        && i.revision == "1.05"
        && i.hash == "dc73129673f35bbc9f0e1be99d78a0405ebdb1d8a4bef60015b199dc6d76354d"
        && i.destination == "ID72"
        && i.platform == "RS8F01"
        && i.oem
        && !d.has_disc
        && matches!(d.media, source::Media::Unknown | source::Media::Other(0))
        && catalog().any(|x| x == i)
}
fn trial_device(d: &Drive, i: Image) -> bool {
    trial_hardware(d, i, qualification_connection(d).as_deref())
}
fn trial_report(d: &Drive, i: Image, r: &Libre) -> bool {
    r.values[0] == "Enabled"
        && r.values[1] == "RS8F01"
        && r.values[2] == "Original (unpatched)"
        && r.values[3] == "1.01/ID72"
        && r.values[5] == "Yes"
        && r.values[6] == "Yes"
        && r.values[8] == "PIONEER BDR-212T"
        && check_fields(d, i, r).is_ok()
}
pub fn trial_target(d: &Drive, r: &Libre) -> Option<Image> {
    higher_revisions(d)
        .into_iter()
        .find(|i| trial_report(d, *i, r) && trial_device(d, *i))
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
    #[cfg(target_os = "linux")]
    {
        crate::linux_drive::verify_empty(&current.letter)?;
        if crate::linux_drive::firmware_connection(current).is_none() {
            return Err("Cannot verify the Linux drive connection.".into());
        }
    }
    if trial_device(current, image) {
        if !trial_report(current, image, &libre(current)?) {
            return Err("Live Pioneer 1.01 identity or LibreDrive status changed.".into());
        }
        return Ok(());
    }
    if current.disc_present() {
        return Err("Remove the disc and close the empty tray.".into());
    }
    compatible(current, image, &libre(current)?)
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
fn require_power(_manual: bool) -> Result<()> {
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
#[cfg(target_os = "linux")]
fn require_power(manual: bool) -> Result<()> {
    crate::linux_drive::mains()?.require(manual)
}
#[cfg(not(any(target_os = "linux", windows)))]
fn require_power(_manual: bool) -> Result<()> {
    Err("No power verification for this platform.".into())
}

/// A firmware source is always bound to a particular reviewed catalogue entry.
pub enum Selection {
    File(PathBuf, Image),
    Embedded(Image),
}

impl Selection {
    fn read(self) -> Result<(Image, Vec<u8>)> {
        let (data, expected) = match self {
            Self::File(path, image) => (bounded(&path, MAX)?, image),
            Self::Embedded(image) => (
                bundled()
                    .find(|b| b.hash == image.hash && b.name == image.name)
                    .ok_or("The embedded package is unavailable.")?
                    .data
                    .to_vec(),
                image,
            ),
        };
        let image = inspect(&data)?;
        if image != expected {
            return Err(
                "Package differs from the recommended revision. No change was made.".into(),
            );
        }
        Ok((image, data))
    }
}

fn inspect(data: &[u8]) -> Result<Image> {
    let image = identify_bytes(data)?;
    let catalog = drivecraft::Catalog::from_bytes(include_bytes!("../firmware/catalog.tsv"))
        .map_err(|e| format!("DriveCraft catalogue check failed. {e}"))?;
    let fw = drivecraft::Firmware::from_bytes(data.to_vec()).map_err(|e| e.to_string())?;
    let id = fw
        .identify(&catalog)
        .ok_or("DriveCraft cannot establish this package's identity.")?;
    if id.family != image.family
        || id.maker != image.maker
        || id.model != image.model
        || id.revision != image.revision
        || id.platform != image.platform
        || fw.report().sha256 != image.hash
        || fw.report().size as u64 != image.size
    {
        return Err("DriveCraft and the reviewed catalogue disagree. Update blocked.".into());
    }
    let checked = fw
        .validate_for_transfer()
        .map_err(|e| format!("DriveCraft blocked this package. {e}"))?;
    if checked.transfer != drivecraft::TransferStatus::RequiresDriveCheck
        || !checked.family.eq_ignore_ascii_case(image.family)
        || checked.revision != image.revision
    {
        return Err("Decoded package does not match the reviewed release.".into());
    }
    Ok(image)
}

pub fn check_file(path: &Path) -> Result<Image> {
    inspect(&bounded(path, MAX)?)
}

/// Choose the smallest reviewed forward revision. Never break a tie by filename.
pub fn automatic_target(drive: &Drive, report: &Libre) -> Result<Image> {
    change_needed(drive, report)?;
    let mut matches: Vec<_> = catalog()
        .filter(|i| compatible(drive, *i, report).is_ok())
        .collect();
    matches.sort_by_key(|i| i.revision);
    match matches.as_slice() {
        [] => Err("No reviewed change for this drive. Keep the installed firmware.".into()),
        [a, b, ..] if a.revision == b.revision => {
            Err("Ambiguous package identity. No automatic selection.".into())
        }
        [first, ..] => Ok(*first),
    }
}

// Only actual qualification records may enter this list. Simulated hardware cannot qualify a drive.
// Bind approval to the OS, bus, exact current revision and entire target package, including destination.
const QUALIFIED: &[(&str, &str, &str, &str)] = &[];

#[cfg(any(target_os = "linux", test))]
fn qualified(d: &Drive, image: Image) -> bool {
    !QUALIFIED.is_empty()
        && qualification_connection(d).is_some_and(|connection| {
            QUALIFIED.contains(&(
                std::env::consts::OS,
                connection.as_str(),
                &d.info.firmware,
                image.hash,
            ))
        })
}

fn qualification_connection(d: &Drive) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        crate::linux_drive::firmware_connection(d)
    }
    #[cfg(not(target_os = "linux"))]
    {
        Some(d.info.bus.clone())
    }
}

// Preservation is a separate, stricter qualification. A listed target or
// a successful simulator run does not establish UHD operation after flashing.
// Each record needs physical LibreDrive and UHD reads before and after the
// exact transition, plus the existing platform/bus recovery qualification.
const UHD_PRESERVATION: &[(&str, &str, &str, &str)] = &[];
fn preservation_approved(d: &Drive, i: Image, r: &Libre) -> bool {
    if UHD_PRESERVATION.is_empty() {
        return false;
    }
    let Some(connection) = qualification_connection(d) else {
        return false;
    };
    QUALIFIED.contains(&(
        std::env::consts::OS,
        connection.as_str(),
        &d.info.firmware,
        i.hash,
    )) && r.values[0].eq_ignore_ascii_case("enabled")
        && r.values[5] == "Yes"
        && r.values[6] == "Yes"
        && catalog().any(|current| {
            matches_drive(current, d)
                && current.revision == d.info.firmware
                && current.platform == i.platform
                && current.destination == i.destination
                && UHD_PRESERVATION.contains(&(
                    std::env::consts::OS,
                    connection.as_str(),
                    current.hash,
                    i.hash,
                ))
        })
}
pub fn higher_revisions(d: &Drive) -> Vec<Image> {
    let mut items: Vec<_> = catalog()
        .filter(|i| {
            matches_drive(*i, d)
                && !d.info.firmware.is_empty()
                && i.revision > d.info.firmware.as_str()
        })
        .collect();
    items.sort_by_key(|i| i.revision);
    items
}
pub fn manual_upgrade(d: &Drive, r: &Libre) -> Option<Image> {
    let mut approved = higher_revisions(d)
        .into_iter()
        .filter(|i| preservation_approved(d, *i, r) && check_identity(d, *i, r).is_ok());
    let first = approved.next()?;
    if approved
        .next()
        .is_some_and(|i| i.revision == first.revision)
    {
        return None;
    }
    Some(first)
}

pub struct Plan {
    backend: drivecraft::Backend,
    drive: Drive,
    start: Instant,
    staging: tempfile::TempDir,
    image: Image,
    pub preview: String,
}

fn run_native(
    backend: &drivecraft::Backend,
    d: &Drive,
    dir: &Path,
    op: drivecraft::Operation,
) -> Result<String> {
    let snapshot = current_reference(d, dir)?;
    let outcome = backend
        .clone()
        .with_firmware_directory(snapshot.path())
        .run(&op)
        .map_err(|e| e.to_string())?;
    checked_output(outcome)
}

fn checked_output(outcome: drivecraft::Outcome) -> Result<String> {
    if outcome.truncated {
        return Err("Incomplete DriveCraft report. Operation stopped.".into());
    }
    if !outcome.success() {
        let reason = String::from_utf8_lossy(&outcome.stderr);
        let message: String = reason
            .lines()
            .last()
            .unwrap_or("No diagnostic provided.")
            .chars()
            .filter(|c| !c.is_control())
            .take(512)
            .collect();
        return Err(format!("DriveCraft refused the request. {message}"));
    }
    let text = String::from_utf8(outcome.stdout).map_err(|_| "Unreadable DriveCraft report.")?;
    if text.trim().is_empty() {
        return Err("No DriveCraft report. Operation stopped.".into());
    }
    Ok(text)
}

fn update_operation(drive: &Drive, dir: &Path, mode: drivecraft::Mode) -> drivecraft::Operation {
    drivecraft::Operation::Update {
        kind: drivecraft::Update::Flash {
            backup: Some(dir.join("preflash.tar")),
            no_backup: false,
            force_empty_tray: false,
        },
        device: Some(drive.letter.clone()),
        input: dir.join("target.tar"),
        current: drivecraft::Current::Automatic,
        mode,
    }
}

impl Plan {
    pub fn valid(&self, drive: Option<&Drive>) -> bool {
        drive == Some(&self.drive) && self.start.elapsed() < Duration::from_secs(300)
    }
    pub fn can_confirm(&self) -> bool {
        self.backend.preview_id().is_some()
            && observed_bridge(&self.drive)
            && trial_device(&self.drive, self.image)
    }
    pub fn transition(&self) -> String {
        format!(
            "{}   {} → {}",
            self.image.model, self.drive.info.firmware, self.image.revision
        )
    }
    pub fn phrase(&self) -> String {
        format!("FLASH {} {}", self.image.model, self.image.revision)
    }
    pub fn prepare(drive: Drive, selection: Selection) -> Result<Self> {
        let _guard = DEVICE.lock().map_err(|_| "Drive busy.")?;
        self_test()?;
        let folder = match &selection {
            Selection::File(path, _) => path.parent().map(Path::to_owned),
            _ => None,
        };
        let (image, data) = selection.read()?;
        validate_drive(&drive, image)?;
        let (_lock, root) = session_lock()?;
        if crate::rip::free_space(&root).is_none_or(|free| free < 256 << 20) {
            return Err("Need 256 MiB free for the update and backups.".into());
        }
        let staging = tempfile::Builder::new()
            .prefix("update-")
            .tempdir_in(&root)
            .map_err(|e| e.to_string())?;
        if let Some(folder) = folder.filter(|_| trial_device(&drive, image)) {
            let source = catalog()
                .find(|i| {
                    i.hash == "3b608dbf76e7c07b42f168664fcad22a27eddbc9038d2d96be8173814fe20291"
                })
                .ok_or("Missing reviewed original.")?;
            let bytes = bounded(&folder.join(source.name), MAX)
                .map_err(|_| format!("Place {} alongside the 1.05 package.", source.name))?;
            if digest(&bytes) != source.hash {
                return Err("Incorrect 1.01 reference.".into());
            }
            create(&staging.path().join(source.name), &bytes)?;
        }
        let input = staging.path().join("target.tar");
        create(&input, &data)?;
        let _pin = pin(&input, image.hash, MAX)?;
        let backend = drivecraft::Backend::pioneer_preview();
        let preview = run_native(
            &backend,
            &drive,
            staging.path(),
            update_operation(&drive, staging.path(), drivecraft::Mode::Preview),
        )?;
        if !preview
            .lines()
            .any(|s| s.strip_prefix("sha256: ") == Some(image.hash))
        {
            return Err("Preview did not confirm the selected package.".into());
        }
        Ok(Self {
            backend,
            drive,
            start: Instant::now(),
            staging,
            image,
            preview,
        })
    }

    pub fn execute(self, phrase: &str, confirmed: bool, manual_mains: bool) -> Result<String> {
        let _guard = DEVICE.lock().map_err(|_| "Drive busy.")?;
        if !confirmed || phrase != self.phrase() || !self.valid(Some(&self.drive)) {
            return Err("Confirmation missing or expired.".into());
        }
        if !self.can_confirm() {
            return Err("Native writes are locked for this unqualified hardware.".into());
        }
        require_power(manual_mains)?;
        let (_lock, root) = session_lock()?;
        let dir = self.staging.path();
        if dir.parent() != Some(root.as_path())
            || fs::symlink_metadata(dir).map_or(true, |m| crate::vfs::is_link(&m) || !m.is_dir())
        {
            return Err("The update folder has changed.".into());
        }
        let input = dir.join("target.tar");
        let _target = pin(&input, self.image.hash, MAX)?;
        if check_file(&input)? != self.image {
            return Err("Selected firmware changed.".into());
        }
        validate_drive(&self.drive, self.image)?;
        if crate::rip::free_space(&root).is_none_or(|free| free < 256 << 20) {
            return Err("Insufficient space for a verified backup.".into());
        }
        // From this point onward even a failed operation must preserve all recovery evidence.
        let dir = self.staging.keep();
        let backup = dir.join("original.tar");
        drivecraft::progress::stage("Saving the original firmware");
        let capture = run_native(
            &self.backend,
            &self.drive,
            &dir,
            drivecraft::Operation::Capture {
                kind: drivecraft::Capture::Backup,
                device: Some(self.drive.letter.clone()),
                out: Some(backup.clone()),
            },
        )?;
        let bytes = bounded(&backup, MAX)?;
        drivecraft::progress::stage("Checking the saved backup");
        let backup_hash = digest(&bytes);
        let _backup = pin(&backup, &backup_hash, MAX)?;
        if !capture
            .lines()
            .any(|s| s.strip_prefix("sha256: ") == Some(backup_hash.as_str()))
        {
            return Err("Backup digest mismatch. No update performed.".into());
        }
        if !inventory().any(|i| {
            i.hash == backup_hash
                && matches_drive(i, &self.drive)
                && i.revision == self.drive.info.firmware
                && i.platform == self.image.platform
                && i.destination == self.image.destination
        }) {
            return Err(format!(
                "Backup differs from the reviewed original. No update performed. Files in {}",
                dir.display()
            ));
        }
        drivecraft::Firmware::from_bytes(bytes)
            .and_then(|f| f.validate_for_transfer())
            .map_err(|e| format!("Cannot validate the backup. {e}"))?;
        create(&dir.join("original.sha256"), backup_hash.as_bytes())?;
        drivecraft::progress::stage("Rechecking the update plan");
        let preview = run_native(
            &self.backend,
            &self.drive,
            &dir,
            update_operation(&self.drive, &dir, drivecraft::Mode::Preview),
        )?;
        if preview != self.preview {
            return Err("The device plan changed. Review again.".into());
        }
        validate_drive(&self.drive, self.image)?;
        if self.start.elapsed() >= Duration::from_secs(300) {
            return Err("Confirmation expired during backup. Review the drive again.".into());
        }
        if !observed_bridge(&self.drive) || !trial_device(&self.drive, self.image) {
            return Err("Connection qualification changed during backup.".into());
        }
        require_power(manual_mains)?;
        drivecraft::progress::stage("Final drive check before transfer");
        let id = self.backend.preview_id().ok_or("Missing device preview.")?;
        let marker = root.join(format!("pioneer-105-{id}.attempt"));
        create(&marker, dir.as_os_str().as_encoded_bytes()).map_err(|_| {
            "Attempt already recorded or unavailable. Stop and examine the backups."
        })?;
        File::open(&root)
            .and_then(|f| f.sync_all())
            .map_err(|_| "Cannot persist attempt record. No transfer started.")?;
        // No timer, cancellation, retry, recovery mode or override during a transfer.
        run_native(
            &self.backend,
            &self.drive,
            &dir,
            update_operation(&self.drive, &dir, drivecraft::Mode::ExecuteRiskAcknowledged),
        )
        .map_err(|e| {
            format!(
                "{e} Keep power connected. Do not retry. Backups in {}",
                dir.display()
            )
        })?;
        drivecraft::progress::stage("Checking installed version and LibreDrive");
        #[cfg(target_os = "linux")]
        crate::linux_drive::refresh_revisions();
        let drives = source::optical_drives();
        let mut same = drives
            .iter()
            .filter(|d| d.info.serial == self.drive.info.serial);
        let current = same.next().filter(|d| {
            if !matches_drive(self.image, d) {
                return false;
            }
            #[cfg(target_os = "linux")]
            {
                drivecraft::Backend::new()
                    .inquiry_revision(&d.letter, &d.info.maker, &d.info.model)
                    .is_ok_and(|v| v == self.image.revision)
            }
            #[cfg(not(target_os = "linux"))]
            {
                d.info.firmware == self.image.revision
            }
        });
        let Some(current) = current.filter(|_| same.next().is_none()) else {
            return Err(format!(
                "Installed revision unconfirmed. Do not retry. Backups in {}",
                dir.display()
            ));
        };
        if !libre(current).is_ok_and(|l| {
            l.values[0].eq_ignore_ascii_case("enabled")
                && l.values[1] == self.image.platform
                && l.values[3] == format!("{}/{}", self.image.revision, self.image.destination)
                && l.values[5] == "Yes"
                && l.values[6] == "Yes"
        }) {
            return Err(format!(
                "Revision confirmed but LibreDrive is unconfirmed. Do not retry. Backups in {}",
                dir.display()
            ));
        }
        Ok(format!(
            "Drive reports {} and LibreDrive enabled. Backups in {}",
            self.image.revision,
            dir.display()
        ))
    }
}

// Fixed inputs for the offline diagnostic. This path cannot create a Plan,
// invoke an external tool or enumerate local drives.
pub(crate) fn example() -> Result<(Drive, Image, Libre)> {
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
    fn working_drive_needs_proven_uhd_preservation() {
        let (mut d, i, mut r) = example();
        d.info.firmware = "1.01".into();
        r.values[0] = "Enabled".into();
        r.values[3] = "1.01/ID72".into();
        r.values[5] = "Yes".into();
        r.values[6] = "Yes".into();
        assert!(check_identity(&d, i, &r).is_ok());
        assert_eq!(
            higher_revisions(&d)
                .iter()
                .map(|x| x.revision)
                .collect::<Vec<_>>(),
            ["1.03", "1.05"]
        );
        assert!(compatible(&d, i, &r).is_err());
        assert!(manual_upgrade(&d, &r).is_none());
        assert!(automatic_target(&d, &r).is_err());
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_identity_is_separate_from_write_qualification() {
        let (mut d, image, r) = example();
        d.letter = "/dev/sr123456".into();
        assert!(check_identity(&d, image, &r).is_ok());
        assert!(compatible(&d, image, &r).is_err());
        assert!(!qualified(&d, image));
        d.letter = "/dev/sg0".into();
        assert!(check_identity(&d, image, &r).is_err());
    }

    #[test]
    fn grouped_library_and_legacy_lookup() {
        let (_, i, _) = example();
        let root = tempfile::tempdir().unwrap();
        let flat = root.path().join(i.name);
        fs::write(&flat, b"legacy").unwrap();
        assert_eq!(local_package(root.path(), i), Some(flat.clone()));
        let nested = package_path(root.path(), i, true).unwrap();
        assert_eq!(
            nested,
            root.path().join("Pioneer").join(i.model).join(i.name)
        );
        fs::write(&nested, b"new").unwrap();
        assert_eq!(local_package(root.path(), i), Some(nested));
        assert_eq!(fs::read(flat).unwrap(), b"legacy");
        assert!(package_path(root.path(), Image { model: "..", ..i }, true).is_err());
    }
    #[cfg(unix)]
    #[test]
    fn linked_manufacturer_cannot_redirect_downloads() {
        let (_, i, _) = example();
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("Pioneer")).unwrap();
        assert!(package_path(root.path(), i, true).is_err());
        assert!(!outside.path().join(i.model).exists());
    }
    #[test]
    fn rejects_unrecognized_image() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("firmware/catalog.tsv");
        assert!(identify(&path).is_err());
        assert!(check_file(&path).is_err());
    }
    #[test]
    fn pioneer_preview_rejects_changed_evidence() {
        let (mut d, _, mut r) = example();
        if cfg!(target_os = "linux") {
            d.letter = "/dev/sr0".into();
        }
        d.info.firmware = "1.01".into();
        let image = catalog()
            .find(|i| i.model == "BDR-S12JX" && i.revision == "1.05")
            .unwrap();
        for (k, v) in [
            (0, "Enabled"),
            (1, "RS8F01"),
            (2, "Original (unpatched)"),
            (3, "1.01/ID72"),
            (5, "Yes"),
            (6, "Yes"),
            (8, "PIONEER BDR-212T"),
        ] {
            r.values[k] = v.into();
        }
        assert!(trial_report(&d, image, &r));
        assert!(!trial_hardware(&d, image, None));
        assert_eq!(
            trial_hardware(&d, image, Some("SATA")),
            cfg!(target_os = "linux")
        );
        assert!(!trial_hardware(
            &d,
            Image {
                hash: "wrong",
                ..image
            },
            Some("USB:152d:0578:0415")
        ));
        r.values[3] = "1.05/ID72".into();
        assert!(!trial_report(&d, image, &r));
        d.info.firmware = "1.05".into();
        assert!(!trial_hardware(&d, image, Some("USB:152d:0578:0415")));
    }
    #[test]
    fn no_write_without_fresh_consent() {
        let (d, i, _) = example();
        let plan = |start| Plan {
            backend: Default::default(),
            drive: d.clone(),
            image: i,
            start,
            staging: tempfile::tempdir().unwrap(),
            preview: String::new(),
        };
        let phrase = plan(Instant::now()).phrase();
        for (age, confirm, entered) in [
            (0, false, phrase.as_str()),
            (0, true, "FLASH"),
            (301, true, phrase.as_str()),
        ] {
            let result =
                plan(Instant::now() - Duration::from_secs(age)).execute(entered, confirm, false);
            assert_eq!(result.unwrap_err(), "Confirmation missing or expired.");
        }
    }
    #[test]
    fn automatic_review_is_conservative() {
        let (d, i, mut info) = example();
        assert_eq!(automatic_target(&d, &info).unwrap(), i);
        assert!(!qualified(&d, i));
        info.values[0] = "Enabled".into();
        assert!(automatic_target(&d, &info).is_err());
        info.values[0] = "Possible".into();
        assert!(automatic_target(&d, &info).is_err());
        assert!(inspect(b"not an approved archive").is_err());
    }

    #[test]
    fn native_preview_has_no_overrides_and_fails_closed() {
        let (d, i, _) = example();
        let stage = tempfile::tempdir().unwrap();
        match update_operation(&d, stage.path(), drivecraft::Mode::Preview) {
            drivecraft::Operation::Update {
                kind:
                    drivecraft::Update::Flash {
                        backup: Some(ref p),
                        no_backup: false,
                        force_empty_tray: false,
                    },
                device: Some(ref letter),
                current: drivecraft::Current::Automatic,
                mode: drivecraft::Mode::Preview,
                ..
            } => {
                assert_eq!(p, &stage.path().join("preflash.tar"));
                assert_eq!(letter, &d.letter);
            }
            _ => panic!("unexpected operation"),
        }
        for (code, truncated, text) in
            [(1, false, "failed"), (0, true, "partial"), (0, false, "  ")]
        {
            assert!(checked_output(drivecraft::Outcome {
                code,
                stdout: text.as_bytes().to_vec(),
                stderr: vec![],
                truncated
            })
            .is_err());
        }
        let plan = Plan {
            backend: Default::default(),
            drive: d,
            image: i,
            start: Instant::now(),
            staging: stage,
            preview: String::new(),
        };
        let phrase = plan.phrase();
        assert!(plan
            .execute(&phrase, true, true)
            .unwrap_err()
            .contains("unqualified"));
    }

    #[test]
    #[ignore = "requires a private archive directory"]
    fn reviewed_transfer_inventory() {
        let root = PathBuf::from(std::env::var_os("DRIVECRAFT_INVENTORY").unwrap());
        let mut accepted = 0;
        let mut blocked = 0;
        for image in catalog() {
            let path = root.join("Pioneer").join(image.model).join(image.name);
            let data = bounded(&path, MAX).unwrap();
            let fw = drivecraft::Firmware::from_bytes(data.clone()).unwrap();
            match fw.validate_for_transfer() {
                Ok(_) => {
                    assert_eq!(
                        inspect(&data)
                            .unwrap_or_else(|e| panic!("{} {}: {e}", image.model, image.revision)),
                        image
                    );
                    if accepted == 0 {
                        let different = catalog().find(|i| *i != image).unwrap();
                        assert!(Selection::File(path, different)
                            .read()
                            .unwrap_err()
                            .contains("differs"));
                    }
                    if PERSONAL {
                        assert_eq!(Selection::Embedded(image).read().unwrap().0, image);
                    }
                    accepted += 1;
                }
                Err(_) => {
                    assert!(inspect(&data).is_err());
                    blocked += 1;
                }
            }
        }
        assert_eq!(accepted + blocked, 58);
        println!(
            "DriveCraft offline screening: {accepted} preflight candidates, {blocked} blocked."
        );
    }
}
