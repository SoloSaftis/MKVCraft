//! Read the kernel drive list and match mounts by major/minor, not by label.
//! Polling never opens a device or starts an external process.
use crate::source::{Drive, DriveInfo, Media};
use std::path::{Path, PathBuf};

pub fn optical_name(device: &str) -> bool {
    device
        .strip_prefix("/dev/sr")
        .is_some_and(|n| !n.is_empty() && n.len() <= 6 && n.bytes().all(|b| b.is_ascii_digit()))
}

fn mount_point(mounts: &str, number: &str) -> Option<PathBuf> {
    mounts.lines().find_map(|line| {
        let (entry, details) = line.split_once(" - ")?;
        let mut fields = entry.split_ascii_whitespace();
        if fields.nth(2)? != number
            || fields.next()? != "/"
            || !matches!(details.split_ascii_whitespace().next()?, "udf" | "iso9660")
        {
            return None;
        }
        let dir = fields
            .next()?
            .replace("\\040", " ")
            .replace("\\011", "\t")
            .replace("\\012", "\n")
            .replace("\\134", "\\");
        // Interpret the kernel's POSIX path syntax independently of the test host.
        (dir.starts_with('/')
            && dir.len() > 1
            && !dir.split('/').any(|part| matches!(part, "." | "..")))
        .then(|| PathBuf::from(dir))
    })
}

fn read_drive(
    path: &str,
    props: &str,
    dir: Option<&Path>,
    sectors: u64,
    mut info: DriveInfo,
) -> Drive {
    let get = |key: &str| {
        props
            .lines()
            .filter_map(|s| s.strip_prefix("E:")?.split_once('='))
            .find_map(|(k, v)| (k == key).then_some(v))
            .unwrap_or_default()
    };
    let yes = |key: &str| get(key) == "1";
    info.serial = get("ID_SERIAL_SHORT").into();
    info.bus = get("ID_BUS").to_ascii_uppercase();
    info.reads_cd = yes("ID_CDROM");
    info.reads_dvd = yes("ID_CDROM_DVD");
    info.reads_bluray = yes("ID_CDROM_BD");
    // Some optical bridges omit BD capability even when reading a Blu-ray.
    info.reads_known = info.reads_bluray;
    let media =
        if yes("ID_CDROM_MEDIA_BD") || yes("ID_CDROM_MEDIA_BD_R") || yes("ID_CDROM_MEDIA_BD_RE") {
            Media::BluRay
        } else if yes("ID_CDROM_MEDIA_HDDVD")
            || yes("ID_CDROM_MEDIA_HDDVD_R")
            || yes("ID_CDROM_MEDIA_HDDVD_RW")
        {
            Media::HdDvd
        } else if yes("ID_CDROM_MEDIA_DVD")
            || yes("ID_CDROM_MEDIA_DVD_R")
            || yes("ID_CDROM_MEDIA_DVD_RW")
        {
            Media::Dvd
        } else if yes("ID_CDROM_MEDIA_CD") {
            Media::Cd
        } else if dir.is_none() && (yes("ID_CDROM_MEDIA") || sectors > 0) {
            Media::Other(0)
        } else {
            Media::Unknown
        };
    let label = get("ID_FS_LABEL");
    let label = if label.is_empty() {
        dir.and_then(Path::file_name)
            .and_then(|s| s.to_str())
            .unwrap_or_default()
    } else {
        label
    };
    Drive {
        letter: path.into(),
        root: path.into(),
        label: label
            .chars()
            .filter(|c| !c.is_control())
            .take(128)
            .collect(),
        has_disc: dir.is_some(),
        media,
        info,
        media_name: String::new(),
        file_system: get("ID_FS_TYPE").to_ascii_uppercase(),
    }
}

#[cfg(target_os = "linux")]
fn text(path: impl AsRef<Path>, limit: u64) -> String {
    use std::io::Read;
    let mut output = String::new();
    if std::fs::File::open(path)
        .and_then(|f| f.take(limit + 1).read_to_string(&mut output))
        .is_err()
        || output.len() as u64 > limit
    {
        return String::new();
    }
    output.trim().to_owned()
}

#[cfg(target_os = "linux")]
pub fn drives() -> Vec<Drive> {
    let mounts = text("/proc/self/mountinfo", 4 << 20);
    let mut out = vec![];
    let Ok(entries) = std::fs::read_dir("/sys/class/block") else {
        return out;
    };
    for item in entries.flatten() {
        let dev = format!("/dev/{}", item.file_name().to_string_lossy());
        if !optical_name(&dev) {
            continue;
        }
        let sys = item.path();
        let number = text(sys.join("dev"), 32);
        if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit() || b == b':') {
            continue;
        }
        let mounted = mount_point(&mounts, &number);
        let props = text(format!("/run/udev/data/b{number}"), 128 << 10);
        let info = DriveInfo {
            maker: text(sys.join("device/vendor"), 256),
            model: text(sys.join("device/model"), 256),
            firmware: text(sys.join("device/rev"), 128),
            ..Default::default()
        };
        let sectors = text(sys.join("size"), 32).parse().unwrap_or(0);
        out.push(read_drive(&dev, &props, mounted.as_deref(), sectors, info));
    }
    out.sort_by(|a, b| a.letter.cmp(&b.letter));
    out
}

