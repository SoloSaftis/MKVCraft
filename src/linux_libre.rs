//! Read-only MakeMKV diagnostic for a currently enumerated Linux optical drive.
use crate::{firmware, linux_drive, source::Drive};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

// Unmodified bin/amd64/makemkvcon in the publisher's makemkv-bin-2.1.0 archive.
// See docs/LINUX.md for provenance. Never trust an arbitrary executable from PATH.
const HASH: &str = "bad11071a3600d7029276933c96c18b0731318ef6ce770fed7cf36c3c21df6dc";
const SIZE: u64 = 8_131_120;
const INSTALL: &str = "Install native MakeMKV 2.1.0 for Linux x86-64 with its libraries. No verified makemkvcon was found in /usr/bin or /usr/local/bin.";

fn checked_file(path: &Path) -> Option<File> {
    let mut file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file()
        || meta.uid() != 0
        || meta.mode() & 0o6022 != 0
        || meta.mode() & 0o111 == 0
        || meta.len() != SIZE
    {
        return None;
    }
    let mut hash = Sha256::new();
    if std::io::copy(&mut (&mut file).take(SIZE + 1), &mut hash).ok()? != SIZE
        || hex::encode(hash.finalize()) != HASH
    {
        return None;
    }
    Some(file)
}

fn helper() -> Result<File, String> {
    ["/usr/bin/makemkvcon", "/usr/local/bin/makemkvcon"]
        .iter()
        .find_map(|path| checked_file(Path::new(path)))
        .ok_or_else(|| INSTALL.into())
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
pub fn check_helper() -> Result<(), String> {
    let file = helper()?;
    let mut c = command(&file);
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

fn parse(text: &str, revision: &str) -> Result<firmware::Libre, String> {
    // Identification SDF can describe potential support and must never be
    // presented as live drive-specific evidence.
    let mut blocks = text
        .split("[Drive Specific SDF] Embedded Info Strings:")
        .skip(1);
    let block = blocks.next().ok_or(
        "No live LibreDrive report. Check drive permissions and MakeMKV's local SDF data.",
    )?;
    if blocks.next().is_some() {
        return Err("Ambiguous drive report. Refresh and try again.".into());
    }
    let section = block.split("\n[").next().unwrap_or_default();
    if !section
        .lines()
        .any(|s| s.trim() == "8000:LibreDrive Information")
        || section
            .lines()
            .filter(|s| s.trim().starts_with("8013:"))
            .count()
            != 1
    {
        return Err("Missing or conflicting LibreDrive status.".into());
    }
    let report = firmware::parse_info(&format!("Embedded Info Strings:{section}"))?;
    let version = report.values[3]
        .split('/')
        .next()
        .unwrap_or_default()
        .trim();
    if !revision.is_empty() && !version.is_empty() && version != revision {
        return Err(
            "Firmware revision differs from the selected drive. Refresh and try again.".into(),
        );
    }
    Ok(report)
}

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
    let file = helper()?;
    let raw = firmware::read_command(device_command(&file, &d.letter)?, 15).map_err(|e| {
        format!("Linux drive check failed. Check MakeMKV libraries and optical device access. {e}")
    })?;
    verify_device(d)?;
    parse(&raw, &d.info.firmware)
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPORT: &str = "[Drive Specific SDF] Embedded Info Strings:\n8000:LibreDrive Information\n8013:Status\n8105:Enabled\n8001:Drive platform\n:RS8F01\n8003:Firmware version\n:1.01/ID72\n8006:BD raw data read\n8100:Yes\n";
    const IDENTIFICATION: &str = "[Identification SDF] Embedded Info Strings:\n8000:LibreDrive Information\n8013:Status\n8102:Possible, not yet enabled\n";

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
