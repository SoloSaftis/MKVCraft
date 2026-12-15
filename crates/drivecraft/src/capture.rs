//! Complete reads only. A diagnostic memory dump is never relabelled as a backup.
use crate::{
    Firmware, IMAGE_SIZE, bad,
    drive::{Identity, Port, error},
    hash,
    vendor::Payload,
};
use mediatek_optical::{self as mt, envelope as me};
use pioneer_optical::{
    self as pi,
    envelope::{self as pe, builder},
};
use std::{
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

pub(crate) fn save(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    let verify = tmp.reopen()?;
    let mut check = Vec::with_capacity(bytes.len());
    verify
        .take(bytes.len() as u64 + 1)
        .read_to_end(&mut check)?;
    if check != bytes {
        return Err(bad("Backup verification failed"));
    }

    tmp.persist_noclobber(path).map_err(|e| e.error)?;
    #[cfg(target_os = "linux")]
    std::fs::File::open(parent)?.sync_all()?;
    Ok(())
}

pub(crate) fn mtk_read(port: &mut Port<'_>, log: &mut dyn Write) -> io::Result<Vec<u8>> {
    let mut bytes = vec![0u8; IMAGE_SIZE];
    let mut reply = [0; 96];
    let diagnostic = port
        .receive(&[0x3c, 14, 192, 222, 1, 0, 0, 0, 96, 0], &mut reply)
        .is_ok_and(|n| n >= 7 && reply.starts_with(b"freemkv"));
    for (i, part) in bytes.chunks_mut(64).enumerate() {
        let offset = (i * 64) as u32;
        if offset.is_multiple_of(0x20000) {
            writeln!(log, "Reading firmware: {offset}/{IMAGE_SIZE}")?;
        }
        let ok = if diagnostic {
            let mut cmd = [0x3c, 14, 192, 222, 9, 0, 0, 0, 0, 0];
            cmd[5..9].copy_from_slice(&offset.to_be_bytes());
            port.receive(&cmd, part)? == part.len()
        } else {
            mt::drive::read_memory(port, offset, part).is_ok()
        };
        if !ok {
            return Err(bad(&format!(
                "Incomplete MediaTek capture at byte {offset}. This drive may restrict firmware reads."
            )));
        }
    }
    Ok(bytes)
}

fn reconstruct(bytes: &[u8], reference: &me::Envelope) -> io::Result<Vec<u8>> {
    let key = me::content_key(bytes).ok_or_else(|| bad("Incomplete firmware read"))?;
    if Some(key) != me::content_key(reference.image()) {
        return Err(bad(
            "Installed code differs from the supplied factory image",
        ));
    }
    let factory = me::Factory::from_image(reference.image()).map_err(error)?;
    let mut cat = me::Catalog::new();
    cat.insert(
        key,
        me::OemBuild {
            model: String::new(),
            revision: String::new(),
            factory,
        },
    );
    let rebuilt = me::rebuild(bytes, &cat).map_err(error)?;
    if !rebuilt.provenance.is_exact() || rebuilt.image != reference.image() {
        return Err(bad("Could not reconstruct the exact factory image"));
    }
    Ok(rebuilt.image)
}

pub(crate) fn mtk_backup(
    bytes: &[u8],
    current: Option<&me::Envelope>,
    library: Option<&Path>,
) -> io::Result<Vec<u8>> {
    if let Some(image) = current {
        return reconstruct(bytes, image);
    }
    if let Ok(image) = me::Envelope::load(bytes) {
        return Ok(image.image().to_vec());
    }
    let root = library.ok_or_else(|| {
        bad("Mirrored boot page. Supply the installed image or configure a firmware directory.")
    })?;
    let key = me::content_key(bytes).ok_or_else(|| bad("Incomplete firmware read"))?;
    crate::library::find(
        root,
        |len, head| {
            len == IMAGE_SIZE
                || (len > IMAGE_SIZE
                    && len <= 8 << 20
                    && len.is_multiple_of(512)
                    && [
                        b"firmware.bin".as_slice(),
                        b"intermediate.bin",
                        b"manifest.json",
                    ]
                    .iter()
                    .any(|name| head.starts_with(name)))
        },
        |fw| {
            let Payload::Mtk {
                image,
                intermediate,
            } = fw.decode().ok()?
            else {
                return None;
            };
            std::iter::once(image)
                .chain(intermediate.map(|v| *v))
                .filter(|candidate| me::content_key(candidate.image()) == Some(key))
                .find_map(|candidate| reconstruct(bytes, &candidate).ok())
        },
    )?
    .ok_or_else(|| bad("No exact factory match. Use dump for a diagnostic copy."))
}

fn region(
    port: &mut Port<'_>,
    address: u32,
    size: usize,
    component: pi::Component,
) -> io::Result<Vec<u8>> {
    if size == 0 || size > 0x1000000 || address as usize + size > 0x1000000 {
        return Err(bad("Invalid device memory range"));
    }
    let mut buf = vec![0; size];
    for (index, chunk) in buf.chunks_mut(0x8000).enumerate() {
        let n = pi::drive::read_memory(port, address + (index * 0x8000) as u32, chunk)
            .map_err(error)?;
        if n != chunk.len() {
            return Err(bad("Short Pioneer firmware read"));
        }
        crate::progress::bytes(pi::Progress::bytes(
            pi::Phase::Reading,
            component,
            index * 0x8000 + n,
            size,
        ));
    }
    Ok(buf)
}

pub(crate) fn pioneer_read(
    port: &mut Port<'_>,
    id: &pi::Identity,
) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let kernel = region(port, pe::KERNEL_BASE, pe::KERNEL_LEN, pi::Component::Kernel)?;
    if kernel[0x1000..0x1008] != id.vendor_bytes()[16..24] {
        return Err(bad("Captured kernel does not match the drive platform"));
    }
    let layout = pe::NormalLayout::from_kernel(&kernel, pe::KERNEL_BASE).map_err(error)?;
    let prefix = layout.header_region();
    let head = region(
        port,
        prefix.address(),
        prefix.length(),
        pi::Component::Firmware,
    )?;
    let range = layout.resolve(&head).map_err(error)?;
    let normal = region(port, range.address(), range.length(), pi::Component::Normal)?;
    layout.validate(&normal).map_err(error)?;
    Ok((kernel, normal))
}

