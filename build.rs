use sha2::{Digest, Sha256};
use std::{env, fs, path::PathBuf};

fn write_pack() {
    println!("cargo:rerun-if-env-changed=MKVCRAFT_BUNDLE_FIRMWARE");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("firmware_pack.rs");
    let mut code = String::from("&[\n");
    if env::var("MKVCRAFT_BUNDLE_FIRMWARE").as_deref() == Ok("1") {
        assert_eq!(
            env::var("CARGO_CFG_TARGET_OS").unwrap(),
            "windows",
            "Offline bundles are for local Windows builds only"
        );
        println!("cargo:rerun-if-changed=firmware/pack.sha256");
        println!("cargo:rerun-if-changed=firmware/libredrive.tsv");
        let allowed = fs::read_to_string("firmware/libredrive.tsv").unwrap();
        let manifest = fs::read_to_string("firmware/pack.sha256").unwrap();
        let mut names = std::collections::HashSet::new();
        for row in manifest.lines() {
            let (hash, relative) = row.split_once("  ").expect("Invalid firmware manifest");
            // Local archives can contain unrelated images. Never embed them.
            if !allowed
                .lines()
                .any(|l| l.split_once('\t').is_some_and(|(h, _)| h == hash))
            {
                continue;
            }
            let (dir, tail) = relative.split_once('/').expect("Missing drive family");
            let name = tail.strip_prefix("Pioneer/").unwrap_or(tail);
            assert!(matches!(
                dir,
                "Internal Desktop Drives" | "Slim External Drives"
            ));
            assert!(
                (name.ends_with(".bin") || name.ends_with(".tar"))
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
                    && names.insert(name.to_ascii_lowercase())
            );
            let path = PathBuf::from("firmware").join(relative);
            println!("cargo:rerun-if-changed={}", path.display());
            let path = path.canonicalize().expect("Missing firmware image");
            assert!(path.starts_with(PathBuf::from("firmware").canonicalize().unwrap()));
            assert!((1..=16 * 1024 * 1024).contains(&fs::metadata(&path).unwrap().len()));
            let bytes = fs::read(&path).unwrap();
            assert_eq!(
                format!("{:x}", Sha256::digest(&bytes)),
                hash,
                "Modified firmware image: {name}"
            );
            // Embed the exact verified bytes, never unrelated files from the folder.
            let verified = out.with_file_name(name);
            fs::write(&verified, bytes).unwrap();
            code.push_str(&format!("Bundled {{ name: {name:?}, hash: {hash:?}, data: include_bytes!({verified:?}) }},\n"));
        }
        assert!(
            !names.is_empty(),
            "No LibreDrive UHD packages in the local set"
        );
    }
    code.push(']');
    fs::write(out, code).unwrap();
}

fn main() {
    write_pack();
    println!("cargo:rerun-if-changed=packaging/mkvcraft.ico");
    println!("cargo:rerun-if-changed=Cargo.toml");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new()
            .set(
                "ProductName",
                if env::var("MKVCRAFT_BUNDLE_FIRMWARE").as_deref() == Ok("1") {
                    "MKVCraft Offline"
                } else {
                    "MKVCraft"
                },
            )
            .set("FileDescription", "MKVCraft")
            .set("OriginalFilename", "MKVCraft.exe")
            .set_icon("packaging/mkvcraft.ico")
            .compile()
            .expect("Could not embed the MKVCraft Windows icon and version");
    }
}
