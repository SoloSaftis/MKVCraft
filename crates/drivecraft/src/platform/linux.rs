use super::*;
use std::{
    collections::BTreeMap,
    fs,
    os::{
        fd::AsRawFd,
        unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};

fn sys(name: &str) -> io::Result<PathBuf> {
    let leaf = name
        .strip_prefix("/dev/")
        .ok_or_else(|| bad("Expected /dev/srN or /dev/sgN"))?;
    let (prefix, group) = if leaf.starts_with("sr") {
        ("sr", "block")
    } else {
        ("sg", "scsi_generic")
    };
    if !leaf
        .strip_prefix(prefix)
        .is_some_and(|n| !n.is_empty() && n.len() <= 6 && n.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(bad("Invalid optical device selector"));
    }
    Ok(Path::new("/sys/class").join(group).join(leaf))
}
pub(crate) fn list() -> io::Result<Vec<String>> {
    let mut found = BTreeMap::new();
    // Prefer the block node when the same drive has two interfaces.
    for group in ["scsi_generic", "block"] {
        let dir = match fs::read_dir(Path::new("/sys/class").join(group)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            other => other?,
        };
        for item in dir {
            let name = format!("/dev/{}", item?.file_name().to_string_lossy());
            let Ok(path) = sys(&name) else { continue };
            if fs::read_to_string(path.join("device/type")).is_ok_and(|t| t.trim() == "5")
                && Path::new(&name).exists()
                && let Ok(id) = path.join("device").canonicalize()
            {
                found.insert(id, name);
            }
        }
    }
    Ok(found.into_values().collect())
}
// Linux filters vendor-specific reads through sr block nodes. Resolve
// exactly one generic interface for the same SCSI device, never by index.
fn generic_peer(node: &Path) -> io::Result<PathBuf> {
    let device = node.join("device").canonicalize()?;
    let mut entries = fs::read_dir(device.join("scsi_generic"))?;
    let name = entries
        .next()
        .ok_or_else(|| bad("Missing optical SG interface"))??
        .file_name();
    if entries.next().is_some() {
        return Err(bad("Ambiguous optical SG interface"));
    }
    let path = Path::new("/dev").join(name);
    let sg = sys(path.to_str().ok_or_else(|| bad("Invalid SG name"))?)?;
    if sg.join("device").canonicalize()? != device {
        return Err(bad("SG interface differs from selected drive"));
    }
    Ok(path)
}

pub(super) fn open(
    name: &str,
    exclusive: bool,
    vendor_access: bool,
) -> io::Result<(File, Option<File>)> {
    let node = sys(name)?;
    if fs::read_to_string(node.join("device/type"))?.trim() != "5" {
        return Err(bad("Expected an optical device"));
    }
    let identity = node.join("device").canonicalize()?;
    if exclusive {
        let bridge = identity
            .ancestors()
            .find(|p| p.join("idVendor").exists())
            .ok_or_else(|| bad("Experimental USB bridge missing"))?;
        if !name.starts_with("/dev/sr")
            || !vendor_access
            || fs::read_to_string(bridge.join("idVendor"))?.trim() != "152d"
            || fs::read_to_string(bridge.join("idProduct"))?.trim() != "0578"
            || fs::read_to_string(bridge.join("bcdDevice"))?.trim() != "0415"
        {
            return Err(bad("Unverified USB bridge or version."));
        }
    }
    let peer = if vendor_access && name.starts_with("/dev/sr") {
        Some(generic_peer(&node)?)
    } else {
        None
    };
    // Keep the selected block node exclusively claimed for the entire
    // transaction while using the same generic peer as the preview.
    let claim = if exclusive && peer.is_some() {
        Some(open_checked(name, true, true, &identity)?)
    } else {
        None
    };
    let name = peer.as_ref().and_then(|p| p.to_str()).unwrap_or(name);
    Ok((
        open_checked(name, exclusive, vendor_access, &identity)?,
        claim,
    ))
}

fn open_checked(
    name: &str,
    exclusive: bool,
    vendor_access: bool,
    identity: &Path,
) -> io::Result<File> {
    let selected = sys(name)?;
    let flags = libc::O_NOFOLLOW | libc::O_NONBLOCK | if exclusive { libc::O_EXCL } else { 0 };
    let file = File::options()
        .read(true)
        // SG_IO requires a read/write descriptor for vendor-specific reads.
        // Only an executing update can send payloads. Backup and preview
        // retain both independent output checks in Port and Native.
        .write(exclusive || vendor_access)
        .custom_flags(flags)
        .open(name)?;
    let meta = file.metadata()?;
    let id = meta.rdev();
    let expected = format!("{}:{}", libc::major(id), libc::minor(id));
    if !(meta.file_type().is_block_device() || meta.file_type().is_char_device())
        || fs::read_to_string(selected.join("dev"))?.trim() != expected
    {
        return Err(bad("Device node differs from sysfs"));
    }
    if selected.join("device").canonicalize()? != identity {
        return Err(bad("Optical device changed while opening"));
    }
    if exclusive {
        file.try_lock()
            .map_err(|_| io::Error::other("Drive already in use"))?;
    }
    Ok(file)
}

// Linux sg_io_hdr_t, v3 ABI (include/scsi/sg.h).
#[repr(C)]
#[derive(Default)]
struct Header {
    interface: i32,
    direction: i32,
    cmd_len: u8,
    sense_max: u8,
    iov_count: u16,
    len: u32,
    data: *mut u8,
    cmd: *mut u8,
    sense: *mut u8,
    timeout: u32,
    flags: u32,
    pack: i32,
    user: *mut libc::c_void,
    status: u8,
    masked: u8,
    message: u8,
    sense_len: u8,
    host: u16,
    driver: u16,
    residual: i32,
    duration: u32,
    info: u32,
}
const _: () = assert!(
    size_of::<Header>()
        == if cfg!(target_pointer_width = "64") {
            88
        } else {
            64
        }
);

pub(super) fn issue(
    file: &File,
    cmd: &[u8],
    buf: &mut Buffer,
    n: usize,
    dir: Direction,
    sense: &mut [u8; 64],
) -> io::Result<usize> {
    let mut cdb = [0u8; 16];
    cdb[..cmd.len()].copy_from_slice(cmd);
    let mut header = Header {
        interface: b'S' as i32,
        direction: match dir {
            Direction::None => -1,
            Direction::Write => -2,
            Direction::Read => -3,
        },
        cmd_len: cmd.len() as u8,
        sense_max: sense.len() as u8,
        len: n as u32,
        data: buf.0.as_mut_ptr(),
        cmd: cdb.as_mut_ptr(),
        sense: sense.as_mut_ptr(),
        timeout: 120000,
        ..Default::default()
    };
    // SAFETY: SG_IO is synchronous and every pointer references a live, writable
    // buffer whose capacity covers the supplied length. Never retry a transfer.
    if unsafe { libc::ioctl(file.as_raw_fd(), 0x2285, &mut header) } < 0 {
        return Err(io::Error::last_os_error());
    }
    if header.status != 0 || header.host != 0 || header.driver != 0 || header.info & 1 != 0 {
        return Err(io::Error::other(format!(
            "SCSI failure (status {}, host {}, driver {})",
            header.status, header.host, header.driver
        )));
    }
    n.checked_sub(header.residual as usize)
        .ok_or_else(|| bad("Invalid transfer residual"))
}