pub(crate) fn pioneer_backup(
    id: &pi::Identity,
    kernel: &[u8],
    normal: &[u8],
    library: Option<&Path>,
) -> io::Result<Firmware> {
    if let Some(root) = library
        && let Some(release) = crate::library::original_pair(root, id, kernel, normal)?
    {
        return Ok(release);
    }
    let name = id.embedded_envelope_id(&[kernel, normal]).map_err(error)?;
    let pair = builder::encode_encrypted_pair(
        &builder::BuildInputs {
            kernel_image: kernel,
            normal_image: normal,
            envelope_id: &name,
            normal_revision: id.revision(),
            normal_date: "00/00/00",
            kernel: builder::KernelBuild::from_seed(0),
            normal_key_seed: 0,
        },
        builder::NormalSignature::Zeroed,
    )
    .map_err(error)?;
    let mut tar = tar::Builder::new(Vec::new());
    for (filename, body) in [
        ("components/kernel.enc", pair.kernel),
        ("components/normal.enc", pair.normal),
    ] {
        let mut h = tar::Header::new_gnu();
        h.set_size(body.len() as u64);
        h.set_mode(0o600);
        h.set_mtime(0);
        tar.append_data(&mut h, filename, body.as_slice())?;
    }
    let capture = Firmware::from_bytes(tar.into_inner()?)?;
    let Payload::Pair(check) = capture.decode()? else {
        return Err(bad("Incomplete Pioneer backup"));
    };
    if check.kernel().image != kernel || check.normal().image != normal {
        return Err(bad("Reconstructed backup differs from device bytes"));
    }
    Ok(capture)
}

fn dump(port: &mut Port<'_>, log: &mut dyn Write) -> io::Result<Vec<u8>> {
    use pi::drive::diagnostic as d;
    let mut bytes = Vec::new();
    for part in [d::CPU_LOW, d::CPU_ALIAS, d::CPU_HIGH, d::CONTROLLER, d::LOG]
        .into_iter()
        .chain(d::RESPONSES.iter().copied())
    {
        let mut section = vec![0; part.length];
        let mut actual = 0;
        for chunk in section.chunks_mut(part.chunk) {
            let Some(cmd) = part.read_cdb(actual, chunk.len()) else {
                break;
            };
            if port.receive(&cmd, chunk).ok() != Some(chunk.len()) {
                break;
            }
            actual += chunk.len();
        }
        writeln!(
            log,
            "{}: {actual}/{} bytes, offset {}",
            part.name,
            part.length,
            bytes.len()
        )?;
        bytes.extend_from_slice(&section[..actual]);
    }
    if bytes.is_empty() {
        return Err(bad("No diagnostic regions were readable"));
    }
    Ok(bytes)
}

pub(crate) fn destination(path: Option<&Path>, stem: &str, extension: &str) -> PathBuf {
    path.map(Path::to_owned).unwrap_or_else(|| {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        PathBuf::from(format!("drivecraft-{stem}-{stamp}.{extension}"))
    })
}
pub(crate) fn capture(
    port: &mut Port<'_>,
    id: &Identity,
    raw: bool,
    output: Option<&Path>,
    library: Option<&Path>,
    log: &mut dyn Write,
) -> io::Result<String> {
    let path = destination(
        output,
        if raw { "dump" } else { "backup" },
        if !raw && matches!(id, Identity::Pioneer(_)) {
            "tar"
        } else {
            "bin"
        },
    );
    if path.try_exists()? {
        return Err(bad("Destination already exists"));
    }
    let bytes = match id {
        Identity::Pioneer(_) if raw => dump(port, log)?,
        Identity::Pioneer(d) => {
            let (kernel, normal) = pioneer_read(port, d)?;
            pioneer_backup(d, &kernel, &normal, library)?.bytes
        }
        Identity::MediaTek(d) => {
            let read = mtk_read(port, log)?;
            if raw {
                read
            } else {
                mt::classify::InstalledFirmware::new(d.as_ref().clone(), &read).map_err(error)?;
                mtk_backup(&read, None, library)?
            }
        }
    };
    if &port.detect()? != id {
        return Err(bad("Drive changed during capture"));
    }
    save(&path, &bytes)?;
    Ok(format!(
        "{}: {}\nsize: {} bytes\nsha256: {}\n",
        if raw {
            "diagnostic dump only"
        } else {
            "verified backup file, restore requires compatibility checks"
        },
        path.display(),
        bytes.len(),
        hash(&bytes)
    ))
}
