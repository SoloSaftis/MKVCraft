//! Local reference lookups. The prefix only narrows the search. A match
//! always uses the full, validated snapshot and never a user-supplied name.
use crate::{Firmware, Format, TransferStatus, Validation, bad, open_input, vendor::Payload};
use pioneer_optical::{
    ComponentKind, Identity,
    envelope::{self as pe, Envelope, HeaderInfo, Layout},
};
use std::{
    fs,
    io::{self, Read},
    path::Path,
};

pub(crate) fn find<T>(
    root: &Path,
    candidate: impl Fn(usize, &[u8]) -> bool,
    verify: impl Fn(Firmware) -> Option<T>,
) -> io::Result<Option<T>> {
    let mut todo = vec![(root.to_owned(), 0)];
    let mut visited = 0;
    while let Some((dir, depth)) = todo.pop() {
        for item in fs::read_dir(dir)? {
            visited += 1;
            if visited > 10000 {
                return Err(bad("Firmware library exceeds the scan limit"));
            }
            let entry = item?;
            let ty = entry.file_type()?;
            if ty.is_dir() && depth < 6 {
                todo.push((entry.path(), depth + 1));
                continue;
            }
            if !ty.is_file() {
                continue;
            }
            let size = entry.metadata()?.len();
            if !(1024..=crate::MAX_INPUT as u64).contains(&size) {
                continue;
            }
            let mut head = [0; 1024];
            if open_input(entry.path())
                .and_then(|mut f| f.read_exact(&mut head))
                .is_err()
                || !candidate(size as usize, &head)
            {
                continue;
            }
            if let Ok(fw) = Firmware::open(entry.path())
                && let Some(found) = verify(fw)
            {
                return Ok(Some(found));
            }
        }
    }
    Ok(None)
}

fn first_header(prefix: &[u8]) -> Option<HeaderInfo> {
    pe::header_info(prefix.get(512..)?)
}

/// Preserve the original signed package when the drive contains exactly
/// those two images. A revision or device model match is insufficient.
pub(crate) fn original_pair(
    root: &Path,
    id: &Identity,
    kernel: &[u8],
    normal: &[u8],
) -> io::Result<Option<Firmware>> {
    find(
        root,
        |_, head| first_header(head).is_some_and(|h| h.targets(id)),
        |fw| {
            if !fw.reviewed_pioneer() {
                return None;
            }
            let Payload::Pair(pair) = fw.decode().ok()? else {
                return None;
            };
            if pair.kernel().targets(id)
                && pair.normal().targets(id)
                && pair.normal().info().revision == id.revision()
                && pair.kernel().image == kernel
                && pair.normal().image == normal
            {
                Some(fw)
            } else {
                None
            }
        },
    )
}

impl Firmware {
    pub(crate) fn reviewed_pioneer(&self) -> bool {
        self.report.format == Format::PioneerCandidate
            && include_str!("pioneer.sha256")
                .lines()
                .any(|h| h == self.report.sha256)
    }

    /// Try a reviewed companion boot ROM for offline analysis of a legacy
    /// application. The reference never becomes part of an update payload.
    pub fn validate_with_library(&self, root: impl AsRef<Path>) -> io::Result<Validation> {
        let mut result = self.validate()?;
        if result.transfer != TransferStatus::MissingKernel {
            return Ok(result);
        }
        let normal = self
            .pioneer_component(ComponentKind::Normal)
            .ok_or_else(|| bad("Missing Pioneer application"))?;
        let h = pe::header_info(normal).ok_or_else(|| bad("Missing application header"))?;
        // A decoder may be shared across revisions. Even a successful decode
        // does not establish that the reference ROM can run this application.
        let matches = |r: &HeaderInfo| {
            r.model == h.model
                && r.hardware_version == h.hardware_version
                && r.kernel_version == h.kernel_version
                && r.destination == h.destination
        };
        let reference = find(
            root.as_ref(),
            |_, head| first_header(head).is_some_and(|r| matches(&r)),
            |fw| {
                if !fw.reviewed_pioneer() {
                    return None;
                }
                let bytes = fw.pioneer_component(ComponentKind::Kernel)?;
                let rom = Envelope::load(bytes).ok()?;
                if rom.info().layout != Layout::KernelRom
                    || !matches(&rom.header_info())
                    || rom.repack(&rom.image)?.as_slice() != bytes
                {
                    return None;
                }
                let app = Envelope::load_with_kernel(normal, &rom).ok()?;
                if !matches!(
                    app.info().layout,
                    Layout::NormalBootKey | Layout::NormalBootKeyM7900
                ) || app.unrecovered_tail().is_some()
                    || app.repack(&app.image)?.as_slice() != normal
                {
                    return None;
                }
                Some(fw.report.sha256)
            },
        )?;
        if let Some(digest) = reference {
            result.integrity = format!(
                "archive SHA-256 matches reviewed release, decoded application checksum and exact rebuild verified with reference ROM from {digest}"
            );
            result.transfer = TransferStatus::UnsupportedLayout;
        }
        Ok(result)
    }

    fn pioneer_component(&self, kind: ComponentKind) -> Option<&[u8]> {
        let mut found = None;
        for entry in tar::Archive::new(self.bytes.as_slice())
            .entries()
            .ok()?
            .raw(true)
        {
            let entry = entry.ok()?;
            let offset = usize::try_from(entry.raw_file_position()).ok()?;
            let data = self
                .bytes
                .get(offset..offset.checked_add(usize::try_from(entry.size()).ok()?)?)?;
            if pe::header_info(data)?.kind == Some(kind) && found.replace(data).is_some() {
                return None;
            }
        }
        found
    }
}
