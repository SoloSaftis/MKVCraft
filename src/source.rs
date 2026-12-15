//! Opening a source: a disc drive, a disc folder, a disc image file or loose video files.
//!
//! A disc in a drive is read the way Windows shows it (its files under the drive letter), which
//! works with every drive Windows itself can use: built-in or USB, CD, DVD, Blu-ray and Ultra HD
//! Blu-ray readers alike. When Windows cannot show the files of a disc, the disc is read directly
//! with this program's own reader of the disc file system.

use crate::bd::{self, Disc, ScanOptions};
use crate::codecs::{Codec, TrackInit};
use crate::udf::UdfFs;
use crate::vfs::{DiscFs, OsFs};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// What a drive says about itself.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct DriveInfo {
    pub maker: String,
    pub model: String,
    pub firmware: String,
    /// How the drive is connected: USB, SATA and so on. Empty when not known.
    pub bus: String,
    /// The families of disc the drive says it can read.
    pub reads_cd: bool,
    pub reads_dvd: bool,
    pub reads_bluray: bool,
    /// False when the drive did not answer the question at all.
    pub reads_known: bool,
    /// The drive's own serial number. Empty when it gives none.
    pub serial: String,
    /// The date and time the drive says its firmware was made, as `YYYY-MM-DD HH:MM`. Empty
    /// when it gives none.
    pub firmware_date: String,
    /// What the drive states about the disc copy-protection standard it implements. `None`
    /// when it states nothing (a virtual drive, a CD or DVD drive).
    pub protection: Option<ProtectionStatement>,
}

/// The drive's own statement about the Blu-ray copy-protection standard (AACS) built into it.
/// This is read from the drive's standard list of features; nothing is tried out on the drive.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct ProtectionStatement {
    /// The flag byte as the drive gives it.
    pub flags: u8,
    /// The version of the standard the drive names.
    pub version: u8,
    /// The drive can scramble what it sends to the computer ("bus encryption").
    pub bus_encryption: bool,
    /// How many protected sessions the drive can hold at once.
    pub sessions: u8,
}

impl ProtectionStatement {
    /// One line for the window.
    pub fn text(&self) -> String {
        format!(
            "AACS version {}; bus encryption {}; flags {:02X}",
            self.version,
            if self.bus_encryption {
                "supported"
            } else {
                "not supported"
            },
            self.flags
        )
    }
}

/// Reads the drive's serial number, firmware date and protection statement out of its standard
/// list of features (the answer to "get configuration": an 8-byte head, then features, each a
/// 4-byte head - number, flags, length - followed by its data). Bounds-checked throughout: a
/// short or odd answer just leaves the facts empty.
#[cfg(any(windows, test))]
pub fn read_features(answer: &[u8], info: &mut DriveInfo) {
    let mut at = 8usize;
    let mut guard = 0;
    while at + 4 <= answer.len() && guard < 512 {
        guard += 1;
        let code = u16::from_be_bytes([answer[at], answer[at + 1]]);
        let len = answer[at + 3] as usize;
        let data = &answer[at + 4..(at + 4 + len).min(answer.len())];
        match code {
            // Drive serial number: plain text, padded with spaces.
            0x0108 => {
                let text: String = data
                    .iter()
                    .take_while(|&&b| b != 0)
                    .map(|&b| {
                        if (0x20..0x7F).contains(&b) {
                            b as char
                        } else {
                            ' '
                        }
                    })
                    .collect();
                info.serial = text.trim().to_string();
            }
            // Firmware information: 14 digits, century to second.
            0x010C => {
                if data.len() >= 14 && data[..14].iter().all(|b| b.is_ascii_digit()) {
                    let d = |i: usize| String::from_utf8_lossy(&data[i..i + 2]).to_string();
                    info.firmware_date =
                        format!("{}{}-{}-{} {}:{}", d(0), d(2), d(4), d(6), d(8), d(10));
                }
            }
            // The copy-protection feature: flags, block count, session count, version.
            0x010D if data.len() >= 4 => {
                info.protection = Some(ProtectionStatement {
                    flags: data[0],
                    version: data[3],
                    bus_encryption: data[0] & 0x10 != 0,
                    sessions: data[2] & 0x0F,
                });
            }
            _ => {}
        }
        at += 4 + len;
    }
}

impl DriveInfo {
    /// Maker and model in one line, or an empty text when the drive gave no name.
    pub fn name(&self) -> String {
        format!("{} {}", self.maker, self.model).trim().to_string()
    }

