//! Local read throughput. Count source bytes where reads actually complete.
use crate::{rip, source, vfs::ReadSeek};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::SeekFrom,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime},
};

const CHUNK: usize = 1 << 20;
const SAMPLE: u64 = 128 << 20;
const WINDOW: Duration = Duration::from_secs(1);

#[derive(Debug, Default, Clone)]
pub struct Meter(Arc<Mutex<Counters>>);

#[derive(Debug, Default)]
struct Counters {
    start: Option<Instant>,
    interval: Option<Instant>,
    last: Option<Instant>,
    previous: u64,
    stats: Stats,
    samples: std::collections::VecDeque<f64>,
}

#[derive(Default, Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Stats {
    pub bytes: u64,
    pub errors: u64,
    pub retries: u64,
    pub average: f64,
    pub peak: f64,
    pub seconds: f64,
    #[serde(skip)]
    pub recent: f64,
}

fn rate(bytes: u64, time: Duration) -> f64 {
    bytes as f64 / time.as_secs_f64().max(0.000001) / 1e6
}

impl Counters {
    fn update(&mut self, now: Instant, bytes: usize) {
        self.start.get_or_insert(now);
        let from = *self.interval.get_or_insert(now);
        if bytes == 0 {
            return;
        }
        self.last = Some(now);
        self.stats.bytes += bytes as u64;
        if now - from >= WINDOW {
            self.stats.recent = rate(self.stats.bytes - self.previous, now - from);
            self.stats.peak = self.stats.peak.max(self.stats.recent);
            self.previous = self.stats.bytes;
            self.interval = Some(now);
            if self.samples.len() == 120 {
                self.samples.pop_front();
            }
            self.samples.push_back(self.stats.recent);
        }
    }
    fn snapshot(&self, now: Instant) -> Stats {
        let mut s = self.stats;
        if let Some(start) = self.start {
            let duration = now - start;
            s.seconds = duration.as_secs_f64();
            s.average = rate(s.bytes, duration);
            if self.last.is_none_or(|last| now - last >= WINDOW * 2) {
                s.recent = 0.;
            }
        }
        s
    }
}

impl Meter {
    pub fn read(&self, bytes: usize) {
        self.0.lock().unwrap().update(Instant::now(), bytes);
    }
    pub fn error(&self) {
        self.0.lock().unwrap().stats.errors += 1;
    }
    pub fn retry(&self) {
        self.0.lock().unwrap().stats.retries += 1;
    }
    pub fn stats(&self) -> Stats {
        self.0.lock().unwrap().snapshot(Instant::now())
    }
    pub fn samples(&self) -> Vec<f64> {
        self.0.lock().unwrap().samples.iter().copied().collect()
    }
}

impl Stats {
    pub fn peak_text(self) -> String {
        if self.peak > 0. {
            format!("{:.1}", self.peak)
        } else {
            "—".into()
        }
    }
    pub fn summary(self) -> String {
        format!("Read {:.1} MB   ·   {:.1} MB/s average   ·   {} MB/s peak   ·   {} errors   ·   {} retries",
             self.bytes as f64/1e6,self.average,self.peak_text(),self.errors,self.retries)
    }
}

#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Run {
    pub timestamp: u64,
    pub source: String,
    pub firmware: String,
    pub capacity: u64,
    pub usb_mbps: Option<u32>,
    pub full: bool,
    pub layers: bool,
    pub sections: Vec<Section>,
    pub stats: Stats,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Section {
    pub offset: u64,
    pub length: u64,
    pub speed: f64,
}

impl Run {
    pub fn total(&self) -> u64 {
        self.sections.iter().map(|s| s.length).sum()
    }
    pub fn comparable(&self, other: &Self) -> bool {
        self.source == other.source
            && self.capacity == other.capacity
            && self.full == other.full
            && self.layers == other.layers
            && self
                .sections
                .iter()
                .map(|s| (s.offset, s.length))
                .eq(other.sections.iter().map(|s| (s.offset, s.length)))
    }
}

