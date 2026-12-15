//! Prepare first, then persist a verified backup, recheck the same open drive,
//! and let the vendor library execute its bound plan exactly once.
use crate::{
    Update, bad, capture,
    drive::{Identity, Port, Runtime, error},
    vendor::Payload,
};
use mediatek_optical::{self as mt, classify::InstalledFirmware, drive as md, envelope as me};
use pioneer_optical::{self as pi, drive as pd, prepare as pp};
use std::{
    io::{self, Write},
    path::Path,
};

pub(crate) struct Session<'a, 'drive> {
    pub trial: bool,
    pub port: &'a mut Port<'drive>,
    pub id: &'a Identity,
    pub kind: &'a Update,
    pub execute: bool,
    pub read_current: bool,
    pub library: Option<&'a Path>,
    pub out: &'a mut dyn Write,
    pub log: &'a mut dyn Write,
}

enum PioneerPlan {
    Pair(Box<pp::PreparedUpdate>),
    Normal(Box<pp::PreparedNormal>),
}
impl PioneerPlan {
    fn prepare(
        installed: &pi::envelope::Update,
        target: Payload<'_>,
        mode: pd::ExecutionMode,
        bypass: bool,
    ) -> io::Result<Self> {
        let receiver = pp::Receiver::from_installed(installed).map_err(error)?;
        match target {
            Payload::Pair(pair) => {
                let plan = if bypass {
                    receiver.prepare_without_family_check(*pair)
                } else {
                    receiver.prepare(*pair)
                }
                .map_err(error)?;
                plan.check_plan(mode).map_err(error)?;
                Ok(Self::Pair(Box::new(plan)))
            }
            Payload::Normal(bytes, _) => {
                if mode == pd::ExecutionMode::Recovery {
                    return Err(bad("Pioneer recovery requires both Kernel and Normal"));
                }
                let plan = receiver.prepare_normal(bytes).map_err(error)?;
                plan.check_plan(mode).map_err(error)?;
                Ok(Self::Normal(Box::new(plan)))
            }
            _ => Err(bad("Expected a Pioneer package")),
        }
    }
}

impl Session<'_, '_> {
    pub fn apply(mut self, target: Payload<'_>, current: Option<Payload<'_>>) -> io::Result<()> {
        if let Update::Flash {
            backup: Some(_),
            no_backup: true,
            ..
        } = self.kind
        {
            return Err(bad("Conflicting backup settings"));
        }
        let target = match self.kind {
            Update::Recover { member, .. } => target.select(member.as_deref())?,
            _ => target,
        };
        if !self.execute {
            writeln!(self.out, "Preview only. No firmware will be written.")?;
            let force = matches!(
                self.kind,
                Update::Flash {
                    force_empty_tray: true,
                    ..
                }
            );
            self.port.tray(force)?;
        }
        match (self.id, target) {
            (Identity::Pioneer(id), t @ (Payload::Pair(_) | Payload::Normal(..))) => {
                self.pioneer(id, t, current)
            }
            (
                Identity::MediaTek(id),
                Payload::Mtk {
                    image,
                    intermediate,
                },
            ) => {
                let reference = match current {
                    Some(Payload::Mtk { image, .. }) => Some(image),
                    Some(_) => return Err(bad("Current and target are different drive families")),
                    None => None,
                };
                self.mediatek(id, image, intermediate.map(|v| *v), reference)
            }
            _ => Err(bad("Drive protocol and target firmware do not match")),
        }
    }

    fn backup(&mut self, bytes: &[u8], ext: &str) -> io::Result<()> {
        if let Update::Flash {
            backup,
            no_backup: false,
            ..
        } = self.kind
        {
            let path = capture::destination(backup.as_deref(), "preflash", ext);
            if path.try_exists()? {
                return Err(bad("Backup destination already exists"));
            }
            if self.execute {
                capture::save(&path, bytes)?;
                writeln!(
                    self.out,
                    "Backup verified: {}\nbackup sha256: {}",
                    path.display(),
                    crate::hash(bytes)
                )?;
            } else {
                writeln!(self.out, "Backup planned: {}", path.display())?
            }
        }
        Ok(())
    }

