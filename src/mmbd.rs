//! Optional installation diagnostic. Library initialization can execute code,
//! so only inspect fixed system locations. No disc API signature is assumed.

use libloading::Library;
use std::path::Path;

#[cfg(windows)]
const CANDIDATES: &[&str] = &[
    r"C:\Program Files\MakeMKV\libmmbd.dll",
    r"C:\Program Files\MakeMKV\mmbd.dll",
    r"C:\Program Files (x86)\MakeMKV\libmmbd.dll",
    r"C:\Program Files (x86)\MakeMKV\mmbd.dll",
];

#[cfg(not(windows))]
const CANDIDATES: &[&str] = &[
    "/usr/lib/libmmbd.so",
    "/usr/lib/libmmbd.so.0",
    "/usr/lib64/libmmbd.so",
    "/usr/lib64/libmmbd.so.0",
    "/usr/lib/x86_64-linux-gnu/libmmbd.so",
    "/usr/lib/x86_64-linux-gnu/libmmbd.so.0",
    "/usr/local/lib/libmmbd.so",
    "/usr/local/lib/libmmbd.so.0",
];

fn load(path: &Path) -> Result<Library, libloading::Error> {
    // SAFETY: the caller supplies an absolute, fixed installation path.
    // Trust only administrator-installed libraries and their dependencies.
    #[cfg(windows)]
    unsafe {
        use libloading::os::windows::{
            Library as WinLibrary, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
        };
        WinLibrary::load_with_flags(
            path,
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
        .map(Into::into)
    }
    #[cfg(not(windows))]
    unsafe {
        Library::new(path)
    }
}

pub fn probe(log: &mut dyn FnMut(String)) -> Option<&'static Path> {
    for path in CANDIDATES.iter().map(Path::new) {
        if !path.is_file() {
            continue;
        }
        let lib = match load(path) {
            Ok(lib) => lib,
            Err(err) => {
                log(format!("mmbd: cannot load {}: {err}", path.display()));
                continue;
            }
        };
        for symbol in ["mmbd_read_disc_id", "libmmbd_read_disc_id"] {
            // SAFETY: check for a symbol address only. Never call, dereference
            // or retain it beyond the lifetime of the library.
            if unsafe { lib.get::<*const ()>(symbol.as_bytes()) }.is_ok() {
                log(format!("mmbd: found {symbol} in {}", path.display()));
                return Some(path);
            }
        }
        log(format!("mmbd: no recognized export in {}", path.display()));
    }
    log("mmbd: no matching installation found".into());
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_is_safe_without_a_library() {
        let mut msgs = Vec::new();
        let result = probe(&mut |s| msgs.push(s));
        assert!(msgs.iter().any(|m| m.contains("mmbd")));
        if let Some(path) = result {
            assert!(path.is_absolute());
        }
    }

    #[test]
    fn candidates_are_non_empty() {
        assert!(!CANDIDATES.is_empty());
        for name in CANDIDATES {
            let path = Path::new(name);
            assert!(path.is_absolute());
            assert!(!path
                .components()
                .any(|c| c == std::path::Component::ParentDir));
        }
    }
}