fn plan(size: u64, full: bool, layers: &str) -> Result<Vec<Section>, String> {
    if !(6144..=1 << 44).contains(&size) {
        return Err("Choose a readable data source from 6 KiB to 16 TiB.".into());
    }
    let mut boundaries = vec![0];
    if layers.trim().is_empty() {
        for i in 1..3 {
            boundaries.push(size * i / 3 / 2048 * 2048);
        }
    } else {
        for v in layers.split(',') {
            let pos = v
                .trim()
                .parse::<u64>()
                .ok()
                .and_then(|v| v.checked_mul(2048))
                .ok_or("Enter layer start sectors as comma-separated whole numbers.")?;
            if pos <= *boundaries.last().unwrap() || pos >= size || boundaries.len() >= 4 {
                return Err("Use up to three increasing layer starts within the disc.".into());
            }
            boundaries.push(pos);
        }
    }
    boundaries.push(size);
    Ok(boundaries
        .windows(2)
        .enumerate()
        .map(|(i, p)| {
            let span = p[1] - p[0];
            let length = if full { span } else { span.min(SAMPLE) };
            let offset = if full || i == 0 {
                p[0]
            } else if i == boundaries.len() - 2 {
                (p[1] - length) / 2048 * 2048
            } else {
                p[0] + (span - length) / 2 / 2048 * 2048
            };
            Section {
                offset,
                length,
                speed: 0.,
            }
        })
        .collect())
}

pub enum Input {
    Disc(Box<source::Drive>),
    File(std::path::PathBuf),
}

fn regular(path: &Path) -> Result<File, String> {
    let err = "Choose a regular file without symbolic links or device paths.";
    #[cfg(windows)]
    if path.to_string_lossy().replace('/', "\\").starts_with(r"\\") {
        return Err(err.into());
    }
    if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err(err.into());
    }
    let mut options = File::options();
    options.read(true);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|e| e.to_string())?;
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return Err(err.into());
    }
    Ok(file)
}

fn current(drive: &source::Drive) -> Result<(), String> {
    if drive.disc_present() && source::optical_drives().contains(drive) {
        Ok(())
    } else {
        Err("Drive or disc changed. Check the selection and try again.".into())
    }
}

pub fn run(
    input: Input,
    full: bool,
    layers: &str,
    meter: Meter,
    stop: &AtomicBool,
    progress: impl Fn(&Run),
) -> Result<Run, String> {
    let _guard = if matches!(input, Input::Disc(_)) {
        Some(
            crate::firmware::DEVICE
                .try_lock()
                .map_err(|_| "The drive is busy. Try again shortly.")?,
        )
    } else {
        None
    };
    let mut result = Run {
        full,
        layers: !layers.trim().is_empty(),
        ..Default::default()
    };
    let (mut file, size) = match &input {
        Input::Disc(d) => {
            current(d)?;
            result.source = format!("{} · {} {}", d.info.name(), d.media_text(), d.info.bus)
                .trim()
                .to_string();
            result.firmware = d.info.firmware.clone();
            let (file,size,usb)=source::benchmark_device(&d.letter)
                .map_err(|e| format!("Cannot read this data disc ({e}). Check permissions or select a large file on the mounted disc."))?;
            result.usb_mbps = usb;
            if size % 2048 != 0 {
                return Err("Expected 2048-byte data sectors.".into());
            }
            (file, size)
        }
        Input::File(path) => {
            result.source = "File".into();
            let file = regular(path)?;
            let len = file.metadata().map_err(|e| e.to_string())?.len();
            (file, len)
        }
    };
    result.capacity = size;
    result.sections = plan(size, full, layers)?;
    result.timestamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    progress(&result);
    let opts = rip::RipOptions {
        retry_count: 2,
        meter,
        ..Default::default()
    };
    measure(&mut file, &mut result, &opts, stop, &progress)?;
    if let Input::Disc(d) = &input {
        current(d)?;
    }
    if stop.load(Ordering::Relaxed) {
        return Err("Stopped".into());
    }
    Ok(result)
}

fn measure(
    reader: &mut dyn ReadSeek,
    run: &mut Run,
    opts: &rip::RipOptions,
    stop: &AtomicBool,
    progress: &impl Fn(&Run),
) -> Result<(), String> {
    let mut storage = vec![0u8; CHUNK + 4095];
    let align = storage.as_ptr().align_offset(4096);
    let buf = &mut storage[align..align + CHUNK];
    opts.meter.read(0);
    for i in 0..run.sections.len() {
        let section = &run.sections[i];
        let mut pos = section.offset;
        let end = pos + section.length;
        if stop.load(Ordering::Relaxed) {
            return Err("Stopped".into());
        }
        reader
            .seek(SeekFrom::Start(pos))
            .map_err(|e| format!("Cannot seek to byte {pos}: {e}"))?;
        let start = Instant::now();
        while pos < end {
            let count = (end - pos).min(CHUNK as u64) as usize;
            let n = rip::read_retry(reader, pos, &mut buf[..count], opts, stop, &mut |_| {})
                .map_err(|e| format!("Read failed at byte {pos}: {e}"))?;
            if n == 0 {
                opts.meter.error();
                return Err(format!("Unexpected end at byte {pos}. Check the media."));
            }
            pos += n as u64;
        }
        run.sections[i].speed = rate(section.length, start.elapsed());
        progress(run);
    }
    run.stats = opts.meter.stats();
    Ok(())
}

