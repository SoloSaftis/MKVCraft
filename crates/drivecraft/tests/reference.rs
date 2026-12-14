//! Opt-in local, read-only comparisons. No drive selector or update command is used.
use drivecraft::{Backend, Catalog, Firmware, Format};
use std::{env, fs, io::Read, path::PathBuf};

fn supplied(key: &str) -> PathBuf {
    env::var_os(key)
        .unwrap_or_else(|| panic!("Set {key}"))
        .into()
}

#[test]
#[ignore = "requires the MKVCraft catalog and three existing release packages"]
fn offline_comparison() {
    let backend = Backend::new();
    let catalog = Catalog::open(supplied("DRIVECRAFT_CATALOG")).unwrap();
    for key in ["MTK_SINGLE", "MTK_PAIR", "PIONEER"] {
        let path = supplied(key);
        let fw = Firmware::open(&path).unwrap();
        let id = fw.identify(&catalog).expect("Catalog match");
        let result = backend.validate(&fw).unwrap();
        let text = String::from_utf8(result.stdout).unwrap();
        assert!(text.contains(&id.model));
        assert!(text.contains(&drivecraft::format_size(fw.report().size)));
        if key == "PIONEER" {
            assert_eq!(fw.report().format, Format::PioneerCandidate);
            for member in &fw.report().components {
                assert!(text.contains(&member.name))
            }
            continue;
        }
        let Format::MediaTek {
            image,
            intermediate,
        } = &fw.report().format
        else {
            panic!()
        };
        assert_eq!(intermediate.is_some(), key == "MTK_PAIR");
        assert!(text.contains(&image.chipset));
        assert!(text.contains(&image.vendor));
        assert!(text.contains(&image.revision));
        if key == "MTK_PAIR" {
            continue;
        }
        let mut bin = Vec::new();
        let mut archive = tar::Archive::new(fs::File::open(path).unwrap());
        let mut entry = archive
            .entries()
            .unwrap()
            .map(Result::unwrap)
            .find(|e| e.path_bytes().as_ref() == b"firmware.bin")
            .unwrap();
        entry.read_to_end(&mut bin).unwrap();
        let raw = Firmware::from_bytes(bin).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("wrapped.tar");
        backend.package(&raw, &out).unwrap();
        let mut altered = fs::read(&out).unwrap()[512..512 + drivecraft::IMAGE_SIZE].to_vec();
        altered[0x40000] ^= 1;
        assert!(Firmware::from_bytes(altered).unwrap().validate().is_err());
        let wrapped = Firmware::open(&out).unwrap();
        assert_eq!(wrapped.identify(&catalog), Some(id));
        backend.validate(&wrapped).unwrap();
        // Independently measured with the original package command on this input.
        if raw.report().sha256 == "01c6a76a4d16c0c6b9aafa60ececccd331b73ac1a7f8b899b3f05e558c92c07c"
        {
            assert_eq!(
                wrapped.report().sha256,
                "19545c424730351bd67b6753bc6522a77eba9da84d7d4074dc71050ec1247e49"
            );
        }
        let mut changed = fs::read(out).unwrap();
        changed.push(0);
        assert!(
            Firmware::from_bytes(changed)
                .ok()
                .and_then(|f| f.identify(&catalog))
                .is_none()
        );
    }
}
