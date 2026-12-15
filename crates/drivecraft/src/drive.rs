//! Adapters for the protocol libraries. Every stage shares the same open device.
use crate::{
    bad,
    platform::{Bus, Data},
};
use mediatek_optical as mt;
use pioneer_optical as pi;
use std::{
    io::{self, Write},
    time::{Duration, Instant},
};

pub(crate) fn error(e: impl std::fmt::Display) -> io::Error {
    bad(&e.to_string())
}

pub(crate) struct Port<'a> {
    pub bus: &'a dyn Bus,
    write: bool,
    sense: Option<(u8, u8, u8)>,
}
impl<'a> Port<'a> {
    pub fn read(bus: &'a dyn Bus) -> Self {
        Self {
            bus,
            write: false,
            sense: None,
        }
    }
    fn send(&mut self, cmd: &[u8], data: Data<'_>) -> io::Result<usize> {
        self.sense = None;
        if !self.write && matches!(data, Data::Out(_)) {
            return Err(bad("Device write blocked before execution"));
        }
        let mut sense = [0; 64];
        let result = self.bus.send(cmd, data, &mut sense);
        if result.is_err() {
            self.sense = decode_sense(&sense);
        }
        result
    }
    pub fn receive(&mut self, cmd: &[u8], buf: &mut [u8]) -> io::Result<usize> {
        self.send(cmd, Data::In(buf))
    }
    pub fn inquiry(&mut self) -> io::Result<[u8; 36]> {
        let mut data = [0; 36];
        if self.receive(&mt::cdb::inquiry(36), &mut data)? != 36
            || data[0] & 0x1f != 5
            || data[0] & 0xe0 != 0
        {
            return Err(bad("Device did not identify as an optical drive"));
        }
        Ok(data)
    }
    pub fn detect(&mut self) -> io::Result<Identity> {
        let inquiry = self.inquiry()?;
        let pioneer = pi::drive::identify_protocol(self).ok();
        let mtk = mt::drive::identify(self)
            .ok()
            .filter(|id| id.chip().is_some());
        match (pioneer, mtk) {
            (Some(_), Some(_)) => Err(bad("Drive returned conflicting vendor identities")),
            (Some(id), None) if id.inquiry_bytes() == &inquiry => Ok(Identity::Pioneer(id)),
            (None, Some(id)) if id.inquiry_bytes() == &inquiry => {
                Ok(Identity::MediaTek(Box::new(id)))
            }
            (None, None) => Err(bad("No supported drive protocol could be verified")),
            _ => Err(bad("Drive identity changed during identification")),
        }
    }

    pub(crate) fn tray(&mut self, force: bool) -> io::Result<()> {
        let mut status = [0; 8];
        let n = self.receive(&[0x4a, 1, 0, 0, 0x10, 0, 0, 0, 8, 0], &mut status)?;
        if n != 8 || status[2] & 0x87 != 4 || u16::from_be_bytes([status[0], status[1]]) < 6 {
            return Err(bad(
                "Cannot verify tray state. Close the empty tray and retry.",
            ));
        }
        if status[5] & 1 != 0 {
            return Err(bad("Close the drive tray first"));
        }
        if !force && status[5] & 2 != 0 {
            return Err(bad("Remove the disc first"));
        }
        Ok(())
    }
}

fn decode_sense(s: &[u8; 64]) -> Option<(u8, u8, u8)> {
    match s[0] & 0x7f {
        0x70 | 0x71 if s[7] >= 6 => Some((s[2] & 15, s[12], s[13])),
        0x72 | 0x73 => Some((s[1] & 15, s[2], s[3])),
        _ => None,
    }
}
macro_rules! transport {
    ($vendor:ident) => {
        impl $vendor::drive::Transport for Port<'_> {
            type Error = io::Error;
            fn sense(&self) -> Option<(u8, u8, u8)> {
                self.sense
            }
            fn exec(&mut self, cdb: &[u8], phase: $vendor::drive::Data<'_>) -> io::Result<usize> {
                use $vendor::drive::Data as Phase;
                self.send(
                    cdb,
                    match phase {
                        Phase::None => Data::None,
                        Phase::In(d) => Data::In(d),
                        Phase::Out(d) => Data::Out(d),
                    },
                )
            }
        }
    };
}
transport!(mt);
transport!(pi);

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Identity {
    Pioneer(pi::Identity),
    MediaTek(Box<mt::Identity>),
}
impl Identity {
    pub fn label(&self) -> String {
        match self {
            Self::Pioneer(id) => format!(
                "Pioneer {} {} ({})",
                id.product(),
                id.revision(),
                id.platform()
            ),
            Self::MediaTek(id) => format!(
                "MediaTek {} {} ({})",
                id.product(),
                id.revision(),
                id.banner()
            ),
        }
    }
}

