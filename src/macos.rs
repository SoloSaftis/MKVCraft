//! macOS desktop paths and mounted disc volumes. A filesystem mount may be
//! an image. It never establishes drive identity or grants raw device access.
use std::path::{Path, PathBuf};

pub fn support(home: &Path) -> Option<PathBuf> {
    home.is_absolute()
        .then(|| home.join("Library/Application Support"))
}

#[cfg(target_os = "macos")]
pub fn application_support() -> Option<PathBuf> {
    support(Path::new(&std::env::var_os("HOME")?))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Volume {
    pub path: PathBuf,
    device: String,
    pub format: String,
}

pub(crate) fn volume(device: &str, mount: &str, format: &str, read_only: bool) -> Option<Volume> {
    if !read_only || !matches!(format, "udf" | "cd9660") {
        return None;
    }
    let disk = device.strip_prefix("/dev/disk")?;
    if !disk
        .split('s')
        .all(|n| !n.is_empty() && n.len() <= 10 && n.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let name = mount.strip_prefix("/Volumes/")?;
    if matches!(name, "" | "." | "..") || name.contains('/') || name.chars().any(char::is_control) {
        return None;
    }
    Some(Volume {
        path: mount.into(),
        device: device.into(),
        format: format.to_ascii_uppercase(),
    })
}

#[cfg(target_os = "macos")]
pub fn mounted() -> Vec<Volume> {
    fn text(field: &[libc::c_char]) -> Option<&str> {
        // SAFETY: c_char and u8 have the same alignment and all byte values are valid.
        let bytes = unsafe { std::slice::from_raw_parts(field.as_ptr().cast::<u8>(), field.len()) };
        std::ffi::CStr::from_bytes_until_nul(bytes)
            .ok()?
            .to_str()
            .ok()
    }
    // Use a private bounded buffer. getmntinfo's shared storage is unsuitable
    // for concurrent UI, scan and refresh workers.
    let flags = libc::MNT_NOWAIT;
    // SAFETY: null requests only a count.
    let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, flags) };
    if !(1..=4096).contains(&count) {
        return vec![];
    }
    let capacity = count as usize + 16;
    let mut rows = Vec::<libc::statfs>::with_capacity(capacity);
    let size = capacity * std::mem::size_of::<libc::statfs>();
    // SAFETY: the buffer holds capacity complete records. Only expose the
    // number initialized by a successful call. Drop a truncated snapshot.
    unsafe {
        let n = libc::getfsstat(rows.as_mut_ptr(), size as libc::c_int, flags);
        if n < 0 || n as usize >= capacity {
            return vec![];
        }
        rows.set_len(n as usize);
    }
    let mut list: Vec<_> = rows
        .iter()
        .filter_map(|row| {
            volume(
                text(&row.f_mntfromname)?,
                text(&row.f_mntonname)?,
                text(&row.f_fstypename)?,
                row.f_flags & libc::MNT_RDONLY as u32 != 0,
            )
        })
        .collect();
    list.sort_by(|a, b| a.path.cmp(&b.path));
    list
}

impl Volume {
    pub fn belongs_to(&self, disk: &str) -> bool {
        self.device
            .strip_prefix("/dev/")
            .and_then(|v| v.strip_prefix(disk))
            .is_some_and(|tail| tail.is_empty() || tail.starts_with('s'))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "macos")]
    #[test]
    fn native_capacity_and_image_guards() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("New folder").join("Movie.mkv");
        assert!(crate::rip::free_space(&path).is_some());
        let file = dir.path().join("Test å.iso");
        std::fs::write(&file, [0; 2048]).unwrap();
        let link = dir.path().join("Link.iso");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert_eq!(crate::image::Image::open(&file).unwrap().len(), 2048);
        assert!(crate::image::Image::open(&link).is_err());
        assert!(crate::image::Image::open(dir.path()).is_err());
        assert!(crate::settings::videos_dir().ends_with("Movies"));
    }
    #[test]
    fn support_uses_absolute_home() {
        let home = Path::new(if cfg!(windows) {
            "C:/Users/Test User"
        } else {
            "/Users/Test User"
        });
        assert_eq!(
            support(home).unwrap(),
            home.join("Library").join("Application Support")
        );
        assert!(support(Path::new(".")).is_none());
    }
    #[test]
    fn mounted_media_are_not_raw_device_paths() {
        let v = volume("/dev/disk12s1", "/Volumes/Film å", "udf", true).unwrap();
        assert_eq!(v.path, Path::new("/Volumes/Film å"));
        assert_eq!(v.format, "UDF");
        assert!(volume("/dev/disk2", "/Volumes/CD", "cd9660", true).is_some());
        for device in [
            "/dev/disk",
            "/dev/disk1s",
            "/dev/disk1/..",
            "/dev/rdisk1",
            "//server",
        ] {
            assert!(volume(device, "/Volumes/Disc", "udf", true).is_none());
        }
        for path in [
            "/Volumes/",
            "/Volumes/..",
            "/Volumes/Disc/Extra",
            "/Volumes/a\nb",
            "/tmp/Movie",
        ] {
            assert!(volume("/dev/disk3", path, "udf", true).is_none());
        }
        assert!(volume("/dev/disk3", "/Volumes/A", "apfs", true).is_none());
        assert!(volume("/dev/disk3", "/Volumes/A", "udf", false).is_none());
    }
}
