use crate::{Firmware, bad, capture, drive::Port, format_size, platform, update};
use std::{
    ffi::OsString,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};
static BUSY: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, Default)]
pub enum Current {
    #[default]
    Automatic,
    ReadFromDrive,
    File {
        path: PathBuf,
        member: Option<String>,
    },
}
#[derive(Clone, Debug, Default)]
pub enum Mode {
    #[default]
    Preview,
    /// Only select this after fresh user confirmation and MKVCraft's safety checks.
    ExecuteRiskAcknowledged,
}
#[derive(Clone, Debug)]
pub enum Update {
    Flash {
        backup: Option<PathBuf>,
        no_backup: bool,
        force_empty_tray: bool,
    },
    Recover {
        member: Option<String>,
        bypass_family_check: bool,
    },
}
#[derive(Clone, Debug)]
pub enum Capture {
    Backup,
    RawDump,
}

#[derive(Clone, Debug)]
pub enum Operation {
    List,
    Info(Option<OsString>),
    Check(PathBuf),
    Capture {
        kind: Capture,
        device: Option<String>,
        out: Option<PathBuf>,
    },
    Update {
        kind: Update,
        device: Option<String>,
        input: PathBuf,
        current: Current,
        mode: Mode,
    },
}
#[derive(Debug)]
pub struct Outcome {
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub truncated: bool,
}
impl Outcome {
    pub fn success(&self) -> bool {
        self.code == 0
    }
}

impl Operation {
    pub(crate) fn writes(&self) -> bool {
        matches!(
            self,
            Self::Update {
                mode: Mode::ExecuteRiskAcknowledged,
                ..
            }
        )
    }
}

/// Native in-process engine. Use one call per worker thread and keep it alive
/// until completion. No external program, installer or network is involved.
#[derive(Debug, Clone, Default)]
pub struct Backend {
    pioneer: Option<std::sync::Arc<std::sync::OnceLock<String>>>,
    library: Option<PathBuf>,
    catalog: Option<std::sync::Arc<crate::Catalog>>,
}
impl Backend {
    /// Bind each subsequent check to the exact unit behind the adapter.
    pub fn pioneer_preview() -> Self {
        Self {
            pioneer: Some(Default::default()),
            ..Self::default()
        }
    }
    pub fn preview_id(&self) -> Option<&str> {
        self.pioneer.as_ref()?.get().map(String::as_str)
    }
    pub fn new() -> Self {
        Self::default()
    }

    /// Local OEM release archives for reconstructing a mirrored MediaTek boot page.
    pub fn with_firmware_directory(mut self, dir: impl Into<PathBuf>) -> Self {
        self.library = Some(dir.into());
        self
    }

    /// Annotate offline file reports with a pinned catalog identity.
    pub fn with_catalog(mut self, catalog: crate::Catalog) -> Self {
        self.catalog = Some(std::sync::Arc::new(catalog));
        self
    }

    /// Standard INQUIRY only. Do not use the kernel's cached revision after reset.
    #[cfg(target_os = "linux")]
    pub fn inquiry_revision(&self, name: &str, maker: &str, model: &str) -> io::Result<String> {
        let _guard = BUSY.try_lock().map_err(|_| bad("Device busy"))?;
        let bus = platform::Native::open(name, &Operation::Info(Some(name.into())))?;
        let reply = Port::read(&bus).inquiry()?;
        let revision = crate::field(&reply[32..36]);
        if crate::field(&reply[8..16]) != maker.trim()
            || crate::field(&reply[16..32]) != model.trim()
            || revision.is_empty()
        {
            return Err(bad("Unexpected optical device identity"));
        }
        Ok(revision)
    }

    /// Standard, bounded GET CONFIGURATION and BD READ DISC STRUCTURE only.
    pub fn media_headers(&self, name: &str) -> io::Result<(Vec<u8>, Vec<u8>)> {
        use crate::platform::{Bus, Data};
        let _guard = BUSY.try_lock().map_err(|_| bad("Device busy"))?;
        let bus = platform::Native::open(name, &Operation::Info(Some(name.into())))?;
        let mut cfg = vec![0; 4096];
        let n = bus.send(
            &[0x46, 0, 0, 0, 0, 0, 0, 16, 0, 0],
            Data::In(&mut cfg),
            &mut [0; 64],
        )?;
        cfg.truncate(n);
        let mut di = Vec::new();
        if matches!(cfg.get(6..8), Some([0, 0x40..=0x43])) {
            di.resize(80, 0);
            let n = bus
                .send(
                    &[0xad, 1, 0, 0, 0, 0, 0, 0, 0, 80, 0, 0],
                    Data::In(&mut di),
                    &mut [0; 64],
                )
                .unwrap_or(0);
            di.truncate(n);
        }
        Ok((cfg, di))
    }

    pub fn list(&self) -> io::Result<Vec<String>> {
        platform::list()
    }

