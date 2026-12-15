//! Optional read-only diagnostics for the separately installed Mac application.
//! No PATH lookup, user-supplied executable, arbitrary arguments or writes.
use crate::{firmware, mac_drive::Optical};
#[cfg(unix)]
use std::path::Path;

#[cfg(unix)]
fn verify(dir: &Path) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    use std::{
        fs::File,
        io::Read,
        os::unix::fs::{MetadataExt, OpenOptionsExt},
    };
    // Universal executables from the publisher-verified 2.1.0 DMG, including
    // all three @executable_path dependencies of the arm64 command line tool.
    let files = [
        (
            "makemkvcon",
            11946560,
            "18c801b9d0189d3450cc0023f6d190e69b29088f72bcf688b9e6b6fd4303eee0",
        ),
        (
            "libdriveio.dylib",
            152944,
            "ca0c4d3dbb67c1337456321800ee20c10b2ae268f4860e8814e24c02cd6cdb11",
        ),
        (
            "libmakemkv.dylib",
            581392,
            "f0730a951662baaeeb6268464b2d43a5c1215849d58e553b5b68b9cce3123655",
        ),
        (
            "libffm.dylib",
            4748064,
            "1b141fd5e7cc9ad0b5d17e7c9ccf32d8810d4278ce38076d54099cbd288a267a",
        ),
    ];
    let fail="Expected the original MakeMKV 2.1.0 Mac application. A diagnostic file is missing, linked or modified.";
    if dir.canonicalize().ok().as_deref() != Some(dir) {
        return Err("Install MakeMKV 2.1.0 separately in /Applications/MakeMKV.app.".into());
    }
    for (name, len, hash) in files {
        let path = dir.join(name);
        let meta = path.symlink_metadata().map_err(|_| fail)?;
        if !meta.is_file() || meta.len() != len || meta.mode() & 0o6002 != 0 {
            return Err(fail.into());
        }
        let opened = File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
            .map_err(|_| fail)?;
        let checked = opened.metadata().map_err(|_| fail)?;
        if !checked.is_file() || checked.dev() != meta.dev() || checked.ino() != meta.ino() {
            return Err(fail.into());
        }
        let mut handle = opened.take(len + 1);
        let mut sha = Sha256::new();
        if std::io::copy(&mut handle, &mut sha).map_err(|_| fail)? != len
            || hex::encode(sha.finalize()) != hash
        {
            return Err(fail.into());
        }
    }
    Ok(())
}

