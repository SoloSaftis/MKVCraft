use crate::{Component, Format, IMAGE_SIZE, MediaTek, Report, bad, hash};
use serde::Deserialize;
use std::{collections::BTreeMap, io, path::Path};

fn safe(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name.split('/').all(|part| {
            !matches!(part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|c| c.is_ascii_graphic() && !matches!(c, b'\\' | b':') || c == b' ')
        })
}
fn digest(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit())
}

// Typed fields reject duplicate declarations. A generic JSON map would keep
// just the last value, which can disagree with other readers of the package.
#[derive(Deserialize)]
struct Manifest {
    format: String,
    version: u32,
    components: Vec<Declaration>,
    pairing: Option<Pairing>,
}
// Backup and release archives can both contain manifest.json. Only the
// MediaTek release format is subject to the release-specific rules below.
#[derive(Deserialize)]
struct FormatTag {
    format: String,
}
#[derive(Deserialize)]
struct Declaration {
    path: String,
    role: String,
    sha256: String,
}
#[derive(Deserialize)]
struct Pairing {
    basis: String,
    container_sha256: String,
    final_sha256: String,
    intermediate_sha256: String,
    source: Source,
}
#[derive(Deserialize)]
struct Source {
    name: String,
    sha256: String,
}

pub(super) fn inspect(bytes: &[u8], report: &mut Report) -> io::Result<()> {
    // Never unpack a user-supplied path. Disallow links, PAX rewrites and sparse files.
    let mut entries = BTreeMap::new();
    let mut archive = tar::Archive::new(bytes);
    let mut end = 0;
    for item in archive.entries()?.raw(true) {
        let entry = item?;
        if !entry.header().entry_type().is_file() || entries.len() >= 128 {
            return Err(bad("Invalid archive entry or too many files"));
        }
        let name = entry.path_bytes();
        let name = std::str::from_utf8(&name)
            .map_err(|_| bad("Invalid member name"))?
            .to_owned();
        if !safe(&name) || entries.contains_key(&name) {
            return Err(bad("Unsafe or duplicate archive name"));
        }
        let start =
            usize::try_from(entry.raw_file_position()).map_err(|_| bad("Bad archive offset"))?;
        let len = usize::try_from(entry.size()).map_err(|_| bad("Bad archive length"))?;
        let data = bytes
            .get(start..start.saturating_add(len))
            .ok_or_else(|| bad("Truncated archive"))?;
        end = (start + len).next_multiple_of(512);
        if bytes
            .get(start + len..end)
            .is_none_or(|pad| pad.iter().any(|&b| b != 0))
        {
            return Err(bad("Missing or invalid member padding"));
        }
        entries.insert(name.clone(), data);
        report.components.push(Component {
            name,
            size: len,
            sha256: hash(data),
        });
    }
    // The iterator stops at the first zero block. Require both TAR end blocks
    // and check the remainder so concatenated archives cannot hide members.
    let tail = &bytes[end..];
    if !bytes.len().is_multiple_of(512) || tail.len() < 1024 || tail.iter().any(|&b| b != 0) {
        return Err(bad("Incomplete archive or unexpected trailing data"));
    }
    let has_images =
        entries.contains_key("firmware.bin") || entries.contains_key("intermediate.bin");
    let is_release = has_images
        || entries.get("manifest.json").is_some_and(|data| {
            data.len() <= IMAGE_SIZE
                && serde_json::from_slice::<FormatTag>(data)
                    .is_ok_and(|tag| tag.format == "freemkv-mediatek-package")
        });
    if entries
        .keys()
        .any(|n| n.starts_with("components/") && n.ends_with(".enc"))
    {
        if is_release {
            return Err(bad("Conflicting firmware package formats"));
        }
        report.format = Format::PioneerCandidate;
        return Ok(());
    }
    if !is_release {
        return Ok(());
    }
    if bytes.len() > 8 << 20 || entries.len() > 3 || entries.values().any(|b| b.len() > IMAGE_SIZE)
    {
        return Err(bad("MediaTek package exceeds limits"));
    }
    let manifest = entries
        .remove("manifest.json")
        .ok_or_else(|| bad("Missing manifest"))?;
    let m: Manifest = serde_json::from_slice(manifest).map_err(|e| {
        bad(&format!(
            "Invalid firmware manifest at line {}, column {}",
            e.line(),
            e.column()
        ))
    })?;
    if m.format != "freemkv-mediatek-package" || m.version != 1 {
        return Err(bad("Unknown package format"));
    }
    let parts = &m.components;
    if !(1..=2).contains(&parts.len()) || parts.len() != entries.len() {
        return Err(bad("Unexpected member count"));
    }
    let component = |i: usize, role: &str| -> io::Result<MediaTek> {
        let name = format!("{role}.bin");
        let p = &parts[i];
        let data = entries.get(&name).ok_or_else(|| bad("Missing image"))?;
        if p.path != name || p.role != role || p.sha256 != hash(data) {
            return Err(bad("Member role, path or digest mismatch"));
        }
        MediaTek::parse(data).ok_or_else(|| bad("Invalid image size or chip banner"))
    };
    let intermediate = if parts.len() == 2 {
        let pairing = m.pairing.ok_or_else(|| bad("Missing pairing evidence"))?;
        if !matches!(
            pairing.basis.as_str(),
            "vpd-declared-target-and-stage-layout" | "lg-rcdata-103-final-105-intermediate"
        ) || !digest(&pairing.container_sha256)
            || !digest(&pairing.source.sha256)
            || pairing.source.name.trim().is_empty()
            || pairing.final_sha256 != parts[1].sha256
            || pairing.intermediate_sha256 != parts[0].sha256
        {
            return Err(bad("Incomplete or mismatched pairing evidence"));
        }
        Some(Box::new(component(0, "intermediate")?))
    } else {
        if m.pairing.is_some() {
            return Err(bad("Unexpected pairing"));
        }
        None
    };
    report.format = Format::MediaTek {
        image: Box::new(component(parts.len() - 1, "firmware")?),
        intermediate,
    };
    Ok(())
}

pub(super) fn encode(data: &[u8], digest: &str) -> io::Result<Vec<u8>> {
    let manifest = format!(
        r#"{{
  "format": "freemkv-mediatek-package",
  "version": 1,
  "components": [
    {{
      "path": "firmware.bin",
      "sha256": "{digest}",
      "role": "firmware"
    }}
  ],
  "pairing": null
}}"#
    );
    let mut tar = tar::Builder::new(Vec::with_capacity(data.len() + 2560));
    for (name, body) in [
        ("firmware.bin", data),
        ("manifest.json", manifest.as_bytes()),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(body.len() as u64);
        header.set_mode(0o644);
        header.set_mtime(0);
        tar.append_data(&mut header, name, body)?;
    }
    tar.into_inner()
}

pub(super) fn write(data: &[u8], digest: &str, output: &Path) -> io::Result<()> {
    use std::io::Write;
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(&encode(data, digest)?)?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(output).map_err(|e| e.error)?;
    Ok(())
}
