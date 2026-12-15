//! Local grants are fixed by the launching process. Tool input cannot expand them.
use crate::{source, vfs};
use std::{
    fs,
    path::{Component, Path, PathBuf},
};

#[derive(Default, Debug)]
pub struct Access {
    pub input: Option<PathBuf>,
    pub output: Option<PathBuf>,
    pub optimizer: bool,
    pub drives: bool,
    pub tray: bool,
    pub network: bool,
    pub ui: bool,
}

pub const USAGE: &str = "MKVCraft --mcp [--input DIR] [--output DIR] [--allow-optimizer] [--allow-drives] [--allow-tray] [--allow-ui] [--allow-network]";

impl Access {
    pub fn parse(args: &[String]) -> Result<Self, String> {
        let mut a = Self::default();
        let mut iter = args.iter();
        while let Some(arg) = iter.next() {
            match arg.as_str() {
                "--input" | "--output" => {
                    let root = Path::new(iter.next().ok_or(USAGE)?);
                    if !root.is_absolute() || !root.is_dir() {
                        return Err("MCP folders must be existing absolute directories.".into());
                    }
                    let canonical = root
                        .canonicalize()
                        .map_err(|_| "Cannot resolve MCP folder.")?;
                    if canonical.parent().is_none() {
                        return Err("Choose a dedicated folder, not a volume root.".into());
                    }
                    let slot = if arg == "--input" {
                        &mut a.input
                    } else {
                        &mut a.output
                    };
                    if slot.replace(canonical).is_some() {
                        return Err("Duplicate folder grant.".into());
                    }
                }
                "--allow-optimizer" => a.optimizer = true,
                "--allow-drives" => a.drives = true,
                "--allow-tray" => {
                    a.tray = true;
                    a.drives = true;
                }
                "--allow-ui" => a.ui = true,
                "--allow-network" => a.network = true,
                _ => return Err(USAGE.into()),
            }
        }
        if let (Some(i), Some(o)) = (&a.input, &a.output) {
            if i.starts_with(o) || o.starts_with(i) {
                return Err("Use separate input and output folders.".into());
            }
        }
        Ok(a)
    }

    pub fn read(&self, name: &str) -> Result<PathBuf, String> {
        let root = self
            .input
            .as_ref()
            .ok_or("File access requires --input DIR.")?;
        let mut path = root.clone();
        if name != "." {
            if name.is_empty()
                || name.len() > 2048
                || name.split(['/', '\\']).any(|s| !valid_name(s))
            {
                return Err("Use a relative name within the input folder.".into());
            }
            for part in name.split(['/', '\\']) {
                path.push(part);
                let meta = fs::symlink_metadata(&path)
                    .map_err(|_| "Input does not exist or cannot be read.")?;
                if vfs::is_link(&meta) || !(meta.is_file() || meta.is_dir()) {
                    return Err("Links and special files are blocked.".into());
                }
            }
        }
        let actual = path.canonicalize().map_err(|_| "Cannot resolve input.")?;
        if !actual.starts_with(root) {
            return Err("Input outside configured folder.".into());
        }
        Ok(actual)
    }

    pub fn drive(&self, id: &str) -> Result<source::Drive, String> {
        if !self.drives {
            return Err("Optical drive access requires --allow-drives.".into());
        }
        source::optical_drives()
            .into_iter()
            .find(|d| d.letter.eq_ignore_ascii_case(id))
            .ok_or_else(|| "Use a currently detected optical drive ID from drives.".into())
    }

    pub fn media(&self, name: &str) -> Result<PathBuf, String> {
        if let Some(id) = name.strip_prefix("drive:") {
            let drive = self.drive(id)?;
            #[cfg(target_os = "macos")]
            return Ok(drive.root);
            #[cfg(not(target_os = "macos"))]
            return Ok(drive.letter.into());
        }
        let path = self.read(name)?;
        if path.is_dir() {
            // The interactive picker can walk up from BDMV/STREAM or PLAYLIST.
            // Require a disc root here so it never walks above the grant.
            if path.file_name().is_some_and(|s| {
                ["BDMV", "STREAM", "PLAYLIST"]
                    .iter()
                    .any(|n| s.eq_ignore_ascii_case(n))
            }) {
                return Err("Choose the disc folder containing BDMV.".into());
            }
            let meta = fs::symlink_metadata(path.join("BDMV"))
                .map_err(|_| "Expected a disc folder containing BDMV.")?;
            if !meta.is_dir() || vfs::is_link(&meta) {
                return Err("Invalid BDMV directory.".into());
            }
        } else if !["ts", "m2t", "mts", "m2ts", "iso", "img", "udf"]
            .iter()
            .any(|ext| {
                path.extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case(ext))
            })
        {
            return Err("Expected a transport stream, disc image or disc folder.".into());
        }
        Ok(path)
    }

    /// New, single-component destinations keep existing files out of the write path.
    pub fn create(&self, name: &str) -> Result<PathBuf, String> {
        let root = self
            .output
            .as_ref()
            .ok_or("Writing requires --output DIR.")?;
        if !valid_name(name) || name.starts_with('.') {
            return Err("Use one new folder name, without separators.".into());
        }
        if root.canonicalize().as_ref().ok() != Some(root) {
            return Err("Output folder changed.".into());
        }
        let dest = root.join(name);
        fs::create_dir(&dest)
            .map_err(|_| "Could not create a new output folder. Choose an unused name.")?;
        Ok(dest)
    }
}

fn valid_name(s: &str) -> bool {
    s.len() <= 240
        && matches!(Path::new(s).components().next(), Some(Component::Normal(_)))
        && crate::rip::safe_backup_name(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn grants_reject_escapes_overlaps_and_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().display().to_string();
        assert!(Access::parse(&[
            "--input".into(),
            path.clone(),
            "--output".into(),
            path.clone()
        ])
        .is_err());
        let a = Access::parse(&["--output".into(), path]).unwrap();
        for name in [
            "",
            ".",
            "..",
            "../bad",
            "sub/f",
            r"sub\f",
            "key:ads",
            "NUL.txt",
            "D:",
            "a.",
            r"\\server\share",
        ] {
            assert!(a.create(name).is_err(), "{name}");
        }
        a.create("OK").unwrap();
        assert!(a.create("OK").is_err());
        assert!(a.read("OK").is_err());
        assert!(Access::default().drive("D:").is_err());
    }
}
