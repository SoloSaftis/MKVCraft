//! Typed optical snapshots. Only the native enumerator supplies device nodes.
//! A mount, image path or remembered selector cannot authorize a raw read.
use crate::{
    macos::Volume,
    source::{Drive, DriveInfo, Media},
};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub struct Optical {
    pub drive: Drive,
    pub disk: Option<String>,
    pub mount: Option<PathBuf>,
}
pub fn selector(s: &str) -> bool {
    s.strip_prefix("mac-").is_some_and(|v| {
        v.len() == 16 && v.bytes().all(|b| b.is_ascii_hexdigit()) && v != "0000000000000000"
    })
}
pub fn whole_disk(s: &str) -> bool {
    s.strip_prefix("disk")
        .is_some_and(|n| !n.is_empty() && n.len() <= 10 && n.bytes().all(|c| c.is_ascii_digit()))
}
pub fn source_id(path: &Path) -> Option<&str> {
    let (s, media) = path
        .to_str()?
        .strip_prefix("/dev/mkvcraft/")?
        .split_once('/')?;
    (selector(s) && media.len() == 16 && media.bytes().all(|b| b.is_ascii_hexdigit())).then_some(s)
}
pub fn snapshot(
    id: u64,
    info: DriveInfo,
    medium: Option<(u64, String, Media)>,
    volumes: &[Volume],
) -> Option<Optical> {
    if id == 0 {
        return None;
    }
    let letter = format!("mac-{id:016x}");
    let (generation, disk, media) = match medium {
        Some((generation, disk, media)) if generation > 0 && whole_disk(&disk) => {
            (generation, Some(disk), media)
        }
        Some(_) => return None,
        None => (0, None, Media::Unknown),
    };
    let mounted = disk.as_ref().and_then(|disk| {
        let mut matches = volumes.iter().filter(|v| v.belongs_to(disk));
        let one = matches.next()?;
        matches.next().is_none().then_some(one)
    });
    let mount = mounted.map(|v| v.path.clone());
    let drive = Drive {
        root: format!("/dev/mkvcraft/{letter}/{generation:016x}").into(),
        letter,
        info,
        has_disc: mount.is_some(),
        media,
        media_name: String::new(),
        file_system: mounted.map(|v| v.format.clone()).unwrap_or_default(),
        label: mount
            .as_ref()
            .and_then(|m| m.file_name())
            .map(|v| v.to_string_lossy().into_owned())
            .unwrap_or_default(),
    };
    Some(Optical { drive, disk, mount })
}
pub fn selected(list: Vec<Optical>, id: &str) -> Result<Optical, String> {
    let mut matches = list.into_iter().filter(|x| x.drive.letter == id);
    let first = matches
        .next()
        .ok_or("Optical drive disconnected. Refresh and select it again.")?;
    if matches.next().is_some() {
        return Err("Ambiguous optical device.".into());
    }
    Ok(first)
}
// Mount discovery alone must never turn a folder request into raw access.
pub fn mounted_source(list: Vec<Optical>, path: &Path) -> Result<Option<Optical>, String> {
    let mut hits = list
        .into_iter()
        .filter(|item| item.mount.as_deref() == Some(path));
    let first = hits.next();
    if hits.next().is_some() {
        return Err("Multiple optical drives claim this volume.".into());
    }
    Ok(first)
}

#[cfg(target_os = "macos")]
pub fn guarded_folder(item: Optical) -> Result<crate::source::Source, String> {
    let dir = item
        .mount
        .as_ref()
        .ok_or("The disc is no longer mounted.")?;
    if current(&item.drive.root)? != item {
        return Err("Disc changed during opening.".into());
    }
    let source = Mounted {
        token: item.drive.root.clone(),
        files: crate::vfs::OsFs::new(dir, item.drive.label.clone()),
        unchanged: move || current(&item.drive.root).as_ref() == Ok(&item),
    };
    Ok(crate::source::Source::Disc(std::sync::Arc::new(source)))
}

