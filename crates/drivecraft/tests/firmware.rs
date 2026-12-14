use drivecraft::{Backend, Catalog, Firmware, Format, IMAGE_SIZE, MAX_INPUT, format_size};
use sha2::{Digest, Sha256};
use std::fs;
use tempfile::tempdir;

fn fixture() -> Vec<u8> {
    // Only a structural test fixture. It has no valid cryptographic tags.
    let mut b = vec![0xff; IMAGE_SIZE];
    b[0] = 0;
    b[0x3000..0x3010].copy_from_slice(b"MT1959 Boot Code");
    b[0x3010] = 0;
    b[0x10400..0x1040c].copy_from_slice(&[1, 0, 0, 0, 0, 0, 1, 0, 255, 255, 31, 0]);
    b[0x1ec000..0x1ec01c].copy_from_slice(b"MAKER   MODEL 123       1.03");
    b[0x1ec034..0x1ec03e].copy_from_slice(b"MTEKMT1959");
    b
}
#[test]
fn units() {
    for (n, s) in [
        (0, "0 B"),
        (1023, "1023 B"),
        (1024, "1 KiB"),
        (1536, "1.5 KiB"),
        (1048576, "1 MiB"),
        (2099712, "2.00 MiB"),
    ] {
        assert_eq!(format_size(n), s)
    }
}
#[test]
fn view_is_separate_from_authorization() {
    let b = fixture();
    let f = Firmware::from_bytes(b).unwrap();
    let Format::MediaTek { image, .. } = &f.report().format else {
        panic!("image not recognized")
    };
    assert_eq!(image.banner, "MT1959 Boot Code");
    assert_eq!(image.model, "MODEL 123");
    assert_eq!(image.identity.as_deref(), Some("MTEKMT1959"));
    assert_eq!(image.revision, "1.03");
    assert!(image.valid_table_layout);
    assert_eq!(image.regions, [(0x10000, 0x1fffff)]);
    let dir = tempdir().unwrap();
    let out = dir.path().join("file.tar");
    assert!(f.package_known("wrong", &out).is_err());
    assert!(!out.exists());
}
#[test]
fn snapshot_round_trip_and_tamper_detection() {
    let dir = tempdir().unwrap();
    let raw = dir.path().join("file.bin");
    let out = dir.path().join("file.tar");
    let bytes = fixture();
    let expected = format!("{:x}", Sha256::digest(&bytes));
    fs::write(&raw, bytes).unwrap();
    let f = Firmware::open(&raw).unwrap();
    fs::write(&raw, b"changed").unwrap();
    f.package_known(&expected, &out).unwrap();
    let mut data = fs::read(&out).unwrap();
    assert_eq!(data.len(), 2099712);
    assert!(f.package_known(&expected, &out).is_err());
    assert_eq!(fs::read(&out).unwrap(), data);
    let tar = Firmware::open(&out).unwrap();
    assert_eq!(tar.report().format, f.report().format);
    assert_eq!(tar.report().components[0].sha256, expected);
    data[512 + 600000] ^= 1;
    assert!(Firmware::from_bytes(data).is_err());
}
#[test]
fn reject_boot_mirror_and_bad_region() {
    for mirror in [true, false] {
        let mut b = fixture();
        if mirror {
            b[0] = 0xff
        } else {
            b[0x10408..0x1040c].copy_from_slice(&(IMAGE_SIZE as u32).to_le_bytes())
        }
        let expected = format!("{:x}", Sha256::digest(&b));
        let f = Firmware::from_bytes(b).unwrap();
        let dir = tempdir().unwrap();
        assert!(
            f.package_known(&expected, dir.path().join("bad.tar"))
                .is_err()
        );
    }
}
#[test]
fn untrusted_input_is_bounded() {
    let dir = tempdir().unwrap();
    let p = dir.path().join("file.bin");
    fs::write(&p, b"bogus").unwrap();
    assert!(
        Backend::new()
            .validate(&Firmware::open(&p).unwrap())
            .is_err()
    );
    assert!(Catalog::open(&p).is_err());
    assert_eq!(Firmware::open(&p).unwrap().report().format, Format::Unknown);
    fs::File::create(&p)
        .unwrap()
        .set_len(MAX_INPUT as u64 + 1)
        .unwrap();
    assert!(Firmware::open(&p).is_err());
}
#[test]
fn tar_rejects_links_duplicates_and_traversal() {
    for name in ["file", "../escape", "link"] {
        let mut tar = tar::Builder::new(Vec::new());
        for _ in 0..if name == "file" { 2 } else { 1 } {
            let mut h = tar::Header::new_gnu();
            h.set_size(0);
            h.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
            if name == "link" {
                h.set_entry_type(tar::EntryType::Symlink)
            }
            h.set_cksum();
            tar.append(&h, std::io::empty()).unwrap();
        }
        assert!(Firmware::from_bytes(tar.into_inner().unwrap()).is_err());
    }
}

fn bundle(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut tar = tar::Builder::new(Vec::new());
    for &(name, data) in files {
        let mut h = tar::Header::new_gnu();
        h.set_size(data.len() as u64);
        tar.append_data(&mut h, name, data).unwrap();
    }
    tar.into_inner().unwrap()
}

#[test]
fn reject_incomplete_or_hidden_archive_data() {
    let mut bytes = bundle(&[("components/kernel.enc", b"opaque")]);
    assert!(Firmware::from_bytes(bytes.clone()).is_ok());
    assert!(Firmware::from_bytes(bytes[..bytes.len() - 512].to_vec()).is_err());
    bytes.extend(bundle(&[("other.bin", b"hidden")]));
    assert!(Firmware::from_bytes(bytes).is_err());
}

#[test]
fn reject_mixed_families_and_missing_images() {
    let unrelated = bundle(&[("manifest.json", br#"{"format":"other"}"#)]);
    assert_eq!(
        Firmware::from_bytes(unrelated).unwrap().report().format,
        Format::Unknown
    );
    let mixed = bundle(&[
        ("components/kernel.enc", b"x"),
        ("firmware.bin", b"invalid"),
    ]);
    assert!(Firmware::from_bytes(mixed).is_err());
    let empty = bundle(&[(
        "manifest.json",
        br#"{"format":"freemkv-mediatek-package","version":1,"components":[]}"#,
    )]);
    assert!(Firmware::from_bytes(empty).is_err());
}

#[test]
fn reject_conflicting_manifest_fields() {
    let bytes = fixture();
    let digest = format!("{:x}", Sha256::digest(&bytes));
    let manifest = format!(
        r#"{{
        "format":"freemkv-mediatek-package","version":1,
        "components":[{{"path":"firmware.bin","role":"firmware",
        "sha256":"untrusted","sha256":"{digest}"}}],"pairing":null
    }}"#
    );
    let archive = bundle(&[
        ("manifest.json", manifest.as_bytes()),
        ("firmware.bin", &bytes),
    ]);
    assert!(Firmware::from_bytes(archive).is_err());
}