pub fn cli(args: &[String]) -> Result<(), String> {
    if !(args.len() == 1 || args.len() == 2 && args[1] == "--full") {
        return Err("Usage: --benchmark-file FILE [--full]".into());
    }
    let report = run(
        Input::File(args[0].clone().into()),
        args.len() == 2,
        "",
        Meter::default(),
        &AtomicBool::new(false),
        |_| {},
    )?;
    println!(
        "{}",
        serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;
    #[test]
    fn sample_is_aligned_and_spans_the_medium() {
        let size = 100_000_000_000 / 2048 * 2048;
        let v = plan(size, false, "").unwrap();
        assert_eq!(v[0].offset, 0);
        assert_eq!(v[2].offset + v[2].length, size);
        assert!(v.iter().all(|s| s.offset % 2048 == 0 && s.length == SAMPLE));
        let full = plan(size, true, "123, 456").unwrap();
        assert_eq!(full[1].offset, 123 * 2048);
        assert_eq!(full.iter().map(|s| s.length).sum::<u64>(), size);
        for bad in [
            "0",
            "4,4",
            "4,2",
            "-1",
            "8,",
            "18446744073709551615",
            "1,2,3,4",
            "50000000000",
        ] {
            assert!(plan(size, true, bad).is_err());
        }
    }
    #[test]
    fn rates_include_slow_reads_and_stalls() {
        let now = Instant::now();
        let mut c = Counters::default();
        c.update(now, 0);
        c.update(now + WINDOW, 10_000_000);
        c.update(now + WINDOW * 3, 2_000_000);
        let s = c.snapshot(now + WINDOW * 3);
        assert_eq!((s.recent, s.average, s.peak), (1., 4., 10.));
        assert_eq!(c.snapshot(now + WINDOW * 5).recent, 0.);
    }
    #[test]
    fn short_reads_and_cancellation_never_finish() {
        for stop in [true, false] {
            let mut cursor = io::Cursor::new(vec![0; 9000]);
            let mut run = Run {
                sections: plan(10000, true, "").unwrap(),
                ..Default::default()
            };
            let opts = rip::RipOptions::default();
            assert!(measure(
                &mut cursor,
                &mut run,
                &opts,
                &AtomicBool::new(stop),
                &|_| {}
            )
            .is_err());
            let s = opts.meter.stats();
            assert_eq!((s.bytes, s.errors), if stop { (0, 0) } else { (9000, 1) });
        }
    }
    #[test]
    fn failed_read_is_retried_without_counting_bytes_twice() {
        struct Flaky(io::Cursor<Vec<u8>>, bool);
        impl io::Read for Flaky {
            fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
                if !self.1 {
                    self.1 = true;
                    self.0.set_position(2);
                    return Err(io::Error::other("retry"));
                }
                self.0.read(b)
            }
        }
        impl io::Seek for Flaky {
            fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
                self.0.seek(pos)
            }
        }
        let mut f = Flaky(io::Cursor::new(vec![1, 2, 3]), false);
        let opts = rip::RipOptions {
            retry_count: 1,
            ..Default::default()
        };
        let mut b = [0u8; 3];
        let n = rip::read_retry(
            &mut f,
            0,
            &mut b,
            &opts,
            &AtomicBool::new(false),
            &mut |_| {},
        )
        .unwrap();
        let s = opts.meter.stats();
        assert_eq!(
            (n, b, s.bytes, s.errors, s.retries),
            (3, [1, 2, 3], 3, 1, 1)
        );
    }
    #[test]
    fn exact_file_and_invalid_sources() {
        let f = tempfile::NamedTempFile::new().unwrap();
        f.as_file().set_len(1234567).unwrap();
        let r = run(
            Input::File(f.path().into()),
            true,
            "",
            Meter::default(),
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
        assert_eq!(r.stats.bytes, 1234567);
        assert!(regular(f.path().parent().unwrap()).is_err());
        assert!(cli(&["a".into(), "--write".into()]).is_err());
    }
}
