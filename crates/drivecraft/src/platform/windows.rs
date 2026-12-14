use super::*;
use std::{
    mem::{offset_of, size_of},
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    ptr,
};
use windows_sys::Win32::{
    Storage::{
        FileSystem::{GetDriveTypeW, GetLogicalDrives, QueryDosDeviceW},
        IscsiDisc::*,
    },
    System::IO::DeviceIoControl,
};

fn target(name: &str) -> Option<String> {
    let name: Vec<_> = name.encode_utf16().chain([0]).collect();
    let mut dst = [0u16; 512];
    // SAFETY: the input terminates with NUL and the output count is in UTF-16 units.
    if unsafe { QueryDosDeviceW(name.as_ptr(), dst.as_mut_ptr(), dst.len() as u32) } == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(
        &dst[..dst.iter().position(|&u| u == 0)?],
    ))
}
fn letter(name: &str) -> bool {
    let b = name.as_bytes();
    if b.len() != 2 || !b[0].is_ascii_alphabetic() || b[1] != b':' {
        return false;
    }
    let root = [b[0] as u16, 58, 92, 0];
    // SAFETY: root is a NUL-terminated drive root.
    unsafe { GetDriveTypeW(root.as_ptr()) == 5 }
}
pub(crate) fn list() -> io::Result<Vec<String>> {
    // SAFETY: no arguments and no pointers.
    let mask = unsafe { GetLogicalDrives() };
    if mask == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut found = std::collections::BTreeMap::new();
    for i in 0..26 {
        let s = format!("{}:", (b'A' + i) as char);
        if mask & (1 << i) != 0
            && letter(&s)
            && let Some(path) = target(&s)
        {
            found.insert(path.to_ascii_lowercase(), s);
        }
    }
    for i in 0..256 {
        let name = format!("CdRom{i}");
        if let Some(path) = target(&name) {
            found
                .entry(path.to_ascii_lowercase())
                .or_insert_with(|| format!(r"\\.\{name}"));
        }
    }
    Ok(found.into_values().collect())
}
pub(super) fn open(name: &str, exclusive: bool) -> io::Result<File> {
    let dev = name.strip_prefix(r"\\.\").unwrap_or(name);
    let cd = dev.to_ascii_lowercase();
    let numeric = cd
        .strip_prefix("cdrom")
        .is_some_and(|n| n.parse::<u8>().is_ok_and(|v| v.to_string() == n));
    if !(letter(dev) || numeric)
        || !target(dev).is_some_and(|p| p.to_ascii_lowercase().starts_with(r"\device\cdrom"))
    {
        return Err(bad("Select an optical drive letter or CdRom ID"));
    }
    File::options()
        .read(true)
        .write(true)
        .share_mode(if exclusive { 0 } else { 3 })
        .open(format!(r"\\.\{dev}"))
}

#[repr(C)]
struct Packet {
    header: SCSI_PASS_THROUGH_DIRECT,
    sense: [u8; 64],
}
pub(super) fn issue(
    file: &File,
    cmd: &[u8],
    buf: &mut Buffer,
    n: usize,
    dir: Direction,
    sense: &mut [u8; 64],
) -> io::Result<usize> {
    let mut packet = Packet {
        header: SCSI_PASS_THROUGH_DIRECT {
            Length: size_of::<SCSI_PASS_THROUGH_DIRECT>() as u16,
            CdbLength: cmd.len() as u8,
            SenseInfoLength: 64,
            DataIn: match dir {
                Direction::None => SCSI_IOCTL_DATA_UNSPECIFIED,
                Direction::Read => SCSI_IOCTL_DATA_IN,
                Direction::Write => SCSI_IOCTL_DATA_OUT,
            } as u8,
            DataTransferLength: n as u32,
            TimeOutValue: 120,
            DataBuffer: if n == 0 {
                ptr::null_mut()
            } else {
                buf.0.as_mut_ptr().cast()
            },
            SenseInfoOffset: offset_of!(Packet, sense) as u32,
            ..Default::default()
        },
        sense: [0; 64],
    };
    packet.header.Cdb[..cmd.len()].copy_from_slice(cmd);
    let mut returned = 0;
    let ptr = ptr::from_mut(&mut packet).cast();
    let len = size_of::<Packet>() as u32;
    // SAFETY: synchronous IOCTL. The packet, sense area and page-aligned
    // transfer buffer remain live and exclusively borrowed through return.
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            IOCTL_SCSI_PASS_THROUGH_DIRECT,
            ptr,
            len,
            ptr,
            len,
            &mut returned,
            ptr::null_mut(),
        )
    };
    *sense = packet.sense;
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    if returned < packet.header.Length as u32 || packet.header.ScsiStatus != 0 {
        return Err(io::Error::other(format!(
            "Drive command failed (status {})",
            packet.header.ScsiStatus
        )));
    }
    Ok(packet.header.DataTransferLength as usize)
}
