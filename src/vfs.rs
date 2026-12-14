//! A small read-only file system interface, so the disc reader works the same way on a
//! folder, a drive letter or an image file.

use std::fs;
use std::io::{self, Read, Seek};
use std::path::{Path, PathBuf};

/// Anything a disc file can be read from.
pub trait ReadSeek: Read + Seek + Send {}
impl<T: Read + Seek + Send> ReadSeek for T {}

#[derive(Clone, Debug)]
pub struct DirEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
}

/// Paths use `/` and are relative to the disc root (`""` is the root). Names are matched
/// without regard to case, as disc players do.
pub trait DiscFs: Send + Sync {
    fn list(&self, path: &str) -> io::Result<Vec<DirEntry>>;
    fn open(&self, path: &str) -> io::Result<Box<dyn ReadSeek>>;
    /// The volume label, when the source has one.
    fn label(&self) -> String;
    /// A line for the log and the info panel, such as the folder or image path.
    fn describe(&self) -> String;
    /// Video reads include validation and decryption of protected units.
    fn decrypted(&self) -> bool {
        false
    }

    /// Whether a path exists. Used by the udf_ls example.
    #[allow(dead_code)]
    fn exists(&self, path: &str) -> bool {
        self.entry(path).is_some()
    }

    fn entry(&self, path: &str) -> Option<DirEntry> {
        let path = path.trim_matches('/');
        if path.is_empty() {
            return Some(DirEntry {
                name: String::new(),
                is_dir: true,
                size: 0,
            });
        }
        let (parent, name) = match path.rfind('/') {
            Some(i) => (&path[..i], &path[i + 1..]),
            None => ("", path),
        };
        self.list(parent)
            .ok()?
            .into_iter()
            .find(|e| e.name.eq_ignore_ascii_case(name))
    }

    fn size(&self, path: &str) -> io::Result<u64> {
        self.entry(path)
            .map(|e| e.size)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, path.to_string()))
    }

    fn read_all(&self, path: &str, limit: u64) -> io::Result<Vec<u8>> {
        let mut f = self.open(path)?;
        let mut out = Vec::new();
        f.as_mut().take(limit).read_to_end(&mut out)?;
        Ok(out)
    }
}

/// A folder (or a drive letter) on the computer.
pub struct OsFs {
    root: PathBuf,
    label: String,
}

/// A junction can point outside a source or destination just like a symlink.
pub fn is_link(md: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        md.is_symlink()
    }
}

impl OsFs {
    pub fn new(root: &Path, label: String) -> Self {
        Self {
            // A bare relative file name has an empty parent, which read_dir rejects.
            root: if root.as_os_str().is_empty() {
                PathBuf::from(".")
            } else {
                root.to_path_buf()
            },
            label,
        }
    }

    /// Finds the real path of `path` below the root, matching each part without regard to case.
    fn resolve(&self, path: &str) -> io::Result<PathBuf> {
        let mut cur = self.root.clone();
        for part in path.split('/').filter(|p| !p.is_empty()) {
            if part == "." || part == ".." || part.contains('\\') || part.contains(':') {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "bad path"));
            }
            let direct = cur.join(part);
            if let Ok(md) = fs::symlink_metadata(&direct) {
                if is_link(&md) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "link inside disc folder",
                    ));
                }
                cur = direct;
                continue;
            }
            let mut found = None;
            for e in fs::read_dir(&cur)? {
                let e = e?;
                if e.file_name().to_string_lossy().eq_ignore_ascii_case(part) {
                    if is_link(&e.metadata()?) {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "link inside disc folder",
                        ));
                    }
                    found = Some(e.path());
                    break;
                }
            }
            cur = found.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, path.to_string()))?;
        }
        Ok(cur)
    }
}

impl DiscFs for OsFs {
    fn list(&self, path: &str) -> io::Result<Vec<DirEntry>> {
        let dir = self.resolve(path)?;
        let mut out = Vec::new();
        for e in fs::read_dir(dir)? {
            let e = e?;
            // Silently skipping an inaccessible entry would report an incomplete backup as complete.
            let md = e.metadata()?;
            if is_link(&md) || !(md.is_file() || md.is_dir()) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("Cannot copy a link or special file: {}", e.path().display()),
                ));
            }
            let name = e.file_name().into_string().map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "Unreadable file name on source")
            })?;
            out.push(DirEntry {
                name,
                is_dir: md.is_dir(),
                size: if md.is_dir() { 0 } else { md.len() },
            });
        }
        out.sort_by_cached_key(|e| e.name.to_ascii_uppercase());
        Ok(out)
    }

    fn open(&self, path: &str) -> io::Result<Box<dyn ReadSeek>> {
        Ok(Box::new(fs::File::open(self.resolve(path)?)?))
    }

    fn label(&self) -> String {
        self.label.clone()
    }

    fn describe(&self) -> String {
        self.root.display().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_file_name_uses_current_directory() {
        let parent = Path::new("clip.ts").parent().unwrap();
        let fs = OsFs::new(parent, String::new());
        assert_eq!(fs.root, Path::new("."));
        assert!(fs.open("Cargo.toml").is_ok());
    }
}
