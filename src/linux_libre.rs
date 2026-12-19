//! Read-only MakeMKV diagnostic for a currently enumerated Linux optical drive.
use crate::{firmware, linux_drive, source::Drive};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

// Unmodified bin/amd64/makemkvcon in the publisher's makemkv-bin-2.1.0 archive.
// See docs/LINUX.md for provenance. Never trust an arbitrary executable from PATH.
const HASH: &str = "bad11071a3600d7029276933c96c18b0731318ef6ce770fed7cf36c3c21df6dc";
const SIZE: u64 = 8_131_120;
const INSTALL: &str = "Install native MakeMKV 2.1.0 for Linux x86-64 with its libraries. No verified makemkvcon was found in /usr/bin or /usr/local/bin.";

// The 2.1.0 helper can crash while enumerating optical drives even though
// its version probe succeeds. Packages may ship the publisher's unmodified 2.0.0
// archive. Only the pinned executable inside the pinned archive is ever used.
const COMPAT_HASH: &str = "ed3d4c7249fe282593ca50a72fabe146689c20f9903f6cbe78a213bdc47f08e8";
const COMPAT_SIZE: u64 = 8_129_040;
const ARCHIVE_HASH: &str = "f1265e74875a186efdfbbbec7459a64e969033515e53cbc4d805f0a374f0a124";
const ARCHIVE_NAME: &str = "makemkv-bin-2.0.0.tar.gz";

/// The original archive beside the executable or in the package data folder.
fn bundled_archive() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let dir = exe.parent()?;
    [
        dir.join(ARCHIVE_NAME),
        dir.join("../share/mkvcraft").join(ARCHIVE_NAME),
        dir.join("../share/mkvcraft-personal").join(ARCHIVE_NAME),
    ]
    .into_iter()
    .find(|path| path.is_file())
}

pub fn install_bundled() -> Result<(), String> {
    install_compat(&bundled_archive().ok_or(
        "This installation has no bundled MakeMKV 2.0.0 archive. Pass the original Linux archive.",
    )?)
}

fn compat_path() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|h| h.is_absolute())
        .map(|home| home.join(".local/share/MKVCraft/helpers/2.0.0/makemkvcon"))
}

fn checked_file(path: &Path) -> Option<File> {
    verified(path, 0, SIZE, HASH)
}

fn verified(path: &Path, owner: u32, size: u64, hash_hex: &str) -> Option<File> {
    let mut file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file()
        || meta.uid() != owner
        || (owner != 0 && meta.mode() & 0o777 != 0o500)
        || meta.mode() & 0o6022 != 0
        || meta.mode() & 0o111 == 0
        || meta.len() != size
    {
        return None;
    }
    let mut hash = Sha256::new();
    if std::io::copy(&mut (&mut file).take(size + 1), &mut hash).ok()? != size
        || hex::encode(hash.finalize()) != hash_hex
    {
        return None;
    }
    Some(file)
}

fn compat_file(path: &Path) -> Option<File> {
    verified(path, unsafe { libc::geteuid() }, COMPAT_SIZE, COMPAT_HASH)
}

fn extract_compat(bytes: &[u8]) -> Result<Vec<u8>, String> {
    if hex::encode(Sha256::digest(bytes)) != ARCHIVE_HASH {
        return Err(
            "Expected the original MakeMKV 2.0.0 Linux binary archive. SHA-256 mismatch.".into(),
        );
    }
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(bytes).take(128 << 20));
    let err = "Cannot read the compatibility helper.";
    for entry in tar.entries().map_err(|_| err)? {
        let mut entry = entry.map_err(|_| err)?;
        if entry.path_bytes().as_ref() != b"makemkv-bin-2.0.0/bin/amd64/makemkvcon" {
            continue;
        }
        if !entry.header().entry_type().is_file() || entry.size() != COMPAT_SIZE {
            return Err(err.into());
        }
        let mut data = Vec::new();
        entry.read_to_end(&mut data).map_err(|_| err)?;
        if data.len() as u64 != COMPAT_SIZE || hex::encode(Sha256::digest(&data)) != COMPAT_HASH {
            return Err(err.into());
        }
        return Ok(data);
    }
    Err(err.into())
}

