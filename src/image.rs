//! One way to read either a disc image file or a disc drive directly.
//!
//! A drive opened directly (`\\.\D:`) only accepts reads that start and end on whole sectors,
//! so those go through a small sector-aligned buffer here. An image file is read as it is.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

const SECTOR: u64 = 2048;
/// How much is fetched at once when a small read has to be served from the buffer.
const CHUNK: usize = 64 * 1024;

pub struct Image {
    file: File,
    /// Set when this is a drive opened directly.
    raw: Option<Raw>,
}

struct Raw {
    len: u64,
    pos: u64,
    /// Where the underlying handle stands, when known.
    file_pos: Option<u64>,
    buf: Vec<u8>,
    buf_start: u64,
    buf_len: usize,
}

/// Whether a path names a drive itself (`\\.\D:`) instead of a file or folder.
pub fn is_device_path(path: &Path) -> bool {
    #[cfg(target_os = "linux")]
    if path.to_str().is_some_and(crate::linux_drive::optical_name) {
        return true;
    }
    path.to_string_lossy().starts_with(r"\\.\")
}

impl Image {
    pub fn open(path: &Path) -> io::Result<Image> {
        #[cfg(target_os = "macos")]
        if crate::mac_drive::source_id(path).is_some() {
            let item = crate::mac_drive::current(path).map_err(io::Error::other)?;
            let (file, len, _) = crate::mac_native::open(&item)?;
            return Ok(Self::raw(file, len));
        }
        #[cfg(target_os = "macos")]
        let file = {
            use std::os::unix::fs::OpenOptionsExt;
            if !path.symlink_metadata()?.is_file() {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            let file = File::options()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(path)?;
            if !file.metadata()?.is_file() {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            file
        };
        #[cfg(not(target_os = "macos"))]
        let file = File::open(path)?;
        if !is_device_path(path) {
            return Ok(Image { file, raw: None });
        }
        let len = device_length(&file).unwrap_or(0);
        Ok(Self::raw(file, len))
    }
    fn raw(file: File, len: u64) -> Self {
        Image {
            file,
            raw: Some(Raw {
                len,
                pos: 0,
                file_pos: None,
                buf: vec![0; CHUNK],
                buf_start: 0,
                buf_len: 0,
            }),
        }
    }

    /// Size in bytes; 0 when it cannot be told (some drives do not say).
    pub fn len(&self) -> u64 {
        match &self.raw {
            Some(r) => r.len,
            None => self.file.metadata().map(|m| m.len()).unwrap_or(0),
        }
    }
}

/// Reads whole sectors at a sector-aligned place of the drive.
fn read_aligned(
    file: &mut File,
    file_pos: &mut Option<u64>,
    at: u64,
    out: &mut [u8],
) -> io::Result<usize> {
    debug_assert!(at.is_multiple_of(SECTOR) && (out.len() as u64).is_multiple_of(SECTOR));
    if *file_pos != Some(at) {
        *file_pos = None;
        file.seek(SeekFrom::Start(at))?;
    }
    let mut done = 0;
    while done < out.len() {
        match file.read(&mut out[done..]) {
            Ok(0) => break,
            Ok(n) => done += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                *file_pos = None;
                // What was read before the failure is still good; report the failure next time.
                if done >= SECTOR as usize {
                    break;
                }
                return Err(e);
            }
        }
    }
    // Only whole sectors count.
    let whole = done - done % SECTOR as usize;
    *file_pos = if whole == done {
        Some(at + done as u64)
    } else {
        None
    };
    Ok(whole)
}

impl Read for Image {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let Some(r) = self.raw.as_mut() else {
            return self.file.read(out);
        };
        if out.is_empty() || (r.len > 0 && r.pos >= r.len) {
            return Ok(0);
        }
        // Served from the buffer when the place is in it.
        if r.pos >= r.buf_start && r.pos < r.buf_start + r.buf_len as u64 {
            let from = (r.pos - r.buf_start) as usize;
            let n = out.len().min(r.buf_len - from);
            out[..n].copy_from_slice(&r.buf[from..from + n]);
            r.pos += n as u64;
            return Ok(n);
        }
        // A large read that starts on a sector goes straight into the caller's memory.
        if r.pos % SECTOR == 0 && out.len() >= CHUNK {
            let mut want = out.len() - out.len() % SECTOR as usize;
            if r.len > 0 {
                want = want.min(((r.len - r.pos) / SECTOR * SECTOR) as usize);
            }
            if want > 0 {
                let n = read_aligned(&mut self.file, &mut r.file_pos, r.pos, &mut out[..want])?;
                r.pos += n as u64;
                return Ok(n);
            }
        }
        // Anything else: fill the buffer from the sector the place is in, then copy.
        let start = r.pos - r.pos % SECTOR;
        let mut want = CHUNK;
        if r.len > 0 {
            want = want.min((r.len - start).div_ceil(SECTOR) as usize * SECTOR as usize);
        }
        r.buf_len = 0;
        let n = read_aligned(&mut self.file, &mut r.file_pos, start, &mut r.buf[..want])?;
        r.buf_start = start;
        r.buf_len = n;
        let from = (r.pos - start) as usize;
        if from >= n {
            return Ok(0);
        }
        let n = out.len().min(n - from);
        out[..n].copy_from_slice(&r.buf[from..from + n]);
        r.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Image {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let Some(r) = self.raw.as_mut() else {
            return self.file.seek(to);
        };
        let target = match to {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::Current(d) => r.pos.checked_add_signed(d),
            SeekFrom::End(d) => r.len.checked_add_signed(d),
        };
        match target {
            Some(p) => {
                r.pos = p;
                Ok(p)
            }
            None => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before the start",
            )),
        }
    }
}