    /// Report file integrity and transfer restrictions. Use
    /// [Firmware::validate_for_transfer] if a blocked transfer must be an error.
    pub fn validate(&self, fw: &Firmware) -> io::Result<Outcome> {
        let mut stdout = Vec::new();
        describe(fw, true, self, &mut stdout)?;
        Ok(Outcome {
            code: 0,
            stdout,
            stderr: Vec::new(),
            truncated: false,
        })
    }

    pub fn package(&self, fw: &Firmware, output: impl AsRef<Path>) -> io::Result<()> {
        fw.validate()?;
        fw.pack(output.as_ref())
    }

    pub fn run(&self, op: &Operation) -> io::Result<Outcome> {
        self.run_streaming(op, io::sink(), io::sink())
    }

    pub fn run_streaming(
        &self,
        op: &Operation,
        output: impl Write,
        diagnostics: impl Write,
    ) -> io::Result<Outcome> {
        let mut out = Output::new(output);
        let mut log = Output::new(diagnostics);
        let result = self.dispatch(op, &mut out, &mut log);
        if let Err(e) = &result {
            let _ = writeln!(log, "{e}");
        }
        Ok(Outcome {
            code: i32::from(result.is_err()),
            stdout: out.saved,
            stderr: log.saved,
            truncated: out.truncated || log.truncated,
        })
    }

    fn dispatch(&self, op: &Operation, out: &mut dyn Write, log: &mut dyn Write) -> io::Result<()> {
        let device = match op {
            Operation::List => {
                let names = self.list()?;
                if names.is_empty() {
                    writeln!(out, "drives: none found")?
                }
                for name in names {
                    writeln!(out, "{name}")?
                }
                return Ok(());
            }
            Operation::Check(path) => {
                return describe_file(path, true, self, out);
            }
            Operation::Info(Some(value)) if Path::new(value).is_file() => {
                return describe_file(Path::new(value), false, self, out);
            }
            Operation::Info(name) => name
                .as_ref()
                .map(|n| n.to_str().ok_or_else(|| bad("Invalid device selector")))
                .transpose()?,
            Operation::Capture { device, .. } | Operation::Update { device, .. } => {
                device.as_deref()
            }
        };
        let _guard = BUSY
            .try_lock()
            .map_err(|_| io::Error::other("Another drive operation is in progress"))?;
        if op.writes() && (self.preview_id().is_none() || !cfg!(target_os = "linux")) {
            return Err(bad("A matching Linux Pioneer preview is required."));
        }
        self.on_drive(
            || {
                let name = match device {
                    Some(s) => s.to_owned(),
                    None => unique(self.list()?)?,
                };
                let bus = platform::Native::open(&name, op)?;
                Ok((name, bus))
            },
            op,
            out,
            log,
        )
    }

    // Defer opening the device until both immutable firmware snapshots have
    // passed offline checks. The same logic runs against a test-only bus.
    pub(crate) fn on_drive<B: platform::Bus>(
        &self,
        connect: impl FnOnce() -> io::Result<(String, B)>,
        op: &Operation,
        out: &mut dyn Write,
        log: &mut dyn Write,
    ) -> io::Result<()> {
        let library = self.library.as_deref();
        match op {
            Operation::Info(_) => {
                let (name, bus) = connect()?;
                let mut port = Port::read(&bus);
                let inquiry = port.inquiry()?;
                writeln!(
                    out,
                    "device: {name}\nvendor: {}\nmodel: {}\nrevision: {}",
                    crate::field(&inquiry[8..16]),
                    crate::field(&inquiry[16..32]),
                    crate::field(&inquiry[32..36])
                )?;
                match port.detect() {
                    Ok(id) => writeln!(out, "protocol: {}", id.label()),
                    Err(e) => writeln!(out, "protocol: unavailable ({e})"),
                }
            }
            Operation::Capture {
                kind, out: path, ..
            } => {
                let (name, bus) = connect()?;
                let mut port = Port::read(&bus);
                let id = port.detect()?;
                writeln!(out, "device: {name}\ndrive: {}", id.label())?;
                if matches!(kind, Capture::Backup) {
                    port.tray(false)?;
                }
                let report = capture::capture(
                    &mut port,
                    &id,
                    matches!(kind, Capture::RawDump),
                    path.as_deref(),
                    library,
                    log,
                )?;
                write!(out, "{report}")
            }
            Operation::Update {
                kind,
                input,
                current,
                mode,
                ..
            } => {
                let target = Firmware::open(input)?;
                if self.pioneer.is_some()
                    && (target.report().sha256
                        != "dc73129673f35bbc9f0e1be99d78a0405ebdb1d8a4bef60015b199dc6d76354d"
                        || !matches!(
                            kind,
                            Update::Flash {
                                backup: Some(_),
                                no_backup: false,
                                force_empty_tray: false
                            }
                        )
                        || !matches!(current, Current::Automatic))
                {
                    return Err(bad("Only the reviewed Pioneer 1.05 package is permitted."));
                }
                let current_file = if let Current::File { path, .. } = current {
                    Some(Firmware::open(path)?)
                } else {
                    None
                };
                let reference = match (current, current_file.as_ref()) {
                    (Current::File { member, .. }, Some(fw)) => {
                        Some(fw.decode()?.select(member.as_deref())?)
                    }
                    _ => None,
                };
                let payload = target.decode()?;
                let summary = payload.summary()?;
                writeln!(
                    out,
                    "target: {} {} {}\nsha256: {}",
                    summary.family,
                    summary.model,
                    summary.revision,
                    target.report().sha256
                )?;
                let (name, bus) = connect()?;
                let mut port = Port::read(&bus);
                let id = port.detect()?;
                writeln!(out, "device: {name}\ndrive: {}", id.label())?;
                if let Some(binding) = &self.pioneer {
                    let crate::drive::Identity::Pioneer(unit) = &id else {
                        return Err(bad("Wrong drive family"));
                    };
                    if unit.revision() != "1.01"
                        || unit.vendor() != "PIONEER"
                        || !unit.product().ends_with("BDR-S12JX")
                        || unit.serial().trim().len() < 8
                    {
                        return Err(bad("Cannot verify Pioneer 1.01 hardware."));
                    }
                    let serial = crate::hash(unit.serial().as_bytes());
                    if matches!(mode, Mode::Preview) {
                        let _ = binding.set(serial.clone());
                    }
                    if binding.get() != Some(&serial) {
                        return Err(bad("Drive changed after preview."));
                    }
                }
                update::Session {
                    trial: self.pioneer.is_some(),
                    port: &mut port,
                    id: &id,
                    kind,
                    read_current: matches!(current, Current::ReadFromDrive),
                    execute: matches!(mode, Mode::ExecuteRiskAcknowledged),
                    library,
                    out,
                    log,
                }
                .apply(payload, reference)
            }
            _ => Err(bad("Invalid device operation")),
        }
    }
}
fn unique(mut drives: Vec<String>) -> io::Result<String> {
    match drives.len() {
        0 => Err(bad("No optical drive found")),
        1 => Ok(drives.remove(0)),
        _ => Err(bad("Multiple drives found. Select a drive from list.")),
    }
}