    pub fn reads_text(&self) -> String {
        if !self.reads_known {
            return String::new();
        }
        let mut v = Vec::new();
        if self.reads_cd {
            v.push("CD");
        }
        if self.reads_dvd {
            v.push("DVD");
        }
        if self.reads_bluray {
            v.push("Blu-ray");
        }
        if v.is_empty() {
            "nothing this program knows".to_string()
        } else {
            v.join(", ")
        }
    }
}

/// The kind of disc that is in a drive, as the drive reports it.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub enum Media {
    /// The drive did not say (or there is no disc).
    #[default]
    Unknown,
    Cd,
    Dvd,
    BluRay,
    HdDvd,
    Other(u16),
}

impl Media {
    /// From the "current profile" number of the drive (the standard list for disc drives).
    #[cfg(windows)]
    pub fn from_profile(profile: u16) -> (Media, &'static str) {
        match profile {
            0x0008 => (Media::Cd, "CD-ROM"),
            0x0009 => (Media::Cd, "CD-R"),
            0x000A => (Media::Cd, "CD-RW"),
            0x0010 => (Media::Dvd, "DVD-ROM"),
            0x0011 => (Media::Dvd, "DVD-R"),
            0x0012 => (Media::Dvd, "DVD-RAM"),
            0x0013 | 0x0014 => (Media::Dvd, "DVD-RW"),
            0x0015 | 0x0016 => (Media::Dvd, "DVD-R DL"),
            0x001A => (Media::Dvd, "DVD+RW"),
            0x001B => (Media::Dvd, "DVD+R"),
            0x002A => (Media::Dvd, "DVD+RW DL"),
            0x002B => (Media::Dvd, "DVD+R DL"),
            0x0040 => (Media::BluRay, "BD-ROM"),
            0x0041 | 0x0042 => (Media::BluRay, "BD-R"),
            0x0043 => (Media::BluRay, "BD-RE"),
            0x0058 => (Media::BluRay, "BD-R XL"),
            0x005A => (Media::BluRay, "BD-RE XL"),
            0x0050 => (Media::HdDvd, "HD DVD-ROM"),
            0x0051 => (Media::HdDvd, "HD DVD-R"),
            0x0052 => (Media::HdDvd, "HD DVD-RAM"),
            0 => (Media::Unknown, ""),
            other => (Media::Other(other), ""),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Drive {
    /// Root path such as `D:\`.
    pub root: PathBuf,
    pub letter: String,
    /// Empty when no disc is in the drive.
    pub label: String,
    /// Windows shows the files of the disc.
    pub has_disc: bool,
    pub info: DriveInfo,
    pub media: Media,
    /// The exact kind of disc, such as `BD-ROM`. Empty when not known.
    pub media_name: String,
    /// The file system Windows found on the disc (`UDF`, `CDFS`). Empty when none.
    pub file_system: String,
}

impl Drive {
    /// A disc is in the drive, whether or not Windows can show its files.
    pub fn disc_present(&self) -> bool {
        self.has_disc || self.media != Media::Unknown
    }

    /// The line shown for the kind of disc.
    pub fn media_text(&self) -> String {
        let family = match self.media {
            Media::Cd => "CD",
            Media::Dvd => "DVD",
            Media::BluRay => "Blu-ray disc",
            Media::HdDvd => "HD DVD",
            Media::Other(_) => "Disc of an unknown kind",
            Media::Unknown if self.has_disc => "Disc",
            Media::Unknown => return "Empty drive".to_string(),
        };
        let mut s = family.to_string();
        if !self.media_name.is_empty() {
            s.push_str(&format!(" ({})", self.media_name));
        }
        // What the drive calls the disc says nothing sure about what is on it (a virtual drive
        // calls every image a DVD), so nothing is ruled out here; opening the disc tells.
        if !self.has_disc {
            s.push_str(" — not mounted, reading directly");
        }
        s
    }

    /// True for a real drive that says it cannot read Blu-ray discs.
    pub fn lacks_bluray(&self) -> bool {
        self.info.reads_known && !self.info.reads_bluray && self.info.bus != "virtual drive"
    }

    /// The line for the list of drives.
    pub fn list_text(&self) -> String {
        let name = self.info.name();
        let mut s = self.letter.clone();
        if !name.is_empty() {
            s.push_str(&format!(" {name}"));
        }
        if self.has_disc {
            s.push_str(&format!(
                " — {}",
                if self.label.is_empty() {
                    "disc"
                } else {
                    &self.label
                }
            ));
        } else if self.disc_present() {
            s.push_str(" — disc");
        } else {
            s.push_str(" — no disc");
        }
        s
    }
}

#[cfg(windows)]
mod win {
    use super::{DriveInfo, Media};

    #[link(name = "kernel32")]
    extern "system" {
        pub fn GetLogicalDrives() -> u32;
        pub fn GetDriveTypeW(root: *const u16) -> u32;
        pub fn GetVolumeInformationW(
            root: *const u16,
            name: *mut u16,
            name_len: u32,
            serial: *mut u32,
            max_component: *mut u32,
            flags: *mut u32,
            fs_name: *mut u16,
            fs_name_len: u32,
        ) -> i32;
        pub fn SetErrorMode(mode: u32) -> u32;
        pub fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            security: *mut core::ffi::c_void,
            disposition: u32,
            flags: u32,
            template: *mut core::ffi::c_void,
        ) -> isize;
        pub fn DeviceIoControl(
            handle: isize,
            code: u32,
            input: *mut core::ffi::c_void,
            input_len: u32,
            output: *mut core::ffi::c_void,
            output_len: u32,
            returned: *mut u32,
            overlapped: *mut core::ffi::c_void,
        ) -> i32;
        pub fn CloseHandle(handle: isize) -> i32;
    }
    pub const DRIVE_CDROM: u32 = 5;
    pub const SEM_FAILCRITICALERRORS: u32 = 1;
    pub const GENERIC_READ: u32 = 0x8000_0000;
    pub const GENERIC_WRITE: u32 = 0x4000_0000;
    pub const FILE_SHARE_READ_WRITE: u32 = 3;
    pub const OPEN_EXISTING: u32 = 3;
    pub const IOCTL_STORAGE_EJECT_MEDIA: u32 = 0x002D_4808;
    const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
    const IOCTL_CDROM_GET_CONFIGURATION: u32 = 0x0002_4058;

    pub fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Opens the drive itself (`letter` is like `D:`). `access` 0 is enough for questions about
    /// the drive; reading what the disc is needs read access.
    pub fn open_device(letter: &str, access: u32) -> Option<isize> {
        let name = wide(&format!("\\\\.\\{letter}"));
        // SAFETY: the name is NUL-terminated and outlives the call.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                access,
                FILE_SHARE_READ_WRITE,
                std::ptr::null_mut(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        if handle == -1 || handle == 0 {
            None
        } else {
            Some(handle)
        }
    }

    fn text_at(buf: &[u8], offset: usize) -> String {
        if offset == 0 || offset >= buf.len() {
            return String::new();
        }
        let end = buf[offset..]
            .iter()
            .position(|&b| b == 0)
            .map(|n| offset + n)
            .unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[offset..end])
            .trim()
            .to_string()
    }

    fn u32_at(buf: &[u8], at: usize) -> u32 {
        buf.get(at..at + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .unwrap_or(0)
    }

    /// Maker, model, firmware and connection of a drive, from the standard description every
    /// storage device gives Windows.
    pub fn identity(letter: &str) -> DriveInfo {
        let mut info = DriveInfo::default();
        let Some(handle) = open_device(letter, 0) else {
            return info;
        };
        // The question: "the device description, the standard one" (three zero numbers).
        let mut query = [0u8; 12];
        let mut out = vec![0u8; 1024];
        let mut returned = 0u32;
        // SAFETY: both buffers are ours, sized as passed, and outlive the call; the handle is
        // valid until closed below.
        let ok = unsafe {
            DeviceIoControl(
                handle,
                IOCTL_STORAGE_QUERY_PROPERTY,
                query.as_mut_ptr().cast(),
                query.len() as u32,
                out.as_mut_ptr().cast(),
                out.len() as u32,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        // SAFETY: the handle came from `open_device` and is closed once.
        unsafe { CloseHandle(handle) };
        if ok == 0 || (returned as usize) < 32 {
            return info;
        }
        let out = &out[..(returned as usize).min(out.len())];
        info.maker = text_at(out, u32_at(out, 12) as usize);
        info.model = text_at(out, u32_at(out, 16) as usize);
        info.firmware = text_at(out, u32_at(out, 20) as usize);
        info.bus = match u32_at(out, 28) {
            1 => "SCSI",
            2 => "ATAPI",
            3 => "ATA",
            4 => "FireWire",
            7 => "USB",
            8 => "RAID",
            9 => "iSCSI",
            10 => "SAS",
            11 => "SATA",
            14 | 15 => "virtual drive",
            17 => "NVMe",
            _ => "",
        }
        .to_string();
        info
    }

    /// Asks the drive what disc is in it and which kinds of disc it can read. Returns the
    /// current kind, its exact name, and fills the "reads" facts of `info` when the drive lists
    /// them.
    pub fn configuration(letter: &str, info: &mut DriveInfo) -> (Media, String) {
        let Some(handle) = open_device(letter, GENERIC_READ) else {
            return (Media::Unknown, String::new());
        };
        // The question: every feature, starting with the first (the list of disc kinds).
        let mut query = [0u8; 24];
        let mut out = vec![0u8; 4096];
        let mut returned = 0u32;
        // SAFETY: as in `identity`.
        let ok = unsafe {
            DeviceIoControl(
                handle,
                IOCTL_CDROM_GET_CONFIGURATION,
                query.as_mut_ptr().cast(),
                query.len() as u32,
                out.as_mut_ptr().cast(),
                out.len() as u32,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        // SAFETY: the handle came from `open_device` and is closed once.
        unsafe { CloseHandle(handle) };
        if ok == 0 || (returned as usize) < 8 {
            return (Media::Unknown, String::new());
        }
        let out = &out[..(returned as usize).min(out.len())];
        let current = u16::from_be_bytes([out[6], out[7]]);
        // The first feature (number 0) is the list of every kind of disc the drive handles.
        if out.len() >= 12 && out[8] == 0 && out[9] == 0 {
            let len = out[11] as usize;
            let list = &out[12..(12 + len).min(out.len())];
            info.reads_known = true;
            for entry in list.as_chunks::<4>().0 {
                match Media::from_profile(u16::from_be_bytes([entry[0], entry[1]])).0 {
                    Media::Cd => info.reads_cd = true,
                    Media::Dvd => info.reads_dvd = true,
                    Media::BluRay => info.reads_bluray = true,
                    _ => {}
                }
            }
        }
        super::read_features(out, info);
        let (media, name) = Media::from_profile(current);
        (media, name.to_string())
    }
}

/// Open only a rediscovered optical device for read-only data-sector measurements.
pub(crate) fn benchmark_device(letter: &str) -> std::io::Result<(std::fs::File, u64, Option<u32>)> {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use std::ptr::null_mut;
        if letter.len() != 2 || !letter.as_bytes()[0].is_ascii_uppercase() || !letter.ends_with(':')
        {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        let device = std::fs::File::open(format!(r"\\.\{letter}"))?;
        let mut bytes = 0i64;
        let mut returned = 0;
        // SAFETY: synchronous IOCTL_DISK_GET_LENGTH_INFO with a live file and
        // exactly one writable LARGE_INTEGER. No input or overlapped request.
        let ok = unsafe {
            win::DeviceIoControl(
                device.as_raw_handle() as isize,
                0x0007405c,
                null_mut(),
                0,
                (&mut bytes as *mut i64).cast(),
                8,
                &mut returned,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        if returned != 8 || bytes <= 0 {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        Ok((device, bytes as u64, None))
    }
    #[cfg(target_os = "linux")]
    {
        crate::linux_drive::benchmark_device(letter)
    }
    #[cfg(target_os = "macos")]
    {
        let item = crate::mac_drive::selected(crate::mac_native::list(), letter)
            .map_err(std::io::Error::other)?;
        crate::mac_native::open(&item)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = letter;
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// The optical drives of this computer.
pub fn optical_drives() -> Vec<Drive> {
    #[cfg(windows)]
    {
        use win::*;
        let mut out = Vec::new();
        // SAFETY: plain Win32 calls with NUL-terminated buffers that outlive each call. The
        // error mode keeps Windows from showing a "no disc" box for an empty drive.
        unsafe {
            let old = SetErrorMode(SEM_FAILCRITICALERRORS);
            let mask = GetLogicalDrives();
            for i in 0..26u32 {
                if mask & (1 << i) == 0 {
                    continue;
                }
                let letter = (b'A' + i as u8) as char;
                let root = wide(&format!("{letter}:\\"));
                if GetDriveTypeW(root.as_ptr()) != DRIVE_CDROM {
                    continue;
                }
                let mut name = [0u16; 261];
                let mut fs_name = [0u16; 64];
                let ok = GetVolumeInformationW(
                    root.as_ptr(),
                    name.as_mut_ptr(),
                    name.len() as u32,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    fs_name.as_mut_ptr(),
                    fs_name.len() as u32,
                );
                let text = |b: &[u16]| {
                    String::from_utf16_lossy(&b[..b.iter().position(|&c| c == 0).unwrap_or(0)])
                };
                let letter = format!("{letter}:");
                let mut info = identity(&letter);
                let (media, media_name) = configuration(&letter, &mut info);
                out.push(Drive {
                    root: PathBuf::from(format!("{letter}\\")),
                    label: if ok != 0 { text(&name) } else { String::new() },
                    has_disc: ok != 0,
                    info,
                    media,
                    media_name,
                    file_system: if ok != 0 {
                        text(&fs_name)
                    } else {
                        String::new()
                    },
                    letter,
                });
            }
            SetErrorMode(old);
        }
        out
    }
    #[cfg(target_os = "linux")]
    {
        crate::linux_drive::drives()
    }
    #[cfg(target_os = "macos")]
    {
        crate::mac_native::list()
            .into_iter()
            .map(|o| o.drive)
            .collect()
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        Vec::new()
    }
}

pub enum Source {
    Disc(Arc<dyn DiscFs>),
    Files(Arc<dyn DiscFs>, Vec<String>),
}

fn is_video_file(p: &Path) -> bool {
    matches!(
        p.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref(),
        Some("m2ts") | Some("mts") | Some("ts") | Some("m2t")
    )
}

/// The drive letter (`D:`) when a path is the root of a drive (`D:\` or `D:`), or the drive
/// itself (`\\.\D:`).
fn drive_letter_of(path: &Path) -> Option<String> {
    let s = path.to_string_lossy();
    let s = s.strip_prefix(r"\\.\").unwrap_or(&s);
    let b = s.as_bytes();
    if (b.len() == 2 || (b.len() == 3 && b[2] == b'\\'))
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
    {
        Some(s[..2].to_ascii_uppercase())
    } else {
        None
    }
}

/// How long a drive gets to make a freshly inserted disc readable.
const READY_TRIES: u32 = 40;

/// Opens the disc in a drive. Waits while the drive is still getting the disc ready, and reads
/// the disc directly when Windows cannot show its files.
fn open_drive(
    letter: &str,
    direct_only: bool,
    log: &mut dyn FnMut(String),
) -> Result<Source, String> {
    let root = PathBuf::from(format!("{letter}\\"));
    let device = PathBuf::from(format!("\\\\.\\{letter}"));
    let mut last = String::new();
    let mut seen_disc = false;
    for attempt in 0..READY_TRIES {
        let drive = optical_drives().into_iter().find(|d| d.letter == letter);
        seen_disc |= drive.as_ref().map(|d| d.disc_present()).unwrap_or(false);
        if let Some(d) = &drive {
            if !direct_only && d.has_disc && std::fs::read_dir(&root).is_ok() {
                return Ok(Source::Disc(Arc::new(OsFs::new(&root, d.label.clone()))));
            }
        } else if !direct_only && root.is_dir() {
            // Not a disc drive at all: an ordinary drive letter that holds a disc folder.
            return Ok(Source::Disc(Arc::new(OsFs::new(&root, String::new()))));
        }
        match UdfFs::open(&device) {
            Ok(fs) => {
                if !direct_only {
                    log(format!("Windows does not show the files of the disc in {letter}; reading the disc directly."));
                }
                return Ok(Source::Disc(Arc::new(fs)));
            }
            Err(e) => last = e.to_string(),
        }
        let present = drive.as_ref().map(|d| d.disc_present()).unwrap_or(false);
        // Error 21 is "the device is not ready": the drive is still spinning the disc up, so
        // keep waiting the full budget. A disc that is present but gives some other transient
        // error (Windows still taking hold of it) gets a shorter window.
        let getting_ready = last.contains("os error 21") || (present && attempt < 12);
        if !getting_ready {
            break;
        }
        if attempt == 0 {
            log(format!("Waiting for drive {letter} to get the disc ready…"));
        }
        std::thread::sleep(std::time::Duration::from_millis(750));
    }
    if !seen_disc && !last.contains("os error 21") {
        return Err(format!("There is no disc in drive {letter}."));
    }
    Err(format!(
        "The disc in drive {letter} could not be read: {last}"
    ))
}

/// Works out what a path is and opens it for reading. Used by the engine_cli example.
#[allow(dead_code)]
pub fn open_path(path: &Path) -> Result<Source, String> {
    open_path_logged(path, &mut |_| {})
}

/// As `open_path`, and says in the log when it has to wait for a drive or read a disc directly.
pub fn open_path_logged(path: &Path, log: &mut dyn FnMut(String)) -> Result<Source, String> {
    #[cfg(target_os = "linux")]
    if let Some(device) = path
        .to_str()
        .filter(|s| crate::linux_drive::optical_name(s))
    {
        let drive = optical_drives()
            .into_iter()
            .find(|d| d.letter == device)
            .ok_or("Optical drive disconnected.")?;
        if let Some(dir) = crate::linux_drive::mounted(device) {
            if dir.join("BDMV").is_dir() && std::fs::read_dir(&dir).is_ok() {
                return Ok(Source::Disc(Arc::new(OsFs::new(&dir, drive.label))));
            }
        }
        log(format!("Reading the UDF disc directly from {device}."));
        return UdfFs::open(path).map(|fs|Source::Disc(Arc::new(fs)))
            .map_err(|e|format!("Cannot read {device}. Check disc access in your file manager or open the mounted folder. {e}"));
    }
    #[cfg(target_os = "macos")]
    if crate::mac_drive::source_id(path).is_some() {
        let item = crate::mac_drive::current(path)?;
        if let Some(dir) = &item.mount {
            if dir.join("BDMV").is_dir() && std::fs::read_dir(dir).is_ok() {
                return crate::mac_drive::guarded_folder(item);
            }
        }
        log("Reading optical UDF sectors directly through macOS.".into());
        return UdfFs::open(path).map(|fs|Source::Disc(Arc::new(fs))).map_err(|e|format!("Cannot read optical data. Check removable volume access or open the mounted folder. {e}"));
    }
    if let Some(letter) = drive_letter_of(path) {
        let direct_only = crate::image::is_device_path(path);
        if direct_only || optical_drives().iter().any(|d| d.letter == letter) {
            return open_drive(&letter, direct_only, log);
        }
    }
    let md = std::fs::metadata(path).map_err(|e| format!("Cannot open {}: {e}", path.display()))?;
    if md.is_dir() {
        let mut root = path.to_path_buf();
        // Picking the BDMV folder itself, or a folder inside it, means the disc folder above.
        for _ in 0..2 {
            let name = root
                .file_name()
                .map(|n| n.to_string_lossy().to_ascii_uppercase())
                .unwrap_or_default();
            if name == "BDMV"
                || ((name == "STREAM" || name == "PLAYLIST") && !root.join("BDMV").exists())
            {
                if let Some(parent) = root.parent() {
                    root = parent.to_path_buf();
                    continue;
                }
            }
            break;
        }
        #[cfg(target_os = "macos")]
        if let Some(item) = crate::mac_drive::mounted_source(crate::mac_native::list(), &root)? {
            return crate::mac_drive::guarded_folder(item);
        }
        let label = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        #[cfg(not(target_os = "macos"))]
        let label = optical_drives()
            .into_iter()
            .find(|d| d.root == root)
            .map(|d| d.label)
            .unwrap_or(label);
        return Ok(Source::Disc(Arc::new(OsFs::new(&root, label))));
    }
    if is_video_file(path) {
        let parent = path.parent().unwrap_or(Path::new("."));
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        return Ok(Source::Files(
            Arc::new(OsFs::new(parent, String::new())),
            vec![name],
        ));
    }
    if crate::udf::looks_like_udf(path) {
        let fs = UdfFs::open(path)
            .map_err(|e| format!("Cannot read the image file {}: {e}", path.display()))?;
        return Ok(Source::Disc(Arc::new(fs)));
    }
    Err(format!(
        "{} is not a disc folder, a disc image or a video file this version can read.",
        path.display()
    ))
}

/// Opens one source, or several loose video files from one folder.
pub fn open_files(paths: &[PathBuf], log: &mut dyn FnMut(String)) -> Result<Source, String> {
    if paths.is_empty() {
        return Err("Choose at least one source file.".into());
    }
    if paths.len() == 1 {
        return open_path_logged(&paths[0], log);
    }
    let parent = paths[0].parent().unwrap_or(Path::new(".")).to_path_buf();
    let mut names = Vec::new();
    for p in paths {
        if p.parent() != Some(parent.as_path()) || !is_video_file(p) {
            return Err(
                "Pick video files (.m2ts, .mts, .ts) from one folder, or a single disc image."
                    .into(),
            );
        }
        names.push(
            p.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        );
    }
    Ok(Source::Files(
        Arc::new(OsFs::new(&parent, String::new())),
        names,
    ))
}

/// Reads the titles of an opened source.
pub fn scan(
    source: Source,
    opts: &ScanOptions,
    log: &mut dyn FnMut(String),
) -> Result<Disc, String> {
    let mut probe =
        |fs: &dyn DiscFs, path: &str, wanted: &[(u16, Codec)]| -> HashMap<u16, TrackInit> {
            crate::rip::probe_streams(fs, path, wanted, 32 * 1024 * 1024)
        };
    match source {
        Source::Disc(fs) => {
            let fs = crate::aacs_pipeline::open(fs, &opts.keys_path, log);
            bd::scan_bluray(fs, opts, &mut probe, log)
        }
        Source::Files(fs, names) => bd::scan_files(fs, &names, opts, &mut probe, log),
    }
}

/// Spot-check all clips, including extras hidden by the minimum title duration.
pub fn check_samples(disc: &Disc, log: &mut dyn FnMut(String)) -> Result<(), String> {
    use std::io::{Read, Seek, SeekFrom};
    let root = bd::identify(&*disc.fs)
        .1
        .ok_or("Choose a Blu-ray disc, image or folder.")?;
    let dir = if root.is_empty() {
        "STREAM".to_string()
    } else {
        format!("{root}/STREAM")
    };
    let entries = disc.fs.list(&dir).map_err(|e| e.to_string())?;
    let mut count = 0;
    for clip in entries {
        if clip.is_dir || !clip.name.to_ascii_lowercase().ends_with(".m2ts") {
            continue;
        }
        let path = format!("{dir}/{}", clip.name);
        let mut file = disc.fs.open(&path).map_err(|e| e.to_string())?;
        let units = clip.size / 6144;
        if units == 0 || !clip.size.is_multiple_of(6144) {
            return Err(format!("Incomplete or empty video unit in {path}."));
        }
        let mut previous = None;
        for unit in [0, units / 2, units - 1] {
            if previous == Some(unit) {
                continue;
            }
            previous = Some(unit);
            let mut buf = [0; 6144];
            file.seek(SeekFrom::Start(unit * 6144))
                .and_then(|_| file.read_exact(&mut buf))
                .map_err(|e| format!("{path} at unit {unit}: {e}"))?;
            if !crate::aacs_pipeline::packets_ok(&buf) {
                return Err(format!("Invalid video packets in {path} at unit {unit}."));
            }
            count += 1;
        }
        log(format!(
            "{path} passed {} packet checks.",
            units.min(3) * 32
        ));
    }
    if count == 0 {
        return Err("No Blu-ray video clips found.".into());
    }
    log(format!(
        "Checked {} packets across the disc, sampling the first, middle and final units.",
        count * 32
    ));
    Ok(())
}

/// Closes the tray of a disc drive, so the disc on it is taken in. `letter` is like `D:`.
/// Drives without a motor for the tray (most slim and slot drives) cannot do this and say so.
pub fn close_tray(letter: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        use win::*;
        let ok_letter = letter.len() == 2
            && letter.as_bytes()[0].is_ascii_alphabetic()
            && letter.as_bytes()[1] == b':';
        if !ok_letter {
            return Err(format!("\"{letter}\" is not a drive letter."));
        }
        let name = wide(&format!("\\\\.\\{letter}"));
        // The standard Windows request "load the disc", the opposite of "eject".
        const IOCTL_STORAGE_LOAD_MEDIA: u32 = 0x002D_480C;
        // SAFETY: the name is NUL-terminated and outlives the call; the handle is checked
        // before use and closed once; no buffers are passed.
        unsafe {
            let handle = CreateFileW(
                name.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ_WRITE,
                std::ptr::null_mut(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            );
            if handle == -1 {
                return Err(format!(
                    "Drive {letter} could not be reached: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let mut returned = 0u32;
            let ok = DeviceIoControl(
                handle,
                IOCTL_STORAGE_LOAD_MEDIA,
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            );
            let problem = std::io::Error::last_os_error();
            CloseHandle(handle);
            if ok == 0 {
                return Err(format!("Drive {letter} did not close its tray: {problem}. Some drives (slim and slot drives) have to be pushed shut by hand."));
            }
        }
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        crate::linux_drive::tray(letter, true)
    }
    #[cfg(target_os = "macos")]
    {
        crate::mac_native::tray(letter, true)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        Err(format!(
            "Closing the tray of drive {letter} is only available on Windows."
        ))
    }
}

/// Opens the tray of a disc drive (or releases the disc). `letter` is like `D:`.
pub fn eject(letter: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        use win::*;
        let ok_letter = letter.len() == 2
            && letter.as_bytes()[0].is_ascii_alphabetic()
            && letter.as_bytes()[1] == b':';
        if !ok_letter {
            return Err(format!("\"{letter}\" is not a drive letter."));
        }
        let name = wide(&format!("\\\\.\\{letter}"));
        // SAFETY: the name is NUL-terminated and outlives the call; the handle is checked
        // before use and closed once; the only buffer passed is one byte of ours.
        unsafe {
            // Read+write makes the lock and dismount below more likely to be granted. If the
            // drive refuses a writable handle, fall back to read-only and eject anyway.
            let mut handle = CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ_WRITE,
                std::ptr::null_mut(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            );
            if handle == -1 {
                handle = CreateFileW(
                    name.as_ptr(),
                    GENERIC_READ,
                    FILE_SHARE_READ_WRITE,
                    std::ptr::null_mut(),
                    OPEN_EXISTING,
                    0,
                    std::ptr::null_mut(),
                );
            }
            if handle == -1 {
                return Err(format!(
                    "Drive {letter} could not be reached: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let mut returned = 0u32;
            // The usual order for letting a disc go: take the volume for ourselves and close
            // Windows' view of its files (both may be refused when another program has files of
            // the disc open; the eject is tried all the same), allow removal, then eject.
            const FSCTL_LOCK_VOLUME: u32 = 0x0009_0018;
            const FSCTL_DISMOUNT_VOLUME: u32 = 0x0009_0020;
            const IOCTL_STORAGE_MEDIA_REMOVAL: u32 = 0x002D_4804;
            if DeviceIoControl(
                handle,
                FSCTL_LOCK_VOLUME,
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            ) != 0
            {
                DeviceIoControl(
                    handle,
                    FSCTL_DISMOUNT_VOLUME,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null_mut(),
                    0,
                    &mut returned,
                    std::ptr::null_mut(),
                );
            }
            let mut prevent = [0u8; 1];
            DeviceIoControl(
                handle,
                IOCTL_STORAGE_MEDIA_REMOVAL,
                prevent.as_mut_ptr().cast(),
                1,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            );
            let ok = DeviceIoControl(
                handle,
                IOCTL_STORAGE_EJECT_MEDIA,
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            );
            let problem = std::io::Error::last_os_error();
            CloseHandle(handle);
            if ok == 0 {
                return Err(format!("Drive {letter} did not eject: {problem}"));
            }
        }
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        crate::linux_drive::tray(letter, false)
    }
    #[cfg(target_os = "macos")]
    {
        crate::mac_native::tray(letter, false)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        Err(format!(
            "Ejecting drive {letter} is only available on Windows."
        ))
    }
}

#[cfg(test)]
mod feature_tests {
    use super::*;

    /// A made-up answer: head, then serial number, firmware date and protection features.
    fn answer() -> Vec<u8> {
        let mut v = vec![0u8; 8];
        v.extend([0x01, 0x08, 0x03, 8]);
        v.extend(b"AB12345 ");
        v.extend([0x01, 0x0C, 0x03, 16]);
        v.extend(b"20190314153000\0\0");
        v.extend([0x01, 0x0D, 0x09, 4, 0x13, 4, 0x01, 1]);
        v
    }

    #[test]
    fn reads_serial_date_and_protection() {
        let mut info = DriveInfo::default();
        read_features(&answer(), &mut info);
        assert_eq!(info.serial, "AB12345");
        assert_eq!(info.firmware_date, "2019-03-14 15:30");
        let p = info.protection.expect("protection statement");
        assert_eq!(
            (p.flags, p.version, p.bus_encryption, p.sessions),
            (0x13, 1, true, 1)
        );
        assert_eq!(
            p.text(),
            "AACS version 1; bus encryption supported; flags 13"
        );
    }

    #[test]
    fn short_or_odd_answers_leave_the_facts_empty() {
        let full = answer();
        for cut in 0..full.len() {
            let mut info = DriveInfo::default();
            read_features(&full[..cut], &mut info);
        }
        let mut info = DriveInfo::default();
        read_features(&[0xFF; 300], &mut info);
        assert!(
            info.serial.is_empty() && info.firmware_date.is_empty() && info.protection.is_none()
        );
        // A date that is not all digits is not shown.
        let mut bad = vec![0u8; 8];
        bad.extend([0x01, 0x0C, 0x03, 16]);
        bad.extend(b"2019-03-14 15:30");
        let mut info = DriveInfo::default();
        read_features(&bad, &mut info);
        assert!(info.firmware_date.is_empty());
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn empty_file_selection_returns_an_error() {
        assert!(super::open_files(&[], &mut |_| {}).is_err());
    }
}
