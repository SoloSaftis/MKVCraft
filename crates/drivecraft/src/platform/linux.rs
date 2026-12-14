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
pub(super) fn open(name: &str, exclusive: bool) -> io::Result<File> {
    let node = sys(name)?;
    if fs::read_to_string(node.join("device/type"))?.trim() != "5" {
        return Err(bad("Expected an optical device"));
    }
    let flags = libc::O_NOFOLLOW | libc::O_NONBLOCK | if exclusive { libc::O_EXCL } else { 0 };
    let file = File::options()
        .read(true)
        .write(exclusive)
        .custom_flags(flags)
        .open(name)?;
    let meta = file.metadata()?;
    let id = meta.rdev();
    let expected = format!("{}:{}", libc::major(id), libc::minor(id));
    if !(meta.file_type().is_block_device() || meta.file_type().is_char_device())
        || fs::read_to_string(node.join("dev"))?.trim() != expected
    {
        return Err(bad("Device node differs from sysfs"));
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