pub(crate) struct Runtime<'a> {
    start: Instant,
    bus: &'a dyn Bus,
    pub log: &'a mut dyn Write,
    force: bool,
}
impl<'a> Runtime<'a> {
    pub fn new(bus: &'a dyn Bus, log: &'a mut dyn Write, force: bool) -> Self {
        Self {
            start: Instant::now(),
            bus,
            log,
            force,
        }
    }
    /// This is the only constructor of a write-capable adapter. Called only
    /// after successful preparation, explicit consent and the backup policy.
    pub fn authorize(&mut self, expected: &Identity) -> io::Result<Port<'a>> {
        let mut port = Port::read(self.bus);
        if &port.detect()? != expected {
            return Err(bad("Drive changed since preparation"));
        }
        port.tray(self.force)?;
        writeln!(
            self.log,
            "Writing firmware. Keep power and the drive connected."
        )?;
        self.log.flush()?;
        port.write = true;
        Ok(port)
    }
}
impl pi::drive::UpdateRuntime for Runtime<'_> {
    fn operation_progress(&mut self, p: pi::Progress) {
        crate::progress::bytes(p);
    }
    fn elapsed(&self) -> Duration {
        self.start.elapsed()
    }
    fn sleep(&mut self, d: Duration) {
        std::thread::sleep(d)
    }
    fn progress(&mut self, role: pi::Role, n: usize, total: usize) {
        let _ = writeln!(self.log, "{role:?}: {n}/{total}");
    }
}
impl pi::drive::ExecutionRuntime<io::Error> for Runtime<'_> {
    fn check_stage(&mut self, _: pi::drive::FlashStage) -> io::Result<()> {
        Port::read(self.bus).tray(self.force)
    }
}
impl mt::drive::ExecutionRuntime<io::Error> for Runtime<'_> {
    fn elapsed(&self) -> Duration {
        self.start.elapsed()
    }
    fn sleep(&mut self, d: Duration) {
        std::thread::sleep(d)
    }
    fn progress(&mut self, n: usize, total: usize) {
        crate::progress::bytes(pi::Progress::bytes(
            pi::Phase::Writing,
            pi::Component::Firmware,
            n,
            total,
        ));
        let _ = writeln!(self.log, "MediaTek: {n}/{total}");
    }
    fn recovery_entry_failed(&mut self, e: &mt::drive::Error<io::Error>) {
        let _ = writeln!(self.log, "Recovery entry warning: {e}");
    }
    fn commit_failed(&mut self, e: &mt::drive::Error<io::Error>) {
        let _ = writeln!(self.log, "Commit response: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Tray(u8, usize);
    impl Bus for Tray {
        fn send(&self, cmd: &[u8], d: Data<'_>, _: &mut [u8; 64]) -> io::Result<usize> {
            assert_eq!(cmd[0], 0x4a);
            if let Data::In(b) = d {
                b.copy_from_slice(&[0, 6, 4, 0x10, 0, self.0, 0, 0]);
            }
            Ok(self.1)
        }
    }
    #[test]
    fn tray_must_be_closed_and_status_complete() {
        assert!(Port::read(&Tray(0, 8)).tray(false).is_ok());
        assert!(Port::read(&Tray(1, 8)).tray(true).is_err());
        assert!(Port::read(&Tray(2, 8)).tray(false).is_err());
        assert!(Port::read(&Tray(0, 6)).tray(true).is_err());
    }
    #[test]
    fn read_port_never_sends_payload() {
        let mut p = Port::read(&Tray(0, 8));
        assert!(p.send(&[0], Data::Out(&[1])).is_err());
    }
    #[test]
    fn sense_formats() {
        let mut b = [0; 64];
        b[0] = 0xf0;
        b[2] = 2;
        b[7] = 6;
        b[12] = 58;
        assert_eq!(decode_sense(&b), Some((2, 58, 0)));
        b[..4].copy_from_slice(&[0x72, 5, 32, 1]);
        assert_eq!(decode_sense(&b), Some((5, 32, 1)));
    }
}