fn service(s: &str) -> bool {
    let Some((class, id)) = s.rsplit_once('/') else {
        return false;
    };
    matches!(
        class,
        "/IOBDServices" | "/IODVDServices" | "/IOCompactDiscServices"
    ) && id.len() == 8
        && id.bytes().all(|b| b.is_ascii_hexdigit())
}
fn normalized(s: &str) -> String {
    s.split(|c: char| c == '_' || c.is_ascii_whitespace())
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_uppercase)
        .collect::<Vec<_>>()
        .join("_")
}
fn resolve(output: &str, selected: &Optical, all: &[Optical]) -> Result<String, String> {
    let mismatch="Cannot uniquely match the MakeMKV drive to macOS. Refresh or disconnect other identical drives.";
    let info = &selected.drive.info;
    if info.model.trim().is_empty()
        || info.maker.trim().is_empty()
        || info.firmware.trim().is_empty()
    {
        return Err(mismatch.into());
    }
    let prefix = normalized(&format!("{}_{}_{}", info.maker, info.model, info.firmware));
    let mut lines = output.lines().map(str::trim).filter(|l| !l.is_empty());
    let mut matches = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut expected = None;
    let mut indices = std::collections::HashSet::new();
    while let Some(line) = lines.next() {
        if let Some(n) = line
            .strip_prefix("Found ")
            .and_then(|s| s.strip_suffix(" drives(s)"))
        {
            if expected.is_some() {
                return Err(mismatch.into());
            }
            expected = Some(n.parse::<usize>().map_err(|_| mismatch)?);
            continue;
        }
        let Some((idx, cols)) = line.split_once(':') else {
            continue;
        };
        if idx.is_empty() || !idx.bytes().all(|x| x.is_ascii_digit()) {
            continue;
        }
        let mut fields = cols.split(',').map(str::trim);
        let key = fields.next().ok_or(mismatch)?;
        if !service(key)
            || !seen.insert(key.to_ascii_uppercase())
            || !indices.insert(idx.parse::<u32>().map_err(|_| mismatch)?)
        {
            return Err(mismatch.into());
        }
        let identity = normalized(lines.next().ok_or(mismatch)?);
        if !identity
            .strip_prefix(&prefix)
            .is_some_and(|s| s.is_empty() || s.starts_with('_'))
        {
            continue;
        }
        let nodes: Vec<_> = fields
            .filter(|s| !s.is_empty())
            .map(|s| {
                s.strip_prefix("/dev/r")
                    .or_else(|| s.strip_prefix("/dev/"))
                    .filter(|n| crate::mac_drive::whole_disk(n))
                    .ok_or(mismatch)
            })
            .collect::<Result<_, _>>()?;
        if let Some(disk) = &selected.disk {
            if nodes.is_empty() || nodes.iter().any(|v| *v != disk) {
                continue;
            }
        } else if !nodes.is_empty()
            || all
                .iter()
                .filter(|o| normalized(&o.drive.info.name()) == normalized(&info.name()))
                .count()
                != 1
        {
            continue;
        }
        matches.push(key);
    }
    if expected != Some(seen.len()) || matches.len() != 1 {
        return Err(mismatch.into());
    }
    Ok(matches[0].into())
}
fn report(raw: &str, revision: &str) -> Result<firmware::Libre, String> {
    let parsed = firmware::parse_live(raw, revision)?;
    let live = raw
        .split_once("[Drive Specific SDF] Embedded Info Strings:")
        .ok_or("Missing live section.")?
        .1
        .split("\n[")
        .next()
        .unwrap_or_default();
    for code in [
        "8001:", "8002:", "8003:", "8005:", "8006:", "8007:", "8009:", "8015:",
    ] {
        if live
            .lines()
            .filter(|line| line.trim().starts_with(code))
            .count()
            > 1
        {
            return Err("Conflicting drive attributes.".into());
        }
    }
    if parsed.values[0].eq_ignore_ascii_case("enabled")
        && parsed.values[3].split('/').next() != Some(revision)
    {
        return Err("Cannot confirm the live firmware revision.".into());
    }
    Ok(parsed)
}
#[cfg(target_os = "macos")]
fn run(args: &[&str]) -> Result<String, String> {
    let dir = Path::new("/Applications/MakeMKV.app/Contents/MacOS");
    verify(dir)?;
    let mut cmd = std::process::Command::new(dir.join("makemkvcon"));
    cmd.current_dir(dir)
        .stdin(std::process::Stdio::null())
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .arg("f")
        .args(args);
    if let Some(home) = std::env::var_os("HOME").filter(|s| Path::new(s).is_absolute()) {
        cmd.env("HOME", home);
    }
    firmware::read_command(cmd, 15).map_err(|e| {
        format!("Mac diagnostic failed. Close competing drive applications and check access. {e}")
    })
}
#[cfg(target_os = "macos")]
pub fn check_helper() -> Result<&'static str, String> {
    if !run(&["--version"])?
        .lines()
        .any(|line| line.trim().starts_with("LibDriveIo/SdfTool version: "))
    {
        return Err("Unexpected diagnostic version response.".into());
    }
    Ok("2.1.0")
}
#[cfg(target_os = "macos")]
pub fn libre(d: &crate::source::Drive) -> Result<firmware::Libre, String> {
    probe(d, crate::mac_native::list, run)
}
fn probe(
    d: &crate::source::Drive,
    list: impl Fn() -> Vec<Optical>,
    run: impl Fn(&[&str]) -> Result<String, String>,
) -> Result<firmware::Libre, String> {
    let snapshot = || {
        let drives = list();
        let item = crate::mac_drive::selected(drives.clone(), &d.letter)?;
        if item.drive != *d {
            return Err("Drive or disc changed during diagnostic.".to_owned());
        }
        Ok((item, drives))
    };
    let (original, drives) = snapshot()?;
    let current_key = || {
        let output = run(&["-l"])?;
        let (now, current) = snapshot()?;
        if now != original {
            return Err("Drive mapping changed during diagnostic.".to_owned());
        }
        let key = resolve(&output, &now, &current)?;
        if resolve(&output, &original, &drives)? != key {
            return Err("Ambiguous diagnostic selection.".to_owned());
        }
        Ok(key)
    };
    let key = current_key()?;
    let result = run(&["-d", &key, "--info"])?;
    if snapshot()?.0 != original || current_key()? != key {
        return Err("Drive changed during diagnostic.".into());
    }
    report(&result, &d.info.firmware)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        mac_drive::snapshot,
        source::{DriveInfo, Media},
    };
    fn item(id: u64, node: Option<&str>) -> Optical {
        snapshot(
            id,
            DriveInfo {
                maker: "PIONEER".into(),
                model: "BD-RW  BDR-S12JX".into(),
                firmware: "1.05".into(),
                ..Default::default()
            },
            node.map(|s| (55, s.into(), Media::BluRay)),
            &[],
        )
        .unwrap()
    }
    const LIST: &str =
        "Found 1 drives(s)\n00: /IOBDServices/ABCDEF12\n PIONEER_BD-RW_BDR-S12JX_1.05_EXAMPLE\n";
    #[test]
    fn empty_and_mounted_matching() {
        let a = item(1, None);
        let b = item(2, Some("disk4"));
        assert_eq!(
            resolve(LIST, &a, std::slice::from_ref(&a)).unwrap(),
            "/IOBDServices/ABCDEF12"
        );
        let both = [a.clone(), b.clone()];
        assert!(resolve(LIST, &a, &both).is_err());
        let mounted = LIST.replace("ABCDEF12", "ABCDEF12, /dev/rdisk4, /dev/rdisk4");
        assert!(resolve(&mounted, &b, &both).is_ok());
        for bad in [
            mounted.replace("disk4", "disk40"),
            mounted.replace("1.05", "1.051"),
            mounted.replace("/IOBDServices", "/tmp"),
            mounted.replace("1 drives", "2 drives"),
            mounted.repeat(2),
        ] {
            assert!(resolve(&bad, &b, &both).is_err());
        }
    }
    #[test]
    fn malformed_selectors_and_duplicates_are_rejected() {
        let item = item(1, None);
        for invalid in [
            LIST.replace("ABCDEF12", "ABCDEF12, bad-path"),
            LIST.replace("ABCDEF12", "ABCDEF12, /dev/rdisk4s1"),
            format!(
                "{}00: /IOBDServices/DEADBEEF\n OTHER_MODEL_REV\n",
                LIST.replace("1 drives", "2 drives")
            ),
            format!(
                "{}01: /IOBDServices/abcdef12\n OTHER_MODEL_REV\n",
                LIST.replace("1 drives", "2 drives")
            ),
        ] {
            assert!(resolve(&invalid, &item, std::slice::from_ref(&item)).is_err());
        }
    }
    #[test]
    fn swap_during_enumeration_never_queries_replacement() {
        let original = item(1, None);
        let listed = std::cell::Cell::new(false);
        let result = probe(
            &original.drive,
            || {
                vec![if listed.get() {
                    item(2, None)
                } else {
                    original.clone()
                }]
            },
            |args| {
                assert_eq!(args, ["-l"]);
                listed.set(true);
                Ok(LIST.to_string())
            },
        );
        assert!(listed.get() && result.is_err());
    }
    #[test]
    fn only_current_live_evidence() {
        let raw="[Drive Specific SDF] Embedded Info Strings:\n8000:LibreDrive Information\n8013:Status\n8105:Enabled\n8001:Drive platform\n:RS8F01\n8003:Firmware version\n:1.05/ID72\n8015:Firmware name\n:PIONEER BDR-212T\n8006:BD raw data read\n8100:Yes\n";
        let info = report(raw, "1.05").unwrap();
        assert_eq!(info.values[8], "PIONEER BDR-212T");
        assert_eq!(info.values[5], "Yes");
        assert!(report(&raw.replace("Drive Specific", "Identification"), "1.05").is_err());
        assert!(report(raw, "1.01").is_err());
        assert!(report(&raw.repeat(2), "1.05").is_err());
    }
    #[test]
    fn simulated_diagnostic_is_read_only_and_discards_swaps() {
        use std::cell::Cell;
        let a = item(1, None);
        for swap in [false, true] {
            let calls = Cell::new(0);
            let answer = probe(
                &a.drive,
                || {
                    vec![if swap && calls.get() >= 2 {
                        item(2, None)
                    } else {
                        a.clone()
                    }]
                },
                |args| {
                    let n = calls.get();
                    calls.set(n + 1);
                    match n {
                        0 | 2 => {
                            assert_eq!(args, ["-l"]);
                            Ok(LIST.into())
                        }
                        1 => {
                            assert_eq!(args, ["-d", "/IOBDServices/ABCDEF12", "--info"]);
                            Ok("[Drive Specific SDF] Embedded Info Strings:\n8000:LibreDrive Information\n8013:Status\n8105:Enabled\n8003:Firmware version\n:1.05/ID72".into())
                        }
                        _ => panic!("Unexpected diagnostic request"),
                    }
                },
            );
            if swap {
                assert!(answer.is_err());
                assert_eq!(calls.get(), 2);
            } else {
                assert_eq!(answer.unwrap().values[0], "Enabled");
                assert_eq!(calls.get(), 3);
            }
        }
        assert!(probe(&a.drive, || vec![a.clone()], |_| Err("Timeout".into())).is_err());
    }
    #[cfg(unix)]
    #[test]
    fn verify_diagnostic_files_without_execution() {
        let dir = tempfile::tempdir().unwrap();
        assert!(verify(dir.path()).is_err());
        if let Some(path) = std::env::var_os("MKVCRAFT_TEST_MAC_FILES") {
            let source = Path::new(&path);
            verify(source).unwrap();
            // Only mutate private copies inside this test directory.
            for name in [
                "makemkvcon",
                "libdriveio.dylib",
                "libmakemkv.dylib",
                "libffm.dylib",
            ] {
                std::fs::copy(source.join(name), dir.path().join(name)).unwrap();
            }
            let root = dir.path().canonicalize().unwrap();
            verify(&root).unwrap();
            let library = root.join("libffm.dylib");
            let mut bytes = std::fs::read(&library).unwrap();
            bytes[0] ^= 1;
            std::fs::remove_file(&library).unwrap();
            std::fs::write(&library, bytes).unwrap();
            assert!(verify(&root).is_err());
            std::fs::remove_file(&library).unwrap();
            std::os::unix::fs::symlink(source.join("libffm.dylib"), &library).unwrap();
            assert!(verify(&root).is_err());
        }
    }
}
