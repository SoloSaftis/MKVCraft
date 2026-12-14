use super::*;

fn path(key: &str) -> PathBuf {
    std::env::var_os(key).unwrap().into()
}
fn bytes(path: &Path) -> Vec<u8> {
    let fw = Firmware::open(path).unwrap();
    let Payload::Mtk { image, .. } = fw.decode().unwrap() else {
        panic!()
    };
    image.image().to_vec()
}

impl MemoryDrive {
    fn run(&self, op: &Operation, folder: &Path) -> io::Result<String> {
        let mut output = Vec::new();
        Backend::new().with_firmware_directory(folder).on_drive(
            || Ok(("simulation".to_string(), self)),
            op,
            &mut output,
            &mut io::sink(),
        )?;
        Ok(String::from_utf8(output).unwrap())
    }
}

fn update(input: &Path, backup: PathBuf) -> Operation {
    Operation::Update {
        device: None,
        input: input.to_owned(),
        kind: Update::Flash {
            backup: Some(backup),
            no_backup: false,
            force_empty_tray: false,
        },
        current: Current::Automatic,
        mode: Mode::ExecuteRiskAcknowledged,
    }
}

fn next_release() -> PathBuf {
    path("MTK_SINGLE").with_file_name("BE14NU40_1.01_b1aaca90.tar")
}

#[test]
#[ignore = "requires BE14NU40 1.00"]
fn mirrored_read_matches_padded_release_without_trusting_the_name() {
    let source = path("MTK_SINGLE");
    let original = bytes(&source);
    let bus = MemoryDrive::new(&original);
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("verified.bin");
    let op = Operation::Capture {
        kind: Capture::Backup,
        device: None,
        out: Some(output.clone()),
    };
    let mut package = std::fs::read(source).unwrap();
    package.extend_from_slice(&[0; 4096]);
    let mut corrupt = package.clone();
    corrupt[0x40000] ^= 1;
    std::fs::write(dir.path().join("BE14NU40_1.00_819d63b3.tar"), corrupt).unwrap();
    assert!(bus.run(&op, dir.path()).is_err());
    assert!(!output.exists());
    std::fs::write(dir.path().join("other.tar"), package).unwrap();
    bus.run(&op, dir.path()).unwrap();
    assert_eq!(std::fs::read(output).unwrap(), original);
    assert_eq!(bus.transfers.get(), 0);
}

#[test]
#[ignore = "requires BE14NU40 1.00"]
fn unchanged_revision_does_not_claim_verified_restart() {
    let source = path("MTK_SINGLE");
    let bus = MemoryDrive::new(&bytes(&source));
    let dir = tempfile::tempdir().unwrap();
    let result = bus
        .run(
            &update(&source, dir.path().join("before.bin")),
            source.parent().unwrap(),
        )
        .unwrap_err();
    assert!(
        result
            .to_string()
            .contains("restart could not be confirmed"),
        "{result}"
    );
    assert_eq!(bus.commits.borrow().len(), 1);
}

#[test]
#[ignore = "requires BE14NU40 versions 1.00 and 1.01"]
fn flash_then_restore_the_verified_backup() {
    let original = bytes(&path("MTK_SINGLE"));
    let target = next_release();
    let library = target.parent().unwrap();
    let bus = MemoryDrive::new(&original);
    let dir = tempfile::tempdir().unwrap();
    let backup = dir.path().join("original.bin");
    let result = bus.run(&update(&target, backup.clone()), library).unwrap();
    assert!(result.contains("startup and readback verified"));
    assert_eq!(std::fs::read(&backup).unwrap(), original);
    assert_eq!(bus.image.borrow().as_slice(), bytes(&target));
    let rollback = dir.path().join("updated.bin");
    bus.run(&update(&backup, rollback.clone()), library)
        .unwrap();
    assert_eq!(std::fs::read(&rollback).unwrap(), bytes(&target));
    assert_eq!(*bus.image.borrow(), original);
    assert_eq!(
        *bus.commits.borrow(),
        [hash(&bytes(&target)), hash(&original)]
    );
}
#[test]
#[ignore = "requires BE14NU40 versions 1.00 and 1.01"]
fn recovery_uses_selected_firmware() {
    let target = next_release();
    let bus = MemoryDrive::new(&bytes(&path("MTK_SINGLE")));
    let recover = Operation::Update {
        device: None,
        input: target.clone(),
        kind: Update::Recover {
            member: None,
            bypass_family_check: false,
        },
        current: Current::ReadFromDrive,
        mode: Mode::ExecuteRiskAcknowledged,
    };
    let result = bus.run(&recover, target.parent().unwrap()).unwrap();
    assert!(result.contains("startup and readback verified"));
    assert_eq!(bus.probes.get(), 0);
    assert_eq!(*bus.commits.borrow(), [hash(&bytes(&target))]);
}