pub fn install_compat(archive: &Path) -> Result<(), String> {
    system_helper()?;
    let bytes = extract_compat(&firmware::bounded(archive, 32 << 20)?)?;
    let dest = compat_path().ok_or("Missing absolute home directory.")?;
    let parent = dest.parent().unwrap();
    let err = "Cannot install the compatibility diagnostic. Check the private helper folder.";
    fs::create_dir_all(parent).map_err(|_| err)?;
    if parent.canonicalize().map_err(|_| err)? != parent {
        return Err("Linked helper folder refused.".into());
    }
    if dest.try_exists().map_err(|_| err)? {
        let file =
            compat_file(&dest).ok_or("An unverified file exists. Nothing was overwritten.")?;
        return version(&file);
    }
    let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|_| err)?;
    tmp.write_all(&bytes)
        .and_then(|_| tmp.as_file().sync_all())
        .map_err(|_| err)?;
    tmp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o500))
        .map_err(|_| err)?;
    let path = tmp.into_temp_path();
    let file = compat_file(&path).ok_or(err)?;
    version(&file)?;
    path.persist_noclobber(dest).map_err(|_| err)?;
    Ok(())
}

fn system_helper() -> Result<File, String> {
    ["/usr/bin/makemkvcon", "/usr/local/bin/makemkvcon"]
        .iter()
        .find_map(|path| checked_file(Path::new(path)))
        .ok_or_else(|| INSTALL.into())
}

fn helper() -> Result<(File, &'static str), String> {
    let system = system_helper()?;
    if let Some(path) = compat_path() {
        if path.symlink_metadata().is_ok() {
            return compat_file(&path)
                .map(|f| (f, "2.0.0 compatibility"))
                .ok_or_else(|| {
                    "Compatibility helper verification failed. Restore the original file.".into()
                });
        }
    }
    Ok((system, "2.1.0"))
}

fn command(file: &File) -> Command {
    // Execute the same inode we hashed, even across a package-manager rename.
    let mut c = Command::new(format!("/proc/self/fd/{}", file.as_raw_fd()));
    c.arg0("makemkvcon")
        .current_dir("/")
        .stdin(Stdio::null())
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C");
    // MakeMKV reads the user's local SDF data.
    if let Some(home) = std::env::var_os("HOME").filter(|p| Path::new(p).is_absolute()) {
        c.env("HOME", home);
    }
    c.arg("f");
    c
}

/// Check the installed program and shared libraries without opening a device.
pub fn check_helper() -> Result<&'static str, String> {
    let (file, selected) = helper()?;
    version(&file)?;
    Ok(selected)
}

fn version(file: &File) -> Result<(), String> {
    let mut c = command(file);
    c.arg("--version");
    let version = firmware::read_command(c, 15)
        .map_err(|e| format!("Check MakeMKV's native libraries. {e}"))?;
    if !version
        .lines()
        .any(|line| line.trim() == "LibDriveIo/SdfTool version: 2.6")
    {
        return Err("Unexpected MakeMKV diagnostic version.".into());
    }
    Ok(())
}

fn device_command(file: &File, device: &str) -> Result<Command, String> {
    if !linux_drive::optical_name(device) {
        return Err("Select a Linux optical drive.".into());
    }
    let mut c = command(file);
    c.args(["-d", device, "--info"]);
    Ok(c)
}

use crate::firmware::parse_live as parse;
fn verify_device(d: &Drive) -> Result<(), String> {
    if !linux_drive::optical_name(&d.letter)
        || !linux_drive::drives().contains(d)
        || !fs::symlink_metadata(&d.letter)
            .is_ok_and(|m| linux_drive::matches_device(&d.letter, &m))
    {
        return Err("Optical drive changed or disconnected. Refresh and try again.".into());
    }
    Ok(())
}

