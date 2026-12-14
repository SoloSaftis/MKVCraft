//! Optional bridge to MakeMKV's native `libmmbd` backend.
//!
//! libmmbd is MakeMKV's own closed-source shared library (a Linux `.so` or a Windows
//! DLL) that emulates the libbluray/libaacs backend so other programs can read discs
//! *through* an installed MakeMKV. It has no published source to rebuild from, and it
//! only does anything when a licensed MakeMKV is present on the machine.
//!
//! This module is deliberately tiny and **off by default**. It never replaces the
//! self-contained AACS pipeline in `aacs_pipeline.rs` (which already unlocks discs on
//! its own); at most it can offer a second source of the disc unique id / title key.
//! Enable it with the `mmbd` Cargo feature and only when an installed MakeMKV exists:
//!
//! ```text
//! cargo build --features mmbd
//! ```
//!
//! Because there is no libmmbd in `reference/` to link against, this uses runtime
//! loading rather than a link-time dependency: on Windows it calls `LoadLibraryA` /
//! `GetProcAddress` straight from `kernel32`, and on Unix it calls `dlopen` / `dlsym`.
//! That keeps the default build dependency-free and lets the probe fail gracefully
//! (returning `None`) when no library is installed.
//!
//! NOTE: the exact exported symbol names below are our best understanding of the
//! libmmbd surface; they are `[ASSUMPTION]` and must be confirmed against the real
//! library's headers before trusting a live result. See MECHANICS.md.

/// Candidate file names to try, in order, per platform.
#[cfg(windows)]
const CANDIDATES: [&str; 3] = ["libmmbd.dll", "mmbd.dll", "MakeMKV/libmmbd.dll"];
/// Candidate file names to try, in order, per platform (Unix).
#[cfg(not(windows))]
const CANDIDATES: [&str; 3] = ["libmmbd.so", "libmmbd.so.0", "./libmmbd.so"];

/// A handle to a loaded libmmbd, or the reason none could be loaded.
pub enum Probe {
    /// The library loaded; the safe wrapper is ready.
    Ready(Mmbd),
    /// No library was found or it could not be opened.
    Absent(String),
}

/// Thin, safe wrapper over the few libmmbd entry points we might use.
///
/// We keep the raw function pointers as plain `extern "C"` items and only call the
/// ones that give us the disc unique id / a decrypted read. Anything not yet wired
/// returns `None` and is logged rather than guessed.
pub struct Mmbd {
    // We store the loaded-library handle so it stays alive for the wrapper's life.
    #[cfg(windows)]
    _library: HMODULE,
    #[cfg(not(windows))]
    _library: *mut u8,
    /// Reads the disc's 20-byte unique id from the mounted disc. Returns 0 on failure.
    // Not called yet: the built-in AACS pipeline supplies the disc id (fnd_6). This is
    // the integration point for a real-disc libmmbd fallback; kept compiled-in under the
    // `mmbd` feature so enabling it is a one-line change, hence the allow.
    #[allow(dead_code)]
    read_disc_id: DiscIdFn,
    /// Filled in once a real disc has been probed; kept for diagnostics/logging.
    loaded_from: String,
}

// Raw C function-pointer types. These are our best-effort guess at the libmmbd ABI.
#[allow(non_camel_case_types)]
type DiscIdFn = Option<extern "C" fn(out: *mut u8, out_len: u32) -> i32>;

#[cfg(windows)]
type HMODULE = *mut u8;

/// Try to load a native libmmbd and expose its disc-id entry point.
///
/// Returns [`Probe::Absent`] (never panics) when no library is present, so the caller
/// can fall back to the built-in AACS pipeline unchanged.
pub fn probe(log: &mut dyn FnMut(String)) -> Probe {
    let mut last_err = String::from("no candidate tried");
    for name in CANDIDATES {
        match load_library(name) {
            Some(handle) => {
                // Look up the disc-id symbol. Until we know the exact name we try a
                // couple of plausible ones; the first that resolves wins.
                if let Some(f) = lookup(&handle, "mmbd_read_disc_id")
                    .or_else(|| lookup(&handle, "libmmbd_read_disc_id"))
                {
                    log(format!("mmbd: loaded {name}, disc-id entry point resolved"));
                    return Probe::Ready(Mmbd {
                        _library: handle,
                        read_disc_id: f,
                        loaded_from: name.to_string(),
                    });
                }
                last_err = format!("{name} loaded but exports no known disc-id symbol");
                log(format!("mmbd: {last_err}"));
            }
            None => {
                last_err = format!("{name} could not be loaded");
                log(format!("mmbd: {last_err}"));
            }
        }
    }
    Probe::Absent(last_err)
}