fn describe_file(
    path: &Path,
    check: bool,
    backend: &Backend,
    out: &mut dyn Write,
) -> io::Result<()> {
    let fw = Firmware::open(path)?;
    writeln!(out, "file: {}", path.display())?;
    describe(&fw, check, backend, out)
}
fn describe(fw: &Firmware, check: bool, backend: &Backend, out: &mut dyn Write) -> io::Result<()> {
    let report = fw.report();
    writeln!(
        out,
        "size: {}\nsha256: {}",
        format_size(report.size),
        report.sha256
    )?;
    for component in &report.components {
        writeln!(
            out,
            "component: {} ({} bytes)",
            component.name, component.size
        )?;
    }
    if let crate::Format::MediaTek { image, .. } = &report.format {
        writeln!(out, "banner: {}\nvendor: {}", image.banner, image.vendor)?;
    }
    if let Some(id) = backend.catalog.as_deref().and_then(|c| fw.identify(c)) {
        writeln!(
            out,
            "catalog match: {} {} {} ({})",
            id.maker, id.model, id.revision, id.platform
        )?;
    }
    let validation = match &backend.library {
        Some(root) => fw.validate_with_library(root),
        None => fw.validate(),
    };
    match validation {
        Ok(info) => writeln!(
            out,
            "family: {}\nmodel: {}\nrevision: {}\nhardware: {}\nintegrity: {}\ntransfer: {}",
            info.family, info.model, info.revision, info.platform, info.integrity, info.transfer
        ),
        Err(e) if !check => writeln!(out, "image: unverified ({e})"),
        Err(e) => Err(e),
    }
}

// Keep only bounded diagnostic text even for long captures. A broken output
// stream must not interrupt an ongoing firmware transfer.
struct Output<W> {
    sink: W,
    saved: Vec<u8>,
    truncated: bool,
}
impl<W: Write> Output<W> {
    fn new(sink: W) -> Self {
        Self {
            sink,
            saved: Vec::new(),
            truncated: false,
        }
    }
}
impl<W: Write> Write for Output<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = buf.len().min((2 << 20) - self.saved.len());
        self.saved.extend_from_slice(&buf[..n]);
        self.truncated |= n < buf.len();
        let _ = self.sink.write_all(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        let _ = self.sink.flush();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unique_drive_only() {
        assert!(unique(vec![]).is_err());
        assert!(unique(vec!["E:".into(), "F:".into()]).is_err());
        assert_eq!(unique(vec!["/dev/sr0".into()]).unwrap(), "/dev/sr0");
    }
    #[test]
    fn bounded_output() {
        let mut out = Output::new(io::sink());
        out.write_all(&vec![0; 3 << 20]).unwrap();
        assert!(out.truncated);
        assert_eq!(out.saved.len(), 2 << 20);
    }
    #[test]
    fn snapshot_is_stable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.bin");
        std::fs::write(&path, b"original").unwrap();
        let firmware = Firmware::open(&path).unwrap();
        std::fs::write(&path, b"changed").unwrap();
        assert_eq!(firmware.report().sha256, crate::hash(b"original"));
    }
}
