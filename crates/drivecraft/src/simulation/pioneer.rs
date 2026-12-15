use super::*;
use pioneer_optical::{
    cdb as cmd,
    envelope::{KERNEL_BASE, Update as Pair},
};

struct OpticalDrive {
    firmware: RefCell<Box<Pair>>,
    incoming: RefCell<Option<(Vec<u8>, Vec<u8>)>>,
    write_count: Cell<usize>,
}
fn load(file: &Firmware) -> Box<Pair> {
    let Payload::Pair(pair) = file.decode().unwrap() else {
        panic!()
    };
    pair
}

impl OpticalDrive {
    fn new(fw: &Firmware) -> Self {
        Self {
            firmware: RefCell::new(load(fw)),
            incoming: RefCell::new(None),
            write_count: Cell::new(0),
        }
    }
    fn run(&self, op: &Operation, lib: &Path) -> io::Result<String> {
        let mut out = Vec::new();
        Backend::new().with_firmware_directory(lib).on_drive(
            || Ok(("simulation".to_string(), self)),
            op,
            &mut out,
            &mut io::sink(),
        )?;
        Ok(String::from_utf8(out).unwrap())
    }
    fn receive(&self, c: &[u8], bytes: &[u8]) -> io::Result<usize> {
        self.write_count.set(self.write_count.get() + 1);
        let mut session = self.incoming.borrow_mut();
        if c == cmd::enter_update() {
            assert!(session.replace((Vec::new(), Vec::new())).is_none());
        } else if c == cmd::finish() {
            let (kernel, normal) = session.take().unwrap();
            let next = Pair::load(&kernel, &normal).unwrap();
            self.firmware.replace(Box::new(next));
        } else {
            let (kernel, normal) = session.as_mut().expect("write without entry");
            let buf = match c[2] {
                cmd::KERNEL_ID => kernel,
                cmd::NORMAL_ID => normal,
                _ => panic!("Unexpected Pioneer buffer {c:x?}"),
            };
            assert_eq!(
                c,
                cmd::transfer_with_id(c[2], buf.len() as u32, bytes.len() as u32)
            );
            buf.extend_from_slice(bytes);
        }
        Ok(bytes.len())
    }
}
impl Bus for OpticalDrive {
    fn send(&self, c: &[u8], data: Data<'_>, _: &mut [u8; 64]) -> io::Result<usize> {
        let b = match data {
            Data::Out(payload) => return self.receive(c, payload),
            Data::None => {
                assert_eq!(c, cmd::knock());
                return Ok(0);
            }
            Data::In(b) => b,
        };
        let pair = self.firmware.borrow();
        let normal = pair.normal();
        let kernel = pair.kernel();
        let h = normal.header_info();
        if c[0] == 0x12 && b.len() >= 36 {
            let (vendor, model) = h.id.split_once(' ').unwrap();
            let rev = if self.incoming.borrow().is_some() {
                "0000"
            } else {
                &h.revision
            };
            b[0] = 5;
            b[4] = 31;
            b[8..36].copy_from_slice(format!("{vendor:<8}{:<16}{rev:<4}", model.trim()).as_bytes());
            return Ok(36);
        }
        if c == cmd::vendor_identity() {
            b.fill(b' ');
            b[..16].copy_from_slice(b"SIMULATED-000001");
            b[16..40].copy_from_slice(
                format!(
                    "{:<8}{:<8}{:<8}",
                    h.hardware_version, h.kernel_version, h.kernel_version
                )
                .as_bytes(),
            );
        } else if c[0] == 0x4a && b.len() >= 8 {
            b[..8].copy_from_slice(&[0, 6, 4, 16, 0, 0, 0, 0]);
        } else if c == cmd::test_unit_ready() || c == cmd::request_sense(18) {
            b.fill(0)
        } else if c.len() == 10 {
            let offset = u32::from_be_bytes([0, c[3], c[4], c[5]]);
            if c != cmd::read_memory(offset, b.len() as u32) {
                return Err(bad("Unknown simulated command"));
            }
            let n = (offset - KERNEL_BASE) as usize;
            let (raw, start) = if n < kernel.image.len() {
                (&kernel.image, n)
            } else {
                (&normal.image, n - kernel.image.len())
            };
            b.copy_from_slice(
                raw.get(start..start + b.len())
                    .ok_or_else(|| bad("Read beyond image"))?,
            );
        } else {
            return Err(bad("Unknown simulated read"));
        }
        Ok(b.len())
    }
}

