//! No native device handles are opened by these tests.
use super::{
    drive::Port,
    platform::{Bus, Data},
    vendor::Payload,
    *,
};
use mediatek_optical::{cdb, envelope as me};
use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
};
mod lifecycle;
mod pioneer;

impl<T: Bus> Bus for &T {
    fn send(&self, c: &[u8], data: Data<'_>, sense: &mut [u8; 64]) -> io::Result<usize> {
        T::send(*self, c, data, sense)
    }
}

#[test]
fn invalid_firmware_is_refused_before_opening_a_drive() {
    let input = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    for kind in [
        Update::Flash {
            backup: None,
            no_backup: false,
            force_empty_tray: false,
        },
        Update::Recover {
            member: None,
            bypass_family_check: false,
        },
    ] {
        let op = Operation::Update {
            kind,
            input: input.clone(),
            device: None,
            current: Current::Automatic,
            mode: Mode::ExecuteRiskAcknowledged,
        };
        let failure = Backend::new()
            .on_drive::<MemoryDrive>(
                || panic!("attempted device access"),
                &op,
                &mut io::sink(),
                &mut io::sink(),
            )
            .unwrap_err();
        assert_eq!(failure.kind(), io::ErrorKind::InvalidData);
    }
}

#[derive(Default, PartialEq, Eq, Clone, Copy)]
enum Fault {
    #[default]
    None,
    Interrupt,
    Corrupt,
    ShortRead,
    FailedPrepare,
}

#[derive(Default)]
struct MemoryDrive {
    image: RefCell<Vec<u8>>,
    tray: Cell<u8>,
    transfers: Cell<usize>,
    pending: RefCell<Option<Vec<u8>>>,
    commits: RefCell<Vec<String>>,
    fault: Cell<Fault>,
    probes: Cell<usize>,
}
impl MemoryDrive {
    fn new(image: &[u8]) -> Self {
        Self {
            image: RefCell::new(image.to_vec()),
            ..Self::default()
        }
    }
    fn write(&self, c: &[u8], data: &[u8]) -> io::Result<usize> {
        let mut pending = self.pending.borrow_mut();
        if data.is_empty() && c == cdb::finish() {
            let wire = pending.take().expect("commit without preparation");
            assert_eq!(wire.len(), IMAGE_SIZE);
            // Reconstruct from the actual transmitted bytes. No target or
            // expected revision is available to the simulated drive.
            let decoded = me::Envelope::load(&wire).expect("invalid wire image");
            self.commits.borrow_mut().push(hash(decoded.image()));
            self.image.replace(decoded.image().to_vec());
            return Ok(0);
        }
        if data.is_empty() {
            use cdb::Prepare::*;
            assert!(
                [
                    ModeOne,
                    ModeSix67,
                    ModeOnePreserveBoot,
                    ModeSix67PreserveBoot
                ]
                .iter()
                .any(|mode| mode.command() == c)
            );
            assert!(pending.is_none());
            if self.fault.get() == Fault::FailedPrepare {
                return Err(bad("Simulated entry failure"));
            }
            *pending = Some(Vec::with_capacity(IMAGE_SIZE));
            return Ok(0);
        }
        self.transfers.set(self.transfers.get() + 1);
        let stream = pending.as_mut().ok_or_else(|| bad("Data before prepare"))?;
        assert_eq!(
            c,
            cdb::transfer(stream.len() as u32, data.len().try_into().unwrap())
        );
        assert!(stream.len() + data.len() <= IMAGE_SIZE);
        if self.fault.get() == Fault::Interrupt {
            return Err(bad("Simulated transfer interruption"));
        }
        stream.extend_from_slice(data);
        Ok(data.len())
    }
}
impl Bus for MemoryDrive {
    fn send(&self, c: &[u8], data: Data<'_>, _: &mut [u8; 64]) -> io::Result<usize> {
        let b = match data {
            Data::None => {
                assert_eq!(c, cdb::test_unit_ready());
                return Ok(0);
            }
            Data::Out(bytes) => return self.write(c, bytes),
            Data::In(b) => b,
        };
        let image = self.image.borrow();
        if c == cdb::request_sense() {
            b.fill(0);
            b[0] = 0x70;
            b[7] = 10;
            return Ok(b.len());
        }
        if c == cdb::probe() {
            self.probes.set(self.probes.get() + 1);
            b.copy_from_slice(&image[0x1ec000..0x1ec000 + b.len()]);
            return Ok(b.len());
        }
        if c[0] == 0x12 && b.len() >= 36 {
            b[0] = 5;
            b[4] = 31;
            b[8..36].copy_from_slice(&me::DESCRIPTOR.of(&image).unwrap()[..28]);
            return Ok(36);
        }
        if c[0] == 0x4a {
            b.copy_from_slice(&[0, 6, 4, 16, 0, self.tray.get(), 0, 0]);
            return Ok(8);
        }
        if c.len() == 10 {
            let off = u32::from_be_bytes([0, c[3], c[4], c[5]]);
            if c == cdb::read_memory(off, b.len() as u32) {
                let start = off as usize;
                b.copy_from_slice(
                    image
                        .get(start..start + b.len())
                        .ok_or_else(|| bad("Outside image"))?,
                );
                if start < 1024 {
                    let len = b.len().min(1024 - start);
                    b[..len].copy_from_slice(&image[0x10000 + start..0x10000 + start + len]);
                }
                if !self.commits.borrow().is_empty() && (start..start + b.len()).contains(&0x40000)
                {
                    match self.fault.get() {
                        Fault::Corrupt => b[0x40000 - start] ^= 1,
                        Fault::ShortRead => return Ok(b.len() - 1),
                        _ => (),
                    }
                }
                return Ok(b.len());
            }
        }
        Err(bad("Unrecognized simulated command"))
    }
}