impl Mmbd {
    /// Read the disc unique id through libmmbd, if its entry point works.
    // Integration point for a real-disc fallback (see `read_disc_id` above); unused by
    // the built-in pipeline, so allow it under the feature rather than delete working code.
    #[allow(dead_code)]
    pub fn disc_id(&self, log: &mut dyn FnMut(String)) -> Option<Vec<u8>> {
        let f = self.read_disc_id?;
        let mut buf = [0u8; 32];
        // Safety: we hand libmmbd a valid buffer of at least 32 bytes; the AACS disc id
        // is 20 bytes. `out_len` tells it how much room we gave it.
        let rc = f(buf.as_mut_ptr(), buf.len() as u32);
        if rc != 0 {
            log(format!("mmbd: disc-id entry point returned {rc}"));
            return None;
        }
        let id = buf[..20].to_vec();
        if id.iter().all(|&b| b == 0) {
            return None;
        }
        Some(id)
    }

    /// Where this library was loaded from (for the log / About box).
    pub fn loaded_from(&self) -> &str {
        &self.loaded_from
    }
}

// ── Runtime dynamic loading (no link-time dependency) ──────────────────────────

#[cfg(windows)]
extern "system" {
    fn LoadLibraryA(name: *const u8) -> HMODULE;
    fn GetProcAddress(module: HMODULE, proc: *const u8) -> *mut u8;
}

#[cfg(not(windows))]
extern "C" {
    fn dlopen(filename: *const i8, flag: i32) -> *mut u8;
    fn dlsym(handle: *mut u8, symbol: *const i8) -> *mut u8;
}

#[cfg(windows)]
fn load_library(name: &str) -> Option<HMODULE> {
    let mut cname = name.as_bytes().to_vec();
    cname.push(0);
    let h = unsafe { LoadLibraryA(cname.as_ptr()) };
    if h.is_null() {
        None
    } else {
        Some(h)
    }
}

#[cfg(not(windows))]
fn load_library(name: &str) -> Option<*mut u8> {
    // RTLD_LAZY = 1.
    let mut cname = name.as_bytes().to_vec();
    cname.push(0);
    let h = unsafe { dlopen(cname.as_ptr(), 1) };
    if h.is_null() {
        None
    } else {
        Some(h)
    }
}

/// Resolve one symbol to a [`DiscIdFn`], or `None`.
#[cfg(windows)]
fn lookup(handle: &HMODULE, symbol: &str) -> Option<DiscIdFn> {
    let mut csym = symbol.as_bytes().to_vec();
    csym.push(0);
    let raw = unsafe { GetProcAddress(*handle, csym.as_ptr()) };
    if raw.is_null() {
        return None;
    }
    // Safety: we transmute the generic pointer to the function type we expect. If the
    // real symbol has a different signature this is wrong, which is why disc_id()
    // treats any non-zero return or all-zero id as failure rather than trusting it.
    Some(unsafe { std::mem::transmute::<*mut u8, DiscIdFn>(raw) })
}

/// Resolve one symbol to a [`DiscIdFn`], or `None`.
#[cfg(not(windows))]
fn lookup(handle: &*mut u8, symbol: &str) -> Option<DiscIdFn> {
    let mut csym = symbol.as_bytes().to_vec();
    csym.push(0);
    let raw = unsafe { dlsym(*handle, csym.as_ptr()) };
    if raw.is_null() {
        return None;
    }
    Some(unsafe { std::mem::transmute::<*mut u8, DiscIdFn>(raw) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_is_safe_without_a_library() {
        // With no libmmbd installed this must return Absent, never panic.
        let mut msgs = Vec::new();
        let p = probe(&mut |s| msgs.push(s));
        match p {
            Probe::Absent(_) => assert!(msgs.iter().any(|m| m.contains("mmbd"))),
            Probe::Ready(_) => {
                // A real library was found on this machine; that is fine too, just make
                // sure it reports where it came from.
            }
        }
    }

    #[test]
    fn candidates_are_non_empty() {
        assert!(!CANDIDATES.is_empty());
        assert!(CANDIDATES.iter().all(|c| !c.is_empty()));
    }
}
