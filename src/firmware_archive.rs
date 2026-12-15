//! Read the publisher's full archive without extracting paths, links or executable helpers.
use crate::firmware::{catalog, Image};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    io::{Read, Write},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

const ARCHIVE_URL: &str = "https://freemkv.org/fw/latest.tar.gz";
const MAX_COMPRESSED: u64 = 2_000_000_000;
const MAX_EXPANDED: u64 = 2_500_000_000;

pub fn download(
    dir: &Path,
    stop: &AtomicBool,
    progress: impl Fn(usize, usize),
) -> Result<String, String> {
    if stop.load(Ordering::Relaxed) {
        return Err("Stopped before downloading.".into());
    }
    let client = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .https_only(true)
            .max_redirects(0)
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_recv_response(Some(Duration::from_secs(30)))
            .timeout_global(Some(Duration::from_secs(3600)))
            .build(),
    );
    let mut response = client
        .get(ARCHIVE_URL)
        .call()
        .map_err(|_| "The public archive is unavailable. Use the publisher's finder.")?;
    if response.status().as_u16() != 200 {
        return Err("Firmware archive download refused.".into());
    }
    import(
        response
            .body_mut()
            .with_config()
            .limit(MAX_COMPRESSED)
            .reader(),
        dir,
        stop,
        progress,
    )
}

pub fn import(
    reader: impl Read,
    dir: &Path,
    stop: &AtomicBool,
    progress: impl Fn(usize, usize),
) -> Result<String, String> {
    let wanted: HashMap<_, _> = catalog()
        .map(|item| {
            (
                format!("payloads/fw/{}/{}.tar", item.family, item.hash),
                item,
            )
        })
        .collect();
    verify(reader, dir, stop, progress, wanted)
}

fn verify(
    reader: impl Read,
    dir: &Path,
    stop: &AtomicBool,
    progress: impl Fn(usize, usize),
    mut wanted: HashMap<String, Image>,
) -> Result<String, String> {
    let total = wanted.len();
    let invalid = "Invalid or incomplete firmware archive.";
    let md = fs::symlink_metadata(dir).map_err(|_| "Cannot inspect the destination.")?;
    if !md.is_dir() || crate::vfs::is_link(&md) {
        return Err("Select a regular folder.".into());
    }
    let mut archive =
        tar::Archive::new(GzDecoder::new(reader.take(MAX_COMPRESSED)).take(MAX_EXPANDED));
    for (n, entry) in archive
        .entries()
        .map_err(|_| invalid)?
        .raw(true)
        .enumerate()
    {
        if stop.load(Ordering::Relaxed) {
            return Err("Stopped. Verified packages were retained.".into());
        }
        if n >= 4096 {
            return Err("Too many entries in the archive.".into());
        }
        let mut entry = entry.map_err(|_| invalid)?;
        if entry.size() > 16 << 20 {
            return Err("Oversized archive entry.".into());
        }
        let path = entry.path_bytes();
        let Ok(key) = std::str::from_utf8(&path) else {
            continue;
        };
        let Some(item) = wanted.remove(key) else {
            continue;
        };
        if !entry.header().entry_type().is_file()
            || entry.size() != item.size
            || !crate::rip::safe_backup_name(item.name)
        {
            return Err(format!("Unexpected package format for {}.", item.name));
        }
        let file = crate::firmware::package_path(dir, item, true)?;
        if file
            .try_exists()
            .map_err(|_| "Cannot inspect the destination file.")?
        {
            let md = fs::symlink_metadata(&file).map_err(|_| invalid)?;
            if !md.is_file()
                || crate::vfs::is_link(&md)
                || md.len() != item.size
                || hex::encode(Sha256::digest(crate::firmware::bounded(&file, item.size)?))
                    != item.hash
            {
                return Err(format!(
                    "{} differs from the catalogue. Nothing overwritten.",
                    item.name
                ));
            }
        } else {
            let mut bytes = Vec::with_capacity(item.size as usize);
            entry.read_to_end(&mut bytes).map_err(|_| invalid)?;
            if bytes.len() as u64 != item.size || hex::encode(Sha256::digest(&bytes)) != item.hash {
                return Err(format!("Invalid checksum for {}.", item.name));
            }
            let mut tmp = tempfile::NamedTempFile::new_in(file.parent().unwrap())
                .map_err(|_| "Cannot create temporary package.")?;
            tmp.write_all(&bytes)
                .and_then(|_| tmp.as_file().sync_all())
                .map_err(|_| "Cannot write package. Check free space.")?;
            tmp.persist_noclobber(&file)
                .map_err(|_| "Cannot commit package. Existing files were preserved.")?;
        }
        progress(total - wanted.len(), total);
    }
    if !wanted.is_empty() {
        return Err(format!(
            "Archive lacked {} catalogue packages. Verified files were retained.",
            wanted.len()
        ));
    }
    Ok(format!(
        "{total} packages checked against the local catalogue."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{write::GzEncoder, Compression};
    fn sample(data: &[u8]) -> Vec<u8> {
        let mut archive = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        for name in ["not-in-catalogue.bin", "payloads/fw/family/test.tar"] {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            archive.append_data(&mut header, name, data).unwrap();
        }
        archive.into_inner().unwrap().finish().unwrap()
    }
    #[test]
    fn only_pinned_regular_files_are_committed() {
        let dir = tempfile::tempdir().unwrap();
        let mut item = catalog().next().unwrap();
        item.hash = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
        item.size = 4;
        item.name = "sample.tar";
        let file = dir
            .path()
            .join("Pioneer")
            .join(item.model)
            .join("sample.tar");
        let run = |data: &[u8], cancel| {
            verify(
                &sample(data)[..],
                dir.path(),
                &AtomicBool::new(cancel),
                |_, _| {},
                HashMap::from([("payloads/fw/family/test.tar".into(), item)]),
            )
        };
        assert!(run(b"test", true).is_err());
        assert!(run(b"fake", false).is_err());
        assert!(run(b"other", false).is_err());
        assert!(!file.exists());
        run(b"test", false).unwrap();
        run(b"test", false).unwrap();
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        fs::write(&file, b"keep").unwrap();
        assert!(run(b"test", false).is_err());
        assert_eq!(fs::read(file).unwrap(), b"keep");
    }
}