/// The size of a drive's disc, as Windows reports it.
fn device_length(file: &File) -> Option<u64> {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        #[link(name = "kernel32")]
        extern "system" {
            fn DeviceIoControl(
                handle: isize,
                code: u32,
                input: *mut core::ffi::c_void,
                input_len: u32,
                output: *mut core::ffi::c_void,
                output_len: u32,
                returned: *mut u32,
                overlapped: *mut core::ffi::c_void,
            ) -> i32;
        }
        let handle = file.as_raw_handle() as isize;

        // First try the disk length control. Many optical drives do not answer it.
        const IOCTL_DISK_GET_LENGTH_INFO: u32 = 0x0007_405C;
        let mut len = 0i64;
        let mut returned = 0u32;
        // SAFETY: the handle belongs to `file`, which outlives the call; the output buffer is
        // one i64, exactly what this control code writes.
        let ok = unsafe {
            DeviceIoControl(
                handle,
                IOCTL_DISK_GET_LENGTH_INFO,
                std::ptr::null_mut(),
                0,
                (&mut len as *mut i64).cast(),
                8,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        if ok != 0 && len > 0 {
            return Some(len as u64);
        }

        // Fall back to the storage read-capacity control, which optical drives do answer.
        // STORAGE_READ_CAPACITY: Version(4) Size(4) BlockLength(4) pad(4) NumberOfBlocks(8)
        // DiskLength(8) — total size in bytes sits at offset 24.
        const IOCTL_STORAGE_READ_CAPACITY: u32 = 0x002D_5140;
        let mut cap = [0u8; 32];
        let cap_len = cap.len() as u32;
        cap[0..4].copy_from_slice(&cap_len.to_le_bytes()); // Version
        cap[4..8].copy_from_slice(&cap_len.to_le_bytes()); // Size
        returned = 0;
        let cap_ptr = cap.as_mut_ptr().cast();
        // SAFETY: `cap` is a 32-byte buffer matching STORAGE_READ_CAPACITY; the handle outlives
        // the call.
        let ok = unsafe {
            DeviceIoControl(
                handle,
                IOCTL_STORAGE_READ_CAPACITY,
                cap_ptr,
                cap_len,
                cap_ptr,
                cap_len,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        if ok != 0 && returned >= 32 {
            let disk_length = u64::from_le_bytes(cap[24..32].try_into().unwrap());
            if disk_length > 0 {
                return Some(disk_length);
            }
        }
        None
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let mut length = 0u64;
        // SAFETY: BLKGETSIZE64 writes one u64 to the supplied aligned location.
        let result = unsafe { libc::ioctl(file.as_raw_fd(), 0x80081272, &mut length) };
        (result == 0 && length != 0).then_some(length)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = file;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_paths_are_told_from_files() {
        assert!(is_device_path(Path::new(r"\\.\D:")));
        assert!(!is_device_path(Path::new(r"D:\")));
        assert!(!is_device_path(Path::new(r"C:\discs\film.iso")));
    }

    #[test]
    fn simulated_optical_reads_span_sector_and_buffer_boundaries() {
        use std::io::Write;
        let mut file = tempfile::tempfile().unwrap();
        let bytes = (0..(CHUNK * 3))
            .map(|i| (i % 251) as u8)
            .collect::<Vec<_>>();
        file.write_all(&bytes).unwrap();
        let mut image = Image::raw(file, bytes.len() as u64);
        for (at, count) in [
            (2047, 8),
            (CHUNK - 1, 4000),
            (CHUNK, CHUNK * 2),
            (11, 100),
            (bytes.len() - 3, 3),
        ] {
            image.seek(SeekFrom::Start(at as u64)).unwrap();
            let mut buf = vec![0; count];
            image.read_exact(&mut buf).unwrap();
            assert_eq!(buf, bytes[at..at + count]);
        }
        assert_eq!(image.read(&mut [0]).unwrap(), 0);
    }
    #[test]
    fn an_image_file_reads_as_it_is() {
        let path =
            std::env::temp_dir().join(format!("disc2mkv_image_test_{}.bin", std::process::id()));
        let data: Vec<u8> = (0..10_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &data).unwrap();
        let mut img = Image::open(&path).unwrap();
        assert_eq!(img.len(), 10_000);
        let mut part = [0u8; 100];
        img.seek(SeekFrom::Start(5_000)).unwrap();
        img.read_exact(&mut part).unwrap();
        assert_eq!(&part[..], &data[5_000..5_100]);
        drop(img);
        let _ = std::fs::remove_file(&path);
    }
}