#[test]
fn backup_does_not_replace_an_existing_file() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("backup");
    capture::save(&file, b"first").unwrap();
    assert!(capture::save(&file, b"second").is_err());
    assert_eq!(std::fs::read(file).unwrap(), b"first");
    assert_eq!(folder.path().read_dir().unwrap().count(), 1);
}

fn fixture(key: &str) -> Firmware {
    Firmware::open(std::env::var_os(key).unwrap()).unwrap()
}

#[test]
#[ignore = "needs a local MTK_SINGLE image"]
fn mirrored_backup_preview_tray_and_write_failure() {
    let fw = fixture("MTK_SINGLE");
    let Payload::Mtk { image, .. } = fw.decode().unwrap() else {
        panic!()
    };
    let bus = MemoryDrive::new(image.image());
    bus.fault.set(Fault::Interrupt);
    let mut port = Port::read(&bus);
    let id = port.detect().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("before.bin");
    let mut run = |execute| {
        update::Session {
            trial: false,
            port: &mut port,
            id: &id,
            kind: &Update::Flash {
                backup: Some(path.clone()),
                no_backup: false,
                force_empty_tray: false,
            },
            execute,
            read_current: false,
            library: None,
            out: &mut io::sink(),
            log: &mut io::sink(),
        }
        .apply(fw.decode()?, Some(fw.decode()?))
    };
    run(false).unwrap();
    assert!(!path.exists());
    assert_eq!(bus.transfers.get(), 0);
    bus.tray.set(2);
    assert!(
        run(false)
            .unwrap_err()
            .to_string()
            .contains("Remove the disc")
    );
    assert!(!path.exists());
    let failed = run(true).unwrap_err();
    assert!(failed.to_string().contains("Remove the disc"), "{failed}");
    assert_eq!(bus.transfers.get(), 0);
    assert_eq!(std::fs::read(&path).unwrap(), image.image());
    bus.tray.set(0);
    assert!(
        run(true)
            .unwrap_err()
            .to_string()
            .contains("already exists")
    );
    std::fs::rename(&path, dir.path().join("previous")).unwrap();
    let failed = run(true).unwrap_err();
    assert_eq!(bus.transfers.get(), 1, "{failed}");
    assert!(failed.to_string().contains("did not complete"));
    assert_eq!(std::fs::read(path).unwrap(), image.image());
}

#[test]
#[ignore = "needs a local MTK_PAIR release"]
fn prepare_two_stage() {
    let fw = fixture("MTK_PAIR");
    let Payload::Mtk {
        image,
        intermediate: Some(mid),
    } = fw.decode().unwrap()
    else {
        panic!()
    };
    let bus = MemoryDrive::new(mid.image());
    let mut port = Port::read(&bus);
    let drive::Identity::MediaTek(id) = port.detect().unwrap() else {
        panic!()
    };
    let live = mediatek_optical::classify::InstalledFirmware::new(*id, mid.image()).unwrap();
    let receiver = mediatek_optical::prepare::Receiver::from_firmware(&mid).unwrap();
    let plan = receiver.prepare(&image, &live).unwrap();
    assert_eq!(plan.plan().image(), image.image());
    assert_eq!(bus.transfers.get(), 0);
}

#[test]
#[ignore = "needs a local Pioneer release"]
fn pioneer_reconstruct() {
    let fw = fixture("PIONEER");
    let Payload::Pair(pair) = fw.decode().unwrap() else {
        panic!()
    };
    let h = pair.normal().header_info();
    let (maker, product) = h.id.split_once(' ').unwrap();
    let mut inquiry = [b' '; 36];
    inquiry[0] = 5;
    inquiry[4] = 31;
    inquiry[8..36]
        .copy_from_slice(format!("{maker:<8}{:<16}{:<4}", product.trim(), h.revision).as_bytes());
    let mut vendor = [b' '; 48];
    vendor[16..32]
        .copy_from_slice(format!("{:<8}{:<8}", h.hardware_version, h.kernel_version).as_bytes());
    let id = pioneer_optical::Identity::parse(&inquiry, &vendor).unwrap();
    assert!(pair.kernel().targets(&id));
    assert_eq!(
        &pair.kernel().image[0x1000..0x1008],
        &id.vendor_bytes()[16..24]
    );
    let result =
        capture::pioneer_backup(&id, &pair.kernel().image, &pair.normal().image, None).unwrap();
    assert_eq!(result.validate().unwrap().model, h.model);
}
