//! Decode in memory. No path lookup, extraction, command execution or device access.
use crate::{Firmware, Format, bad};
use mediatek_optical::envelope::Envelope as Mtk;
use pioneer_optical::{
    ComponentKind,
    envelope::{
        self, DecodeError, Envelope, Layout, PairField, SignatureStatus, Update, UpdateError,
        signature::SignatureCheck,
    },
};
use std::io;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Validation {
    pub family: &'static str,
    pub model: String,
    pub revision: String,
    pub platform: String,
    pub integrity: String,
    /// Offline file integrity never authorizes a device operation.
    pub transfer: TransferStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferStatus {
    RequiresDriveCheck,
    UnsupportedLayout,
    MissingKernel,
    MissingVersion,
    AuthenticationFailed,
}

impl std::fmt::Display for TransferStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::RequiresDriveCheck => "requires a compatible drive and preflight checks",
            Self::UnsupportedLayout => "blocked: unsupported legacy transfer format",
            Self::MissingKernel => "blocked: legacy application requires a matching boot ROM",
            Self::MissingVersion => {
                "blocked: both legacy components omit the secondary kernel version"
            }
            Self::AuthenticationFailed => {
                "blocked: the target kernel could not authenticate the application transfer"
            }
        })
    }
}

// Only the decoded variant can enter update or recovery code.
enum Inspection<'a> {
    Decoded(Payload<'a>),
    ArchiveOnly(Validation),
}

pub(crate) enum Payload<'a> {
    Mtk {
        image: Mtk,
        intermediate: Option<Box<Mtk>>,
    },
    Pair(Box<Update>),
    Normal(&'a [u8], Box<Envelope>),
}

fn mtk(data: &[u8]) -> io::Result<Mtk> {
    Mtk::load(data).map_err(|e| bad(&format!("MediaTek image rejected: {e}")))
}

impl Firmware {
    /// Check file integrity without authorizing a transfer. Inspect
    /// [Validation::transfer] for independent installation restrictions.
    pub fn validate(&self) -> io::Result<Validation> {
        match self.inspect()? {
            Inspection::Decoded(payload) => payload.summary(),
            Inspection::ArchiveOnly(report) => Ok(report),
        }
    }

    /// Require the same usable payload as update and recovery. This is the
    /// strict offline check. Live compatibility and consent are still required.
    pub fn validate_for_transfer(&self) -> io::Result<Validation> {
        self.decode()?.summary()
    }

    pub(crate) fn decode(&self) -> io::Result<Payload<'_>> {
        match self.inspect()? {
            Inspection::Decoded(payload) => Ok(payload),
            Inspection::ArchiveOnly(report) => {
                Err(bad(&format!("Firmware transfer {}", report.transfer)))
            }
        }
    }

    fn inspect(&self) -> io::Result<Inspection<'_>> {
        if self.report.components.is_empty() {
            return Ok(Inspection::Decoded(Payload::Mtk {
                image: mtk(&self.bytes)?,
                intermediate: None,
            }));
        }
        let mut kernel = None;
        let mut normal = None;
        let mut image = None;
        let mut intermediate = None;
        let mut tar = tar::Archive::new(&self.bytes[..]);
        for entry in tar.entries()?.raw(true) {
            let entry = entry?;
            let start = entry.raw_file_position() as usize;
            let data = self
                .bytes
                .get(start..start.saturating_add(entry.size() as usize))
                .ok_or_else(|| bad("Invalid package extent"))?;
            let name = entry.path_bytes();
            match &self.report.format {
                Format::MediaTek { .. } => match name.as_ref() {
                    b"firmware.bin" => image = Some(mtk(data)?),
                    b"intermediate.bin" => intermediate = Some(Box::new(mtk(data)?)),
                    b"manifest.json" => (),
                    _ => return Err(bad("Unexpected MediaTek member")),
                },
                Format::PioneerCandidate => {
                    if !name.starts_with(b"components/") || !name.ends_with(b".enc") {
                        return Err(bad("Unexpected Pioneer member"));
                    }
                    let slot = match envelope::header_info(data).and_then(|h| h.kind) {
                        Some(ComponentKind::Kernel) => &mut kernel,
                        Some(ComponentKind::Normal) => &mut normal,
                        _ => return Err(bad("Unsupported Pioneer component")),
                    };
                    if slot.replace(data).is_some() {
                        return Err(bad("Duplicate Pioneer component"));
                    }
                }
                Format::Unknown => return Err(bad("Unrecognized firmware archive")),
            }
        }
        if let Some(image) = image {
            return Ok(Inspection::Decoded(Payload::Mtk {
                image,
                intermediate,
            }));
        }
        let normal = normal.ok_or_else(|| bad("Missing Pioneer application firmware"))?;
        if let Some(kernel) = kernel {
            let update = match Update::load(kernel, normal) {
                Ok(update) => update,
                // These two failures occur after component decoding, pairing,
                // checksum validation and exact re-encoding in pioneer-optical 3.0.5.
                Err(UpdateError::Representation {
                    component: ComponentKind::Kernel,
                    layout: Layout::KernelLegacyLe | Layout::KernelRom | Layout::SparseChecksum,
                }) => {
                    return self.archive_only(
                        Some(kernel),
                        normal,
                        TransferStatus::UnsupportedLayout,
                    );
                }
                Err(UpdateError::Authentication) => {
                    return self.archive_only(
                        Some(kernel),
                        normal,
                        TransferStatus::AuthenticationFailed,
                    );
                }
                Err(UpdateError::Header {
                    field: PairField::KernelVersion2,
                    kernel: k,
                    normal: n,
                }) if k.is_empty() && n.is_empty() => {
                    return self.archive_only(Some(kernel), normal, TransferStatus::MissingVersion);
                }
                Err(e) => return Err(bad(&format!("Pioneer pair rejected: {e}"))),
            };
            signature(update.normal())?;
            return Ok(Inspection::Decoded(Payload::Pair(Box::new(update))));
        }
        let decoded = match Envelope::load(normal) {
            Ok(decoded) => decoded,
            Err(DecodeError::UnsupportedLayout) if normal.len() == 1 << 20 => {
                return self.archive_only(None, normal, TransferStatus::MissingKernel);
            }
            Err(e) => return Err(bad(&format!("Pioneer component rejected: {e}"))),
        };
        if decoded.unrecovered_tail().is_some()
            || decoded.repack(&decoded.image).as_deref() != Some(normal)
        {
            return Err(bad("Incomplete Pioneer application image"));
        }
        signature(&decoded)?;
        Ok(Inspection::Decoded(Payload::Normal(
            normal,
            Box::new(decoded),
        )))
    }

    // Only use independent, full-archive digests from the reviewed MKVCraft
    // catalog. Never accept a name, prefix, or hash supplied by the archive.
    fn archive_only(
        &self,
        kernel: Option<&[u8]>,
        normal: &[u8],
        transfer: TransferStatus,
    ) -> io::Result<Inspection<'_>> {
        if !self.reviewed_pioneer() {
            return Err(bad(&format!(
                "Pioneer archive does not match a reviewed release. Transfer {transfer}"
            )));
        }
        let header = envelope::header_info(normal)
            .ok_or_else(|| bad("Invalid Pioneer application header"))?;
        let integrity = if let Some(bytes) = kernel {
            // The secondary version check precedes checksum and round-trip
            // checks. Explicitly validate both images even in that case.
            let k = Envelope::load(bytes).map_err(crate::drive::error)?;
            let n = Envelope::load_with_kernel(normal, &k).map_err(crate::drive::error)?;
            if transfer == TransferStatus::MissingVersion
                && (k.info().layout != Layout::KernelRom
                    || n.info().layout != Layout::NormalBootKeyM7900)
            {
                return Err(bad(
                    "Missing secondary kernel version on an unexpected layout",
                ));
            }
            if n.unrecovered_tail().is_some()
                || k.repack(&k.image).as_deref() != Some(bytes)
                || n.repack(&n.image).as_deref() != Some(normal)
            {
                return Err(bad("Incomplete or inconsistent Pioneer pair"));
            }
            format!(
                "archive SHA-256 matches reviewed release, both components decoded and rebuilt exactly, {}",
                signature(&n)?
            )
        } else {
            "archive SHA-256 matches reviewed release, application header checked, payload requires boot ROM to decode".to_owned()
        };
        Ok(Inspection::ArchiveOnly(Validation {
            family: "Pioneer",
            model: header.model,
            revision: header.revision,
            platform: header.hardware_version,
            integrity,
            transfer,
        }))
    }
}