#[test]
#[ignore = "needs BDC-202 versions 1.04 and 1.07"]
fn pioneer_backup_and_update() {
    let original = fixture("PIONEER");
    let target = PathBuf::from(std::env::var_os("PIONEER").unwrap())
        .with_file_name("BDC-202_1.07_1003_ID58_c59dbc1a.tar");
    let folder = target.parent().unwrap();
    let bus = OpticalDrive::new(&original);
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("captured.tar");
    bus.run(
        &Operation::Capture {
            kind: Capture::Backup,
            device: None,
            out: Some(destination.clone()),
        },
        folder,
    )
    .unwrap();
    assert_eq!(
        hash(&std::fs::read(&destination).unwrap()),
        original.report().sha256
    );
    let captured = load(&Firmware::open(destination).unwrap());
    let old = load(&original);
    assert_eq!(captured.normal().image, old.normal().image);
    assert_eq!(captured.kernel().image, old.kernel().image);
    let flash = |mode| Operation::Update {
        device: None,
        input: target.clone(),
        mode,
        current: Current::Automatic,
        kind: Update::Flash {
            backup: Some(dir.path().join("preflash.tar")),
            no_backup: false,
            force_empty_tray: false,
        },
    };
    bus.run(&flash(Mode::Preview), folder).unwrap();
    assert_eq!(bus.write_count.get(), 0);
    let report = bus
        .run(&flash(Mode::ExecuteRiskAcknowledged), folder)
        .unwrap();
    assert_eq!(
        hash(&std::fs::read(dir.path().join("preflash.tar")).unwrap()),
        original.report().sha256
    );
    assert!(report.contains("Startup and readback verified"));
    let expected = load(&Firmware::open(&target).unwrap());
    assert_eq!(
        hash(&bus.firmware.borrow().kernel().image),
        hash(&expected.kernel().image)
    );
    assert_eq!(
        hash(&bus.firmware.borrow().normal().image),
        hash(&expected.normal().image)
    );
}

/// Exercise a real backup and an independently chosen reference entirely on
/// the in-memory bus. No device selector is accepted by this test.
#[test]
#[ignore = "requires a matching local pair of Pioneer releases"]
fn simulated_backup_roundtrip() {
    let original_path = PathBuf::from(std::env::var_os("DRIVECRAFT_SIMULATED_ORIGINAL").unwrap());
    let target_path = PathBuf::from(std::env::var_os("DRIVECRAFT_SIMULATED_TARGET").unwrap());
    let folder = target_path.parent().unwrap();
    let original = Firmware::open(&original_path).unwrap();
    let target = Firmware::open(&target_path).unwrap();
    assert_ne!(original.report().sha256, target.report().sha256);
    let bus = OpticalDrive::new(&original);
    let dir = tempfile::tempdir().unwrap();
    let saved = dir.path().join("original.tar");
    let saved_next = dir.path().join("next.tar");
    for (input, output, expected, previous) in [
        (&target_path, &saved, &target, &original),
        (&saved, &saved_next, &original, &target),
    ] {
        let operation = |mode| Operation::Update {
            device: None,
            input: input.clone(),
            mode,
            current: Current::Automatic,
            kind: Update::Flash {
                backup: Some(output.clone()),
                no_backup: false,
                force_empty_tray: false,
            },
        };
        let before = bus.write_count.get();
        let scoped = expected.report().sha256
            == "dc73129673f35bbc9f0e1be99d78a0405ebdb1d8a4bef60015b199dc6d76354d"
            && previous.report().sha256
                == "3b608dbf76e7c07b42f168664fcad22a27eddbc9038d2d96be8173814fe20291";
        let backend = if scoped {
            Backend::pioneer_preview()
        } else {
            Backend::new()
        }
        .with_firmware_directory(folder);
        let run = |mode| {
            let mut out = Vec::new();
            backend.on_drive(
                || Ok(("simulation".to_string(), &bus)),
                &operation(mode),
                &mut out,
                &mut io::sink(),
            )?;
            Ok::<_, io::Error>(String::from_utf8(out).unwrap())
        };
        if scoped {
            assert!(run(Mode::ExecuteRiskAcknowledged).is_err());
        }
        run(Mode::Preview).unwrap();
        assert_eq!(backend.preview_id().is_some(), scoped);
        assert_eq!(bus.write_count.get(), before);
        assert!(!output.exists());
        let (tx, rx) = std::sync::mpsc::channel();
        let log = crate::progress::observe(tx, || run(Mode::ExecuteRiskAcknowledged)).unwrap();
        let phases: Vec<_> = rx
            .try_iter()
            .filter_map(|e| match e {
                crate::progress::Event::Bytes(p) => Some(p.phase),
                _ => None,
            })
            .collect();
        use crate::progress::Phase;
        for phase in [
            Phase::Reading,
            Phase::Writing,
            Phase::Restarting,
            Phase::Verifying,
        ] {
            assert!(phases.contains(&phase), "Missing {phase:?}");
        }
        assert!(log.contains("Startup and readback verified"));
        assert!(bus.write_count.get() > before);
        assert_eq!(
            hash(&std::fs::read(output).unwrap()),
            previous.report().sha256
        );
        let pair = load(expected);
        let actual = bus.firmware.borrow();
        assert_eq!(hash(&actual.kernel().image), hash(&pair.kernel().image));
        assert_eq!(hash(&actual.normal().image), hash(&pair.normal().image));
    }
}