#[cfg(target_os = "linux")]
pub fn matches_device(device: &str, meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    if !optical_name(device) || !meta.file_type().is_block_device() {
        return false;
    }
    let sys = Path::new("/sys/class/block").join(&device[5..]);
    let id = format!("{}:{}", libc::major(meta.rdev()), libc::minor(meta.rdev()));
    id == text(sys.join("dev"), 32) && text(sys.join("device/type"), 32) == "5"
}

#[cfg(target_os = "linux")]
pub fn benchmark_device(device: &str) -> std::io::Result<(std::fs::File, u64, Option<u32>)> {
    use std::io::ErrorKind;
    use std::os::unix::fs::OpenOptionsExt;
    if !optical_name(device) {
        return Err(ErrorKind::InvalidInput.into());
    }
    let sys = Path::new("/sys/class/block").join(&device[5..]);
    let file = std::fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(device)?;
    if !matches_device(device, &file.metadata()?) {
        return Err(ErrorKind::InvalidInput.into());
    }
    let size = text(sys.join("size"), 32)
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(512))
        .ok_or(ErrorKind::InvalidData)?;
    let usb = sys.join("device").canonicalize().ok().and_then(|path| {
        let parent = path
            .ancestors()
            .find(|p| p.join("idVendor").exists() && p.join("idProduct").exists())?;
        text(parent.join("speed"), 32)
            .parse::<u32>()
            .ok()
            .filter(|v| *v > 0)
    });
    Ok((file, size, usb))
}

#[cfg(target_os = "linux")]
pub fn mounted(device: &str) -> Option<PathBuf> {
    if !optical_name(device) {
        return None;
    }
    let number = text(format!("/sys/class/block/{}/dev", &device[5..]), 32);
    mount_point(&text("/proc/self/mountinfo", 4 << 20), &number)
}

#[cfg(target_os = "linux")]
pub fn tray(device: &str, close: bool) -> Result<(), String> {
    use std::os::{
        fd::AsRawFd,
        unix::fs::{FileTypeExt, OpenOptionsExt},
    };
    if !optical_name(device) || !drives().iter().any(|d| d.letter == device) {
        return Err("Choose a connected optical drive.".into());
    }
    if mounted(device).is_some() {
        return Err("Unmount the disc in your file manager before using the tray.".into());
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(device)
        .map_err(|e| format!("Cannot open {device}. {e}"))?;
    let md = file.metadata().map_err(|e| e.to_string())?;
    if !md.file_type().is_block_device() {
        return Err("Expected an optical block device.".into());
    }
    // Linux cdrom.h. Neither tray request takes an output buffer.
    let request = if close { 0x5319 } else { 0x5309 };
    // SAFETY: the validated file stays open through this argument-free ioctl.
    if unsafe { libc::ioctl(file.as_raw_fd(), request, 0) } < 0 {
        return Err(format!(
            "Tray request failed. {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn root_mount_matches_device_and_decodes_escapes() {
        let mounts = r"30 20 11:0 / /media/The\040Film ro - udf /dev/sr0 ro
31 20 11:1 /Extras /media/bind ro - udf /dev/sr1 ro
32 20 11:2 / /media/disc ro - iso9660 /dev/sr2 ro";
        assert_eq!(mount_point(mounts, "11:0"), Some("/media/The Film".into()));
        assert_eq!(mount_point(mounts, "11:1"), None);
        assert_eq!(mount_point(mounts, "11:2"), Some("/media/disc".into()));
        assert_eq!(mount_point(mounts, "11:22"), None);
    }
    #[test]
    fn reject_non_optical_devices() {
        assert!(optical_name("/dev/sr10"));
        for bad in ["/dev/sr", "/dev/sda", "/dev/sr1/../sda", "sr0", "/dev/sr1a"] {
            assert!(!optical_name(bad));
        }
    }
    #[test]
    fn disc_and_empty_drive_are_distinct() {
        let drive = |props, sz| read_drive("/dev/sr0", props, None, sz, DriveInfo::default());
        assert!(!drive("E:ID_CDROM_BD=1", 0).disc_present());
        assert!(drive("", 2048).disc_present());
        let d = drive(
            "E:ID_CDROM_MEDIA_BD=1\nE:ID_FS_LABEL=Film\nE:ID_CDROM_BD=1",
            0,
        );
        assert_eq!(d.media, Media::BluRay);
        assert_eq!(d.label, "Film");
        assert!(d.info.reads_bluray);
    }
}