    fn pioneer(
        &mut self,
        id: &pi::Identity,
        target: Payload<'_>,
        reference: Option<Payload<'_>>,
    ) -> io::Result<()> {
        let (mode, bypass, force, backup) = match self.kind {
            Update::Flash {
                no_backup,
                force_empty_tray,
                ..
            } => (
                pd::ExecutionMode::Flash,
                false,
                *force_empty_tray,
                !no_backup,
            ),
            Update::Recover {
                bypass_family_check,
                ..
            } => (
                pd::ExecutionMode::Recovery,
                *bypass_family_check,
                false,
                false,
            ),
        };
        let supplied = match &reference {
            Some(Payload::Pair(u))
                if u.kernel().targets(id)
                    && (id.revision() == "0000" || u.normal().info().revision == id.revision()) =>
            {
                Some(u.as_ref())
            }
            Some(_) => {
                return Err(bad(
                    "Current must be a matching Pioneer Kernel and Normal pair",
                ));
            }
            None => None,
        };
        let captured;
        let mut pending = None;
        let installed = if backup || supplied.is_none() || id.revision() != "0000" {
            let (kernel, normal) = capture::pioneer_read(self.port, id)?;
            if let Some(u) = supplied {
                if u.kernel().image != kernel || u.normal().image != normal {
                    return Err(bad("Current firmware differs from drive readback"));
                }
                if backup {
                    pending = Some(encode_pair(u)?)
                }
                u
            } else {
                let fw = capture::pioneer_backup(id, &kernel, &normal, self.library)?;

                let Payload::Pair(pair) = fw.decode()? else {
                    return Err(bad("A complete Pioneer backup is required"));
                };
                if backup {
                    pending = Some(fw.bytes.clone())
                }
                captured = pair;
                captured.as_ref()
            }
        } else {
            supplied.ok_or_else(|| bad("Recovery requires current firmware"))?
        };
        if backup {
            let future = match &target {
                Payload::Pair(pair) => pp::Receiver::from_installed(pair),
                Payload::Normal(_, normal) => {
                    pp::Receiver::from_firmware_with_kernel(normal, installed.kernel())
                }
                _ => return Err(bad("Expected a Pioneer package")),
            }
            .map_err(rollback_error)?;
            let rollback = future.prepare(installed.clone()).map_err(rollback_error)?;
            rollback
                .check_plan(pd::ExecutionMode::Flash)
                .map_err(rollback_error)?;
        }
        if self.trial
            && !pending.as_ref().is_some_and(|bytes| {
                crate::hash(bytes)
                    == "3b608dbf76e7c07b42f168664fcad22a27eddbc9038d2d96be8173814fe20291"
            })
        {
            return Err(bad(
                "The live firmware differs from the reviewed 1.01 pair.",
            ));
        }
        let plan = PioneerPlan::prepare(installed, target, mode, bypass)?;
        if self.trial && !matches!(&plan, PioneerPlan::Pair(p) if p.stages().len()==1) {
            return Err(bad("The plan differs from the one-stage dry run."));
        }
        if let Some(bytes) = pending {
            self.backup(&bytes, "tar")?
        }
        let stages = match &plan {
            PioneerPlan::Pair(p) => p.stages().len(),
            PioneerPlan::Normal(_) => 1,
        };
        writeln!(
            self.out,
            "Pioneer {mode:?}: {stages} stage(s), family override: {bypass}"
        )?;
        if !self.execute {
            return Ok(());
        }
        let mut runtime = Runtime::new(self.port.bus, self.log, force);
        let mut writes = runtime.authorize(self.id)?;
        crate::progress::stage("Transfer and restart");
        let io = pd::FlashTransport {
            reads: self.port,
            writes: &mut writes,
        };
        let outcome = match &plan {
            PioneerPlan::Pair(p) => p.execute(io, &mut runtime, mode),
            PioneerPlan::Normal(p) => p.flash(io, &mut runtime),
        }
        .map_err(transfer_error)?;
        if !outcome.normal_verified
            || matches!(plan, PioneerPlan::Pair(_)) && !outcome.kernel_verified
        {
            return Err(bad(
                "Pioneer startup observed but readback is incomplete. Keep power connected and inspect the drive.",
            ));
        }
        writeln!(
            self.out,
            "Startup and readback verified: {} {}",
            outcome.identity.product(),
            outcome.identity.revision()
        )
    }

