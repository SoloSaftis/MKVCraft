//! DriveCraft native optical firmware engine. Hardware qualification is separate from file checks.
mod archive;
mod capture;
mod device;
mod drive;
mod library;
mod platform;
pub mod progress;
#[cfg(test)]
mod simulation;
mod update;
mod vendor;
pub use vendor::{TransferStatus, Validation};

pub use device::{Backend, Capture, Current, Mode, Operation, Outcome, Update};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

pub const MAX_INPUT: usize = 64 << 20;
pub const IMAGE_SIZE: usize = 2 << 20;
const CATALOG_HASH: &str = "67e055f2eb908ecfb818dada5f4d667f6a926c91f64418acebee95ced476f500";

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}
fn hash(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn open_input(path: impl AsRef<Path>) -> io::Result<File> {
    let mut options = File::options();
    options.read(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1);
    }
    options.open(path)
}

fn bounded(path: impl AsRef<Path>, limit: usize) -> io::Result<Vec<u8>> {
    let file = open_input(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > limit as u64 {
        return Err(bad("Expected a regular file within the size limit"));
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(bad("File exceeds the size limit"));
    }
    Ok(bytes)
}

pub fn format_size(n: usize) -> String {
    match n {
        0..1024 => format!("{n} B"),
        1024..1048576 if n.is_multiple_of(1024) => format!("{} KiB", n / 1024),
        1024..1048576 => format!("{:.1} KiB", n as f64 / 1024.),
        _ if n.is_multiple_of(1048576) => format!("{} MiB", n >> 20),
        _ => format!("{:.2} MiB", n as f64 / 1048576.),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaTek {
    pub chipset: String,
    pub banner: String,
    pub identity: Option<String>,
    pub vendor: String,
    pub model: String,
    pub revision: String,
    pub date: String,
    pub mirrored_boot: bool,
    /// Inclusive ranges from the image. These have not been authenticated.
    pub regions: Vec<(u32, u32)>,
    pub valid_table_layout: bool,
}

fn field(data: &[u8]) -> String {
    data.iter()
        .take_while(|&&b| b != 0)
        .filter(|b| b.is_ascii_graphic() || **b == b' ')
        .map(|&b| char::from(b))
        .collect::<String>()
        .trim()
        .to_owned()
}
impl MediaTek {
    fn parse(b: &[u8]) -> Option<Self> {
        if b.len() != IMAGE_SIZE || !matches!(&b[0x3000..0x3006], b"MT1939" | b"MT1959") {
            return None;
        }
        let mut regions = Vec::new();
        let mut valid = true;
        for row in b[0x10400..0x105c0].as_chunks::<28>().0 {
            let num = |i| u32::from_le_bytes(row[i..i + 4].try_into().unwrap());
            match num(0) {
                u32::MAX => (),
                1 if num(4) <= num(8) && num(8) < IMAGE_SIZE as u32 => {
                    regions.push((num(4), num(8)))
                }
                _ => valid = false,
            }
        }
        let d = &b[0x1ec000..];
        Some(Self {
            chipset: field(&b[0x3000..0x3006]),
            banner: field(&b[0x3000..0x3020]),
            identity: b
                .windows(10)
                .find(|w| w.starts_with(b"MTEKMT19") && w[8..].iter().all(u8::is_ascii_digit))
                .map(field),
            vendor: field(&d[..8]),
            model: field(&d[8..24]),
            revision: field(&d[24..28]),
            date: field(&d[28..36]),
            mirrored_boot: b[..1024] == b[0x10000..0x10400],
            valid_table_layout: valid && !regions.is_empty(),
            regions,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Component {
    pub name: String,
    pub size: usize,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Format {
    Unknown,
    MediaTek {
        image: Box<MediaTek>,
        intermediate: Option<Box<MediaTek>>,
    },
    /// Filename-based inventory only. The backend must decode and validate these.
    PioneerCandidate,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub sha256: String,
    pub size: usize,
    pub format: Format,
    pub components: Vec<Component>,
}

/// An immutable byte snapshot. The writer uses the same bytes that were inspected.
pub struct Firmware {
    bytes: Vec<u8>,
    report: Report,
}
impl Firmware {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        Self::from_bytes(bounded(path, MAX_INPUT)?)
    }
    pub fn from_bytes(bytes: Vec<u8>) -> io::Result<Self> {
        if bytes.len() > MAX_INPUT {
            return Err(bad("Input exceeds 64 MiB"));
        }
        let mut report = Report {
            sha256: hash(&bytes),
            size: bytes.len(),
            format: Format::Unknown,
            components: Vec::new(),
        };
        if let Some(image) = MediaTek::parse(&bytes) {
            report.format = Format::MediaTek {
                image: Box::new(image),
                intermediate: None,
            };
        } else if bytes.get(257..262) == Some(b"ustar") {
            archive::inspect(&bytes, &mut report)?;
        }
        Ok(Self { bytes, report })
    }
    pub fn report(&self) -> &Report {
        &self.report
    }

    /// Match a publisher file, standalone BIN or exact rewrap against MKVCraft's pinned
    /// inventory. The returned record does not imply the drive can use the file.
    pub fn identify(&self, catalog: &Catalog) -> Option<Identity> {
        let hash = &self.report.sha256;
        // Only extend trust from a known raw hash to our exact TAR encoding.
        // This also checks padding and any additional data after the TAR end.
        let raw = if !matches!(self.report.format, Format::MediaTek { .. }) {
            None
        } else if self.report.components.is_empty() {
            Some(hash)
        } else if let [bin, _] = &self.report.components[..]
            && bin.name == "firmware.bin"
            && bin.size == IMAGE_SIZE
            && archive::encode(self.bytes.get(512..512 + IMAGE_SIZE)?, &bin.sha256).ok()?
                == self.bytes
        {
            Some(&bin.sha256)
        } else {
            None
        };
        catalog.0.lines().find_map(|line| {
            let fields: [&str; 11] = line.split('\t').collect::<Vec<_>>().try_into().ok()?;
            let [
                tar,
                size,
                family,
                maker,
                model,
                revision,
                platform,
                _,
                _,
                bin,
                _,
            ] = fields;
            if (tar == hash && size.parse::<usize>().ok()? == self.bytes.len())
                || raw.is_some_and(|h| bin == h)
            {
                Some(Identity {
                    family: family.into(),
                    maker: maker.into(),
                    model: model.into(),
                    revision: revision.into(),
                    platform: platform.into(),
                })
            } else {
                None
            }
        })
    }

    /// Package a standalone BIN listed in the reviewed MKVCraft inventory.
    pub fn package_catalogued(
        &self,
        catalog: &Catalog,
        output: impl AsRef<Path>,
    ) -> io::Result<()> {
        self.identify(catalog)
            .ok_or_else(|| bad("No matching file in the catalog"))?;
        self.pack(output.as_ref())
    }

    /// Pack only a reviewed standalone image whose SHA-256 came from a trusted
    /// source outside the supplied file. Never use the file's self-reported digest.
    pub fn package_known(&self, expected_sha256: &str, output: impl AsRef<Path>) -> io::Result<()> {
        if !self.report.sha256.eq_ignore_ascii_case(expected_sha256) {
            return Err(bad("Image does not match the trusted SHA-256"));
        }
        self.pack(output.as_ref())
    }
    pub(crate) fn pack(&self, output: &Path) -> io::Result<()> {
        let Format::MediaTek { image, .. } = &self.report.format else {
            return Err(bad("Expected a MediaTek image"));
        };
        if !self.report.components.is_empty() || image.mirrored_boot || !image.valid_table_layout {
            return Err(bad(
                "Expected a standalone image with a stored boot page and valid region layout",
            ));
        }
        archive::write(&self.bytes, &self.report.sha256, output)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub family: String,
    pub maker: String,
    pub model: String,
    pub revision: String,
    pub platform: String,
}

/// Pass MKVCraft's reviewed catalog for names and metadata. Only Pioneer
/// release digests are built in for offline integrity checks.
#[derive(Debug)]
pub struct Catalog(String);
impl Catalog {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        Self::from_bytes(&bounded(path, 2 << 20)?)
    }
    pub fn from_bytes(bytes: &[u8]) -> io::Result<Self> {
        if bytes.len() > 2 << 20 || hash(bytes) != CATALOG_HASH {
            return Err(bad("Unrecognized MKVCraft catalog revision"));
        }
        Ok(Self(
            String::from_utf8(bytes.to_vec()).map_err(|_| bad("Invalid catalog encoding"))?,
        ))
    }
}
