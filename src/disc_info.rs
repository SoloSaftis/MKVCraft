//! Independent read-only media metadata. Never infer disc flags from drive capabilities.
use crate::{
    source::{Drive, Media},
    udf::UdfFs,
    vfs::DiscFs,
};
#[derive(Default, Debug)]
pub struct Details {
    pub rows: Vec<(&'static str, String)>,
    pub drive_flags: Option<u8>,
    pub protection: String,
}
fn prefix<const N: usize>(fs: &dyn DiscFs, path: &str) -> Option<[u8; N]> {
    let mut data = [0; N];
    fs.open(path).ok()?.read_exact(&mut data).ok()?;
    Some(data)
}
fn protection(b: [u8; 12]) -> Option<String> {
    if b[..4] != [0x10, 0, 0, 12] {
        return None;
    }
    let kind = match u32::from_be_bytes(b[4..8].try_into().ok()?) {
        0x48141003 => "AACS 2.0",
        0x48151003 => "AACS 2.1",
        0x00041003 => "AACS",
        _ => return None,
    };
    Some(format!(
        "{kind} v{}",
        u32::from_be_bytes(b[8..].try_into().ok()?)
    ))
}
fn physical(data: &[u8]) -> Option<(&'static str, u8)> {
    if data.get(4..7)? != b"DI\x01" {
        return None;
    }
    let kind = match data.get(12..15)? {
        b"BDU" => "BD-ROM UHD",
        b"BDO" => "BD-ROM",
        b"BDR" => "BD-R",
        b"BDW" => "BD-RE",
        _ => return None,
    };
    let layers = data.get(16)? >> 4;
    (1..=4).contains(&layers).then_some((kind, layers))
}
pub fn read(d: &Drive) -> Details {
    let mut result = Details::default();
    if !d.disc_present() {
        return result;
    }
    let (config, di) = drivecraft::Backend::new()
        .media_headers(&d.letter)
        .unwrap_or_default();
    let mut info = crate::source::DriveInfo::default();
    crate::source::read_features(&config, &mut info);
    result.drive_flags = info.protection.map(|p| p.flags);
    let profile = config
        .get(6..8)
        .map(|b| Media::from_profile(u16::from_be_bytes([b[0], b[1]])).1)
        .filter(|s| !s.is_empty())
        .unwrap_or(&d.media_name);
    let rows = &mut result.rows;
    if !profile.is_empty() {
        rows.push(("Profile", profile.into()))
    }
    if let Some((kind, count)) = physical(&di) {
        rows.push(("Disc type", kind.into()));
        rows.push(("Layers", count.to_string()));
    }
    if d.media == Media::Cd || d.file_system == "ISO9660" {
        return result;
    }
    #[cfg(windows)]
    let device = std::path::PathBuf::from(format!(r"\\.\{}", d.letter));
    #[cfg(not(windows))]
    let device = &d.root;
    let Ok(fs) = UdfFs::open(device.as_path()) else {
        return result;
    };
    let label: String = fs
        .label()
        .chars()
        .filter(|c| !c.is_control())
        .take(128)
        .collect();
    if !label.is_empty() {
        rows.insert(0, ("Label", label));
    }
    if let Some(stamp) = &fs.recorded {
        rows.push(("Timestamp", stamp.clone()))
    }
    if let Some(bytes) = fs.volume_bytes {
        rows.push((
            "UDF capacity",
            format!(
                "{:.2} GiB  ({:.2} GB)",
                bytes as f64 / 1073741824.,
                bytes as f64 / 1e9
            ),
        ));
    }
    if let Some(text) = prefix(&fs, "AACS/MKB_RO.inf").and_then(protection) {
        result.protection = text.clone();
        rows.push(("Protection", text));
    } else if fs.exists("AACS/MKB_RO.inf") || fs.exists("AACS/Unit_Key_RO.inf") {
        result.protection = "AACS detected".into();
        rows.push(("Protection", result.protection.clone()))
    }
    if let Some([0x10, flags]) = prefix(&fs, "AACS/Content000.cer") {
        rows.push(("Disc bus flags", format!("{flags:02X}")))
    }
    result
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn headers() {
        assert_eq!(
            protection([16, 0, 0, 12, 72, 20, 16, 3, 0, 0, 0, 20]).as_deref(),
            Some("AACS 2.0 v20")
        );
        assert!(protection([0; 12]).is_none());
        let mut h = [0; 17];
        h[4..7].copy_from_slice(b"DI\x01");
        h[12..15].copy_from_slice(b"BDU");
        h[16] = 0x31;
        assert_eq!(physical(&h), Some(("BD-ROM UHD", 3)));
        for i in 0..17 {
            assert!(physical(&h[..i]).is_none())
        }
        h[16] = 0xf0;
        assert!(physical(&h).is_none());
    }
}