    fn mediatek(
        &mut self,
        id: &mt::Identity,
        target: me::Envelope,
        intermediate: Option<me::Envelope>,
        reference: Option<me::Envelope>,
    ) -> io::Result<()> {
        let (skip, force) = match self.kind {
            Update::Recover {
                bypass_family_check,
                ..
            } => {
                let receiver = match &reference {
                    Some(fw) => {
                        md::RecoveryReceiver::identify_reference(self.port, fw).map_err(error)?
                    }
                    None => md::RecoveryReceiver::identify(self.port)
                        .map_err(error)?
                        .ok_or_else(|| bad("No MediaTek recovery receiver detected"))?,
                };
                if !bypass_family_check || self.read_current {
                    let read;
                    let bytes = if let Some(fw) = &reference {
                        fw.image()
                    } else {
                        read = capture::mtk_read(self.port, self.log)?;
                        &read
                    };
                    let installed = InstalledFirmware::new(id.clone(), bytes).map_err(error)?;
                    mt::prepare::ValidatedUpdate::prepare(target.image(), &installed)
                        .map_err(error)?;
                }
                let plan = receiver.prepare(target.image()).map_err(error)?;
                writeln!(
                    self.out,
                    "MediaTek recovery: {:?}, {} bytes",
                    plan.mode(),
                    plan.transfer().len()
                )?;
                if !self.execute {
                    return Ok(());
                }
                let mut runtime = Runtime::new(self.port.bus, self.log, false);
                let mut writes = runtime.authorize(self.id)?;
                let result = plan
                    .flash_completed(
                        md::FlashTransport {
                            reads: self.port,
                            writes: &mut writes,
                        },
                        &mut runtime,
                    )
                    .map_err(transfer_error)?;
                return confirmed(result, self.out);
            }
            Update::Flash {
                no_backup,
                force_empty_tray,
                ..
            } => (*no_backup, *force_empty_tray),
        };
        let receiver = match &reference {
            Some(fw) => md::detect_receiver_with_current(self.port, fw).map_err(error)?,
            None => md::detect_receiver(self.port).map_err(error)?,
        };
        let mut intermediate = intermediate;
        let mut backup = None;
        let plan = if skip && reference.is_none() && !self.read_current {
            receiver
                .prepare_without_installed(intermediate.as_ref().unwrap_or(&target), id)
                .map_err(error)?
        } else {
            let read;
            let bytes = if skip && !self.read_current {
                reference
                    .as_ref()
                    .ok_or_else(|| bad("Missing current image"))?
                    .image()
            } else {
                read = capture::mtk_read(self.port, self.log)?;
                if !skip {
                    backup = Some(capture::mtk_backup(
                        &read,
                        reference.as_ref(),
                        self.library,
                    )?);
                }
                // A previous run may have stopped after a successful intermediate
                // stage. Reflashing it would produce no new startup evidence.
                // Only skip when the entire verified backup is that exact build.
                if let (Some(original), Some(mid)) = (&backup, &intermediate)
                    && original == mid.image()
                {
                    // A valid stored build is not enough if the drive is
                    // still reporting the old application or its loader.
                    md::detect_receiver_with_current(self.port, mid).map_err(error)?;
                    writeln!(
                        self.out,
                        "Intermediate image already installed and verified. Preparing the final stage."
                    )?;
                    intermediate = None;
                }
                &read
            };
            let installed = InstalledFirmware::new(id.clone(), bytes).map_err(error)?;
            receiver
                .prepare(intermediate.as_ref().unwrap_or(&target), &installed)
                .map_err(error)?
        };
        if let Some(mid) = &intermediate {
            // Validate the second transition offline before committing the first.
            let future = mt::prepare::Receiver::from_firmware(mid).map_err(error)?;
            future
                .prepare(&target, &installed_from_image(mid)?)
                .map_err(error)?;
        }
        writeln!(
            self.out,
            "MediaTek update: {} stage(s), encoding {:?}, {} bytes in first stage",
            1 + usize::from(intermediate.is_some()),
            plan.plan().encoding(),
            plan.plan().transfer().len()
        )?;
        if let Some(bytes) = backup {
            let original = me::Envelope::load(&bytes).map_err(rollback_error)?;
            for candidate in std::iter::once(&target).chain(intermediate.as_ref()) {
                let future =
                    mt::prepare::Receiver::from_firmware(candidate).map_err(rollback_error)?;
                future
                    .prepare(&original, &installed_from_image(candidate)?)
                    .map_err(rollback_error)?;
            }
            self.backup(&bytes, "bin")?
        }
        if !self.execute {
            return Ok(());
        }
        self.mtk_stage(self.id, &plan, force)?;
        if let Some(mid) = intermediate {
            let next = self.port.detect()?;
            let Identity::MediaTek(after) = &next else {
                return Err(bad(
                    "Intermediate started with unexpected protocol. Stop and inspect the drive.",
                ));
            };
            let live =
                InstalledFirmware::new(after.as_ref().clone(), mid.image()).map_err(error)?;
            let updated = md::detect_receiver_with_current(self.port, &mid).map_err(error)?;
            let final_plan = updated.prepare(&target, &live).map_err(error)?;
            self.mtk_stage(&next, &final_plan, force)?;
        }
        Ok(())
    }
    fn mtk_stage(
        &mut self,
        id: &Identity,
        plan: &mt::prepare::PreparedUpdate,
        force: bool,
    ) -> io::Result<()> {
        let mut runtime = Runtime::new(self.port.bus, self.log, force);
        let mut writes = runtime.authorize(id)?;
        let outcome = plan
            .flash_completed(
                md::FlashTransport {
                    reads: self.port,
                    writes: &mut writes,
                },
                &mut runtime,
            )
            .map_err(transfer_error)?;
        confirmed(outcome, self.out)
    }
}