pub fn capacity(block: u32, count: u64) -> Option<u64> {
    if block != 2048 || count == 0 {
        return None;
    }
    count.checked_mul(block.into())
}
#[cfg(target_os = "macos")]
pub fn current(path: &Path) -> Result<Optical, String> {
    let id = source_id(path).ok_or("Invalid optical selection.")?;
    let item = selected(crate::mac_native::list(), id)?;
    if item.drive.root != path || item.disk.is_none() {
        return Err("Media absent or changed. Select the disc again.".into());
    }
    Ok(item)
}
// Keep a mounted optical source bound to the original media generation even
// when Finder reuses the same volume name for a different disc.
pub struct Mounted<F> {
    pub token: PathBuf,
    pub files: crate::vfs::OsFs,
    pub unchanged: F,
}
impl<F: Fn() -> bool + Send + Sync> crate::vfs::DiscFs for Mounted<F> {
    fn list(&self, path: &str) -> std::io::Result<Vec<crate::vfs::DirEntry>> {
        if !(self.unchanged)() {
            return Err(std::io::Error::other("Optical media changed."));
        }
        let entries = self.files.list(path)?;
        if !(self.unchanged)() {
            return Err(std::io::Error::other(
                "Optical media changed during directory read.",
            ));
        }
        Ok(entries)
    }
    fn open(&self, path: &str) -> std::io::Result<Box<dyn crate::vfs::ReadSeek>> {
        if !(self.unchanged)() {
            return Err(std::io::Error::other("Optical media changed."));
        }
        let file = self.files.open(path)?;
        if !(self.unchanged)() {
            return Err(std::io::Error::other(
                "Optical media changed during file open.",
            ));
        }
        Ok(file)
    }
    fn label(&self) -> String {
        self.files.label()
    }
    fn describe(&self) -> String {
        self.token.display().to_string()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn folder_requests_bind_only_unique_optical_mounts() {
        let path = Path::new("/Volumes/Film");
        let volume = crate::macos::volume("/dev/disk3s1", "/Volumes/Film", "udf", true).unwrap();
        let item = snapshot(
            1,
            DriveInfo::default(),
            Some((2, "disk3".into(), Media::BluRay)),
            &[volume],
        )
        .unwrap();
        assert_eq!(
            mounted_source(vec![item.clone()], path).unwrap().as_ref(),
            Some(&item)
        );
        assert!(mounted_source(vec![item.clone(), item], path).is_err());
        assert!(mounted_source(vec![], path).unwrap().is_none());
    }
    #[test]
    fn mounted_source_rejects_volume_reuse() {
        use crate::vfs::{DiscFs, OsFs};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("clip.m2ts"), b"test").unwrap();
        let calls = AtomicUsize::new(0);
        let mount = Mounted {
            token: "example".into(),
            files: OsFs::new(dir.path(), "Disc".into()),
            unchanged: || calls.fetch_add(1, Ordering::Relaxed) < 3,
        };
        assert_eq!(mount.list("").unwrap().len(), 1);
        assert!(mount.open("clip.m2ts").is_err());
        assert!(mount.list("").is_err());
    }
    #[test]
    fn identity_survives_disc_change_but_source_expires() {
        let make = |m| snapshot(52, DriveInfo::default(), m, &[]).unwrap();
        let empty = make(None);
        let a = make(Some((1, "disk3".into(), Media::BluRay)));
        let b = make(Some((2, "disk3".into(), Media::BluRay)));
        assert_eq!(source_id(&a.drive.root), Some(empty.drive.letter.as_str()));
        assert_ne!(a.drive.root, b.drive.root);
        assert!(!empty.drive.disc_present() && a.drive.disc_present());
        assert!(selected(vec![a.clone(), b.clone()], &a.drive.letter).is_err());
        assert!(selected(vec![], &b.drive.letter).is_err());
        assert!(!selector("/dev/disk0"));
        assert!(source_id(Path::new("/dev/mkvcraft/mac-0000000000000001/../../disk0")).is_none());
    }
    #[test]
    fn mount_is_unique_and_whole_device_only() {
        let vols = |node| crate::macos::volume(node, "/Volumes/Film", "udf", true).unwrap();
        let make = |disk: &str, v: &[Volume]| {
            snapshot(
                45,
                DriveInfo::default(),
                Some((7, disk.into(), Media::Dvd)),
                v,
            )
        };
        let list = [vols("/dev/disk30"), vols("/dev/disk3s1")];
        assert!(make("disk3", &list[..1]).unwrap().mount.is_none());
        assert_eq!(make("disk3", &list).unwrap().drive.label, "Film");
        assert!(make("disk3", &[vols("/dev/disk3s1"), vols("/dev/disk3s2")])
            .unwrap()
            .mount
            .is_none());
        for bad in ["disk", "disk1s1", "rdisk1", "disk1/../disk0", "/dev/disk2"] {
            assert!(make(bad, &[]).is_none());
        }
        assert_eq!(capacity(2048, 20), Some(40960));
        assert_eq!(capacity(512, 20), None);
        assert_eq!(capacity(2048, u64::MAX), None);
    }
}