pub fn libre(d: &Drive) -> Result<firmware::Libre, String> {
    verify_device(d)?;
    let (mut file, mut selected) = helper()?;
    let mut result = firmware::read_command(device_command(&file, &d.letter)?, 15);
    // Fall back once to the bundled 2.0.0 diagnostic when the package includes it.
    if selected == "2.1.0"
        && result.as_ref().is_err_and(|e| e.contains("SIGSEGV"))
        && install_bundled().is_ok()
    {
        verify_device(d)?;
        (file, selected) = helper()?;
        result = firmware::read_command(device_command(&file, &d.letter)?, 15);
    }
    let raw = result.map_err(|e| {
        if selected == "2.1.0" && e.contains("SIGSEGV") {
            "MakeMKV 2.1.0 crashed during the read-only query. Run --install-libredrive-helper to install the verified 2.0.0 diagnostic. Add the path to the original Linux archive if this installation has none. See docs/LINUX.md.".to_string()
        } else {
            format!("MakeMKV {selected} drive check failed. {e}")
        }
    })?;
    verify_device(d)?;
    match parse(&raw, &d.info.firmware) {
        Ok(r) => Ok(r),
        Err(original) => {
            // Accept a stale sysfs revision only when two independent live reports agree.
            let current = drivecraft::Backend::new()
                .inquiry_revision(&d.letter, &d.info.maker, &d.info.model)
                .map_err(|_| original.clone())?;
            verify_device(d)?;
            let r = parse(&raw, &current)?;
            if r.values[3].split('/').next() != Some(current.as_str()) {
                return Err(original);
            }
            Ok(r)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPORT: &str = "[Drive Specific SDF] Embedded Info Strings:\n8000:LibreDrive Information\n8013:Status\n8105:Enabled\n8001:Drive platform\n:RS8F01\n8003:Firmware version\n:1.01/ID72\n8006:BD raw data read\n8100:Yes\n";
    const IDENTIFICATION: &str = "[Identification SDF] Embedded Info Strings:\n8000:LibreDrive Information\n8013:Status\n8102:Possible, not yet enabled\n";

    #[test]
    fn reject_modified_compatibility_inputs() {
        assert!(extract_compat(b"not a publisher archive").is_err());
        let f = tempfile::NamedTempFile::new().unwrap();
        assert!(compat_file(f.path()).is_none());
        assert!(compat_file(Path::new("/usr/bin/true")).is_none());
        // Test binaries have no packaged archive beside them.
        assert!(bundled_archive().is_none());
        assert!(install_bundled().is_err());
    }
    #[test]
    fn firmware_name_does_not_replace_model_or_revision() {
        let input = REPORT.replace("8003:", "8015:Firmware name\n:PIONEER BDR-212T\n8003:");
        let report = parse(&input, "1.01").unwrap();
        assert_eq!(report.values[8], "PIONEER BDR-212T");
        assert_eq!(report.values[3], "1.01/ID72");
        assert_eq!(report.values[5], "Yes");
    }
    #[test]
    fn require_current_unambiguous_report() {
        for raw in [
            format!("{REPORT}{IDENTIFICATION}"),
            format!("{IDENTIFICATION}{REPORT}"),
        ] {
            let result = parse(&raw, "1.01").unwrap();
            assert_eq!(result.values[0], "Enabled");
            assert_eq!(result.values[5], "Yes");
        }
        assert!(parse(IDENTIFICATION, "").is_err());
        assert!(parse(&REPORT.replace("LibreDrive Information", "Other"), "").is_err());
        assert!(parse(REPORT, "1.02").is_err());
        assert!(parse(&format!("{REPORT}{REPORT}"), "1.01").is_err());
        assert!(parse(&format!("{REPORT}8013:Status\n8101:No"), "1.01").is_err());
        assert!(parse("", "").is_err());
        let possible = REPORT.replace("8105:Enabled", "8109:Possible (with patched firmware)");
        assert!(parse(&possible, "1.01").unwrap().values[0].starts_with("Possible"));
    }

    #[test]
    fn only_a_fixed_read_query_is_constructed() {
        let file = tempfile::tempfile().unwrap();
        let c = device_command(&file, "/dev/sr12").unwrap();
        assert_eq!(
            c.get_args().collect::<Vec<_>>(),
            ["f", "-d", "/dev/sr12", "--info"]
        );
        assert!(c
            .get_envs()
            .all(|(k, _)| k == "HOME" || k == "PATH" || k == "LC_ALL"));
        for bad in [
            "/dev/sda",
            "/dev/sr0/../sg0",
            "/dev/sr0 --help",
            "--info",
            "sr1",
        ] {
            assert!(device_command(&file, bad).is_err());
        }
        assert!(checked_file(Path::new("/bin/sh")).is_none());
        assert!(checked_file(Path::new("/usr/bin/true")).is_none());
        let (mut d, i, r) = firmware::example().unwrap();
        assert!(verify_device(&d).is_err());
        d.letter = "/dev/sr0".into();
        assert!(firmware::automatic_target(&d, &r).is_err());
        assert!(firmware::compatible(&d, i, &r).is_err());
    }

    #[test]
    #[ignore = "requires the pinned native MakeMKV installation, no drive access"]
    fn verified_helper_version() {
        check_helper().unwrap();
    }
}