#[test]
#[ignore = "requires BE16NU50 versions 1.02 and paired 1.04"]
fn two_stage_update_checks_both_versions() {
    let target = path("MTK_PAIR");
    let before = target.with_file_name("BE16NU50_1.02_072786d4.tar");
    let fw = fixture("MTK_PAIR");
    let Payload::Mtk {
        image,
        intermediate: Some(mid),
    } = fw.decode().unwrap()
    else {
        panic!()
    };
    let bus = MemoryDrive::new(&bytes(&before));
    let dir = tempfile::tempdir().unwrap();
    let backup = dir.path().join("original.bin");
    let result = bus
        .run(&update(&target, backup.clone()), target.parent().unwrap())
        .unwrap();
    assert_eq!(result.matches("startup and readback verified").count(), 2);
    assert_eq!(
        *bus.commits.borrow(),
        [hash(mid.image()), hash(image.image())]
    );
    assert_eq!(std::fs::read(&backup).unwrap(), bytes(&before));
}

#[test]
#[ignore = "requires BE16NU50 paired 1.04"]
fn resume_from_verified_intermediate() {
    let target = path("MTK_PAIR");
    let fw = fixture("MTK_PAIR");
    let Payload::Mtk {
        image,
        intermediate: Some(mid),
    } = fw.decode().unwrap()
    else {
        panic!()
    };
    let bus = MemoryDrive::new(mid.image());
    let dir = tempfile::tempdir().unwrap();
    let backup = dir.path().join("intermediate.bin");
    let report = bus
        .run(&update(&target, backup.clone()), target.parent().unwrap())
        .unwrap();
    assert!(report.contains("Intermediate image already installed and verified"));
    assert_eq!(*bus.commits.borrow(), [hash(image.image())]);
    assert_eq!(hash(&std::fs::read(backup).unwrap()), hash(mid.image()));
}

#[test]
#[ignore = "requires BE16NU50 paired 1.04 and 1.02"]
fn no_second_stage_after_failed_verification() {
    let target = path("MTK_PAIR");
    let before = target.with_file_name("BE16NU50_1.02_072786d4.tar");
    let bus = MemoryDrive::new(&bytes(&before));
    bus.fault.set(Fault::Corrupt);
    let dir = tempfile::tempdir().unwrap();
    let backup = dir.path().join("original.bin");
    let failure = bus
        .run(&update(&target, backup.clone()), target.parent().unwrap())
        .unwrap_err();
    assert!(
        failure.to_string().contains("did not complete"),
        "{failure}"
    );
    assert_eq!(bus.commits.borrow().len(), 1);
    assert_eq!(std::fs::read(backup).unwrap(), bytes(&before));
}

#[test]
#[ignore = "requires BE14NU40 versions 1.00 and 1.01"]
fn verification_failures_stop_the_operation() {
    let target = next_release();
    for fault in [Fault::Corrupt, Fault::ShortRead, Fault::FailedPrepare] {
        let bus = MemoryDrive::new(&bytes(&path("MTK_SINGLE")));
        bus.fault.set(fault);
        let dir = tempfile::tempdir().unwrap();
        let failure = bus
            .run(
                &update(&target, dir.path().join("before.bin")),
                target.parent().unwrap(),
            )
            .unwrap_err();
        if fault == Fault::FailedPrepare {
            assert_eq!(bus.transfers.get(), 0)
        } else {
            assert_eq!(bus.commits.borrow().len(), 1, "{failure}");
        }
        if fault == Fault::ShortRead {
            assert!(failure.to_string().contains("incomplete"), "{failure}")
        }
    }
}