fn signature(image: &Envelope) -> io::Result<&'static str> {
    match image.signature_status() {
        SignatureStatus::Present(SignatureCheck::Invalid) => {
            Err(bad("Invalid Pioneer application signature"))
        }
        SignatureStatus::Present(
            SignatureCheck::ValidKeyAndCiphertext | SignatureCheck::ValidCiphertextOnly,
        ) => Ok("signature verified"),
        SignatureStatus::Absent => Ok("signature absent"),
        _ => Ok("signature unavailable"),
    }
}

impl<'a> Payload<'a> {
    pub(crate) fn select(self, member: Option<&str>) -> io::Result<Self> {
        match (self, member) {
            (
                Self::Mtk {
                    intermediate: Some(_),
                    ..
                },
                None,
            ) => Err(bad(
                "Select firmware.bin or intermediate.bin from the paired package",
            )),
            (p, None) => Ok(p),
            (Self::Mtk { image, .. }, Some("firmware.bin")) => Ok(Self::Mtk {
                image,
                intermediate: None,
            }),
            (
                Self::Mtk {
                    intermediate: Some(image),
                    ..
                },
                Some("intermediate.bin"),
            ) => Ok(Self::Mtk {
                image: *image,
                intermediate: None,
            }),
            _ => Err(bad(
                "Selected member does not exist in this firmware package",
            )),
        }
    }
    pub(crate) fn summary(&self) -> io::Result<Validation> {
        let (normal, pair) = match self {
            Self::Mtk {
                image,
                intermediate,
            } => {
                let d = crate::MediaTek::parse(image.image())
                    .ok_or_else(|| bad("Missing MediaTek descriptor"))?;
                return Ok(Validation {
                    family: "MediaTek",
                    transfer: TransferStatus::RequiresDriveCheck,
                    model: d.model,
                    revision: d.revision,
                    platform: d.chipset,
                    integrity: format!(
                        "{} CMAC regions verified{}",
                        d.regions.len(),
                        if intermediate.is_some() {
                            " and intermediate image verified"
                        } else {
                            ""
                        }
                    ),
                });
            }
            Self::Pair(u) => (u.normal(), true),
            Self::Normal(_, n) => (n.as_ref(), false),
        };
        let h = normal.header_info();
        Ok(Validation {
            family: "Pioneer",
            transfer: TransferStatus::RequiresDriveCheck,
            model: h.model,
            revision: h.revision,
            platform: h.hardware_version,
            integrity: format!(
                "{}, {}",
                if pair {
                    "Kernel and Normal pair verified"
                } else {
                    "Normal decoded, installed Kernel required"
                },
                signature(normal)?
            ),
        })
    }
}
