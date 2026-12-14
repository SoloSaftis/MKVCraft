//! Read-only inventory sweep. Run in release mode on the local firmware library.
use drivecraft::{Catalog, Firmware, Format, TransferStatus};
use std::{collections::HashSet, env, fs, path::PathBuf};

#[test]
#[ignore = "requires the full reviewed MKVCraft firmware inventory"]
fn identify_every_release() {
    let catalog_path = PathBuf::from(env::var_os("DRIVECRAFT_CATALOG").unwrap());
    let bytes = fs::read(catalog_path).unwrap();
    let catalog = Catalog::from_bytes(&bytes).unwrap();
    let mut index: Vec<_> = std::str::from_utf8(&bytes)
        .unwrap()
        .lines()
        .filter(|row| row.split('\t').nth(2) == Some("pioneer"))
        .map(|row| row.split_once('\t').unwrap().0)
        .collect();
    index.sort_unstable();
    assert_eq!(
        include_str!("../src/pioneer.sha256")
            .lines()
            .collect::<Vec<_>>(),
        index
    );
    let mut expected: HashSet<_> = std::str::from_utf8(&bytes)
        .unwrap()
        .lines()
        .map(|line| line.split_once('\t').unwrap().0)
        .collect();
    let root = PathBuf::from(env::var_os("DRIVECRAFT_INVENTORY").unwrap());
    let mut dirs = vec![root.clone()];
    let mut assisted = Vec::new();
    let mut counts = [0; 3];
    let mut refused = Vec::new();
    let mut statuses = [0; 5];
    let mut failures = Vec::new();
    while let Some(dir) = dirs.pop() {
        for item in fs::read_dir(dir).unwrap() {
            let item = item.unwrap();
            let ty = item.file_type().unwrap();
            let path = item.path();
            if ty.is_dir() {
                dirs.push(path);
                continue;
            }
            if !ty.is_file()
                || !path
                    .extension()
                    .is_some_and(|s| s.eq_ignore_ascii_case("tar"))
            {
                continue;
            }
            let fw = match Firmware::open(&path) {
                Ok(fw) => fw,
                Err(e) => {
                    failures.push(format!("{:?}: {e}", item.file_name()));
                    continue;
                }
            };
            let report = fw.report();
            let id = fw.identify(&catalog).expect("Unrecognized archive");
            let validation = fw.validate().unwrap_or_else(|e| panic!("{path:?}: {e}"));
            assert!(validation.family.eq_ignore_ascii_case(&id.family));
            statuses[match validation.transfer {
                TransferStatus::RequiresDriveCheck => 0,
                TransferStatus::UnsupportedLayout => 1,
                TransferStatus::MissingKernel => 2,
                TransferStatus::MissingVersion => 3,
                TransferStatus::AuthenticationFailed => 4,
            }] += 1;
            if validation.transfer != TransferStatus::RequiresDriveCheck {
                if validation.transfer == TransferStatus::MissingKernel {
                    let extra = fw.validate_with_library(&root).unwrap();
                    if extra.transfer == TransferStatus::UnsupportedLayout {
                        assert!(extra.integrity.contains("decoded application checksum"));
                        assisted.push(extra.model);
                    } else {
                        assert_eq!(extra, validation);
                    }
                }
                let refusal = fw.validate_for_transfer().unwrap_err();
                assert!(
                    refusal
                        .to_string()
                        .contains(&validation.transfer.to_string())
                );
                assert_eq!(id.family, "pioneer");
                assert!(validation.integrity.contains("SHA-256"));
                refused.push(report.sha256.clone());
                // Flip a payload bit without changing its TAR header or the
                // firmware header. A name or a size match must never suffice.
                let mut modified = fs::read(&path).unwrap();
                let offset = tar::Archive::new(modified.as_slice())
                    .entries()
                    .unwrap()
                    .map(Result::unwrap)
                    .find(|entry| {
                        pioneer_optical::envelope::header_info(
                            &modified[entry.raw_file_position() as usize..],
                        )
                        .is_some_and(|h| h.kind == Some(pioneer_optical::ComponentKind::Normal))
                    })
                    .map(|entry| entry.raw_file_position() as usize + entry.size() as usize / 2)
                    .unwrap();
                modified[offset] ^= 1;
                assert!(
                    Firmware::from_bytes(modified).unwrap().validate().is_err(),
                    "{path:?}"
                );
            }
            assert!(expected.remove(report.sha256.as_str()), "Duplicate archive");
            match (&report.format, id.family.as_str()) {
                (Format::PioneerCandidate, "pioneer") => counts[0] += 1,
                (
                    Format::MediaTek {
                        image,
                        intermediate,
                    },
                    "mediatek",
                ) => {
                    assert_eq!(image.chipset, id.platform);
                    counts[1 + usize::from(intermediate.is_some())] += 1;
                }
                _ => failures.push(format!("Unexpected family for {:?}", item.file_name())),
            }
        }
    }
    println!(
        "Pioneer {}, MediaTek single {}, paired {}, failures {}, missing {}",
        counts[0],
        counts[1],
        counts[2],
        failures.len(),
        expected.len()
    );
    assert!(
        failures.is_empty(),
        "{:?}",
        &failures[..failures.len().min(5)]
    );
    assert!(expected.is_empty());
    assert_eq!(counts, [717, 99, 15]);
    assert_eq!(statuses, [708, 72, 22, 1, 28]);
    println!("Additional applications decoded from reviewed companion ROMs: {assisted:?}");
    assert_eq!(assisted, ["DVR-303"]);
    println!(
        "{} files validated, {} altered releases rejected",
        statuses.iter().sum::<usize>(),
        refused.len()
    );
    refused.sort();
    use sha2::{Digest, Sha256};
    let digest = format!("{:x}", Sha256::digest(refused.join("\n")));
    println!(
        "Transfer blocked on {} Pioneer packages, digest {digest}",
        refused.len()
    );
    assert_eq!(refused.len(), 123);
    assert_eq!(
        digest,
        "7a57e4435eafd5885b965b1fbfce37ae1a91c8e176d0217db2b73f0c879ade6c"
    );
}
