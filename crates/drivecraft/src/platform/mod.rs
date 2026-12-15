//! Host device access. No shell commands and no arbitrary device paths.
use crate::bad;
use std::{fs::File, io};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as os;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as os;

#[cfg(not(any(target_os = "linux", windows)))]
mod os {
    use super::*;
    fn unavailable() -> io::Error {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "Native drives require Linux or Windows",
        )
    }
    pub fn list() -> io::Result<Vec<String>> {
        Err(unavailable())
    }
    pub fn open(_: &str, _: bool) -> io::Result<File> {
        Err(unavailable())
    }
    pub fn issue(
        _: &File,
        _: &[u8],
        _: &mut Buffer,
        _: usize,
        _: Direction,
        _: &mut [u8; 64],
    ) -> io::Result<usize> {
        Err(unavailable())
    }
}

pub(crate) use os::list;
const LIMIT: usize = 128 * 1024;
#[repr(align(4096))]
pub(super) struct Buffer([u8; LIMIT]);
#[derive(Copy, Clone)]
pub(super) enum Direction {
    None,
    Read,
    Write,
}
pub(crate) enum Data<'a> {
    None,
    In(&'a mut [u8]),
    Out(&'a [u8]),
}
pub(crate) trait Bus {
    fn send(&self, cmd: &[u8], data: Data<'_>, sense: &mut [u8; 64]) -> io::Result<usize>;
}

pub struct Native {
    file: File,
    #[cfg(target_os = "linux")]
    _block_claim: Option<File>,
    scratch: std::cell::RefCell<Box<Buffer>>,
    exclusive: bool,
}
impl Native {
    pub fn open(name: &str, op: &crate::device::Operation) -> io::Result<Self> {
        let exclusive = op.writes();
        #[cfg(target_os = "linux")]
        let (file, claim) = os::open(
            name,
            exclusive,
            matches!(
                op,
                crate::device::Operation::Capture {
                    kind: crate::device::Capture::Backup,
                    ..
                } | crate::device::Operation::Update { .. }
            ),
        )?;
        #[cfg(not(target_os = "linux"))]
        let file = os::open(name, exclusive)?;
        Ok(Self {
            file,
            #[cfg(target_os = "linux")]
            _block_claim: claim,
            scratch: std::cell::RefCell::new(Box::new(Buffer([0; LIMIT]))),
            exclusive,
        })
    }
}
impl Bus for Native {
    fn send(&self, cmd: &[u8], data: Data<'_>, sense: &mut [u8; 64]) -> io::Result<usize> {
        if !(1..=16).contains(&cmd.len()) {
            return Err(bad("Invalid command length"));
        }
        let (dir, n) = match &data {
            Data::None => (Direction::None, 0),
            Data::In(b) => (Direction::Read, b.len()),
            Data::Out(b) if self.exclusive => (Direction::Write, b.len()),
            _ => return Err(bad("Read-only session rejected a write")),
        };
        let mut buffer = self
            .scratch
            .try_borrow_mut()
            .map_err(|_| bad("Device busy"))?;
        let bytes = buffer
            .0
            .get_mut(..n)
            .ok_or_else(|| bad("Transfer too large"))?;
        if let Data::Out(src) = &data {
            bytes.copy_from_slice(src)
        } else {
            bytes.fill(0)
        }
        sense.fill(0);
        let actual = os::issue(&self.file, cmd, &mut buffer, n, dir, sense)?;
        if actual > n || matches!(dir, Direction::Write) && actual != n {
            return Err(bad("Incomplete or invalid device transfer"));
        }
        if let Data::In(dst) = data {
            dst[..actual].copy_from_slice(&buffer.0[..actual])
        }
        Ok(actual)
    }
}