fn rollback_error(e: impl std::fmt::Display) -> io::Error {
    bad(&format!(
        "Unable to prepare a rollback from the selected update to the backup: {e}"
    ))
}

fn transfer_error(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!(
        "Update did not complete. Keep power connected. Do not retry automatically. {e}"
    ))
}
fn confirmed(result: md::FlashOutcome, out: &mut dyn Write) -> io::Result<()> {
    if !matches!(result.readback, md::ReadbackQuality::Complete(_)) {
        return Err(bad(
            "Firmware sent but readback was incomplete. Inspect the drive before continuing.",
        ));
    }
    if !matches!(
        result.startup.evidence(),
        md::StartupEvidence::IdentityChanged | md::StartupEvidence::LeftBoot
    ) {
        return Err(bad(
            "Readback matched, but a restart could not be confirmed. Check the drive before continuing.",
        ));
    }
    writeln!(out, "MediaTek startup and readback verified")
}

fn installed_from_image(image: &me::Envelope) -> io::Result<InstalledFirmware> {
    let bytes = image.image();
    let descriptor = me::DESCRIPTOR
        .of(bytes)
        .ok_or_else(|| bad("No descriptor"))?;
    let banner = me::BANNER.of(bytes).ok_or_else(|| bad("No banner"))?;
    let mut inquiry = [0; 36];
    inquiry[0] = 5;
    inquiry[4] = 31;
    inquiry[8..].copy_from_slice(&descriptor[..28]);
    let identity = mt::Identity::parse(&inquiry, banner, descriptor)
        .ok_or_else(|| bad("Cannot identify intermediate image"))?;
    InstalledFirmware::new(identity, bytes).map_err(error)
}

fn encode_pair(pair: &pi::envelope::Update) -> io::Result<Vec<u8>> {
    let mut tar = tar::Builder::new(Vec::new());
    for (path, envelope) in [
        ("components/kernel.enc", pair.kernel()),
        ("components/normal.enc", pair.normal()),
    ] {
        let data = envelope
            .repack(&envelope.image)
            .ok_or_else(|| bad("Current firmware could not be re-encoded"))?;
        let mut h = tar::Header::new_gnu();
        h.set_size(data.len() as u64);
        h.set_mode(0o600);
        h.set_mtime(0);
        tar.append_data(&mut h, path, data.as_slice())?;
    }
    let bytes = tar.into_inner()?;
    crate::Firmware::from_bytes(bytes.clone())?.decode()?;
    Ok(bytes)
}
