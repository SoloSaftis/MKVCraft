//! Native Apple Silicon transport. Registry discovery requires no exclusive
//! access. Only an explicit tray action calls DiscRecording. No SCSI writes.
use crate::{
    mac_drive::{self, Optical},
    macos,
    source::{DriveInfo, Media},
};
use std::{
    ffi::{c_char, c_void, CStr},
    fs::File,
    io,
    os::{
        fd::AsRawFd,
        unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    },
    ptr,
};
type Ref = *const c_void;
#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOServiceMatching(class: *const c_char) -> Ref;
    fn IOServiceGetMatchingServices(port: u32, matching: Ref, it: *mut u32) -> i32;
    fn IOIteratorNext(it: u32) -> u32;
    fn IOIteratorIsValid(it: u32) -> u32;
    fn IOObjectRelease(obj: u32) -> i32;
    fn IOObjectConformsTo(obj: u32, class: *const c_char) -> u32;
    fn IORegistryEntryGetRegistryEntryID(obj: u32, id: *mut u64) -> i32;
    fn IORegistryEntryGetChildIterator(obj: u32, plane: *const c_char, it: *mut u32) -> i32;
    fn IORegistryEntryGetPath(obj: u32, plane: *const c_char, path: *mut c_char) -> i32;
    fn IORegistryEntryCreateCFProperty(obj: u32, key: Ref, allocator: Ref, options: u32) -> Ref;
}
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(obj: Ref);
    fn CFGetTypeID(obj: Ref) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFDictionaryGetTypeID() -> usize;
    fn CFDictionaryGetValue(dict: Ref, key: Ref) -> Ref;
    fn CFStringCreateWithCString(allocator: Ref, s: *const c_char, encoding: u32) -> Ref;
    fn CFStringGetCString(s: Ref, out: *mut c_char, len: isize, encoding: u32) -> u8;
}
#[link(name = "DiscRecording", kind = "framework")]
unsafe extern "C" {
    fn DRDeviceCopyDeviceForIORegistryEntryPath(path: Ref) -> Ref;
    fn DRDeviceIsValid(device: Ref) -> u8;
    fn DRDeviceCloseTray(device: Ref) -> i32;
    fn DRDeviceEjectMedia(device: Ref) -> i32;
}
const UTF8: u32 = 0x08000100;
struct Owned(Ref);
impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: only non-null Create/Copy results enter Owned.
        unsafe { CFRelease(self.0) }
    }
}
impl Owned {
    fn take(raw: Ref) -> Option<Self> {
        if raw.is_null() {
            None
        } else {
            Some(Self(raw))
        }
    }
    fn string(name: &CStr) -> Option<Self> {
        // SAFETY: name is NUL terminated and CoreFoundation copies it.
        Self::take(unsafe { CFStringCreateWithCString(ptr::null(), name.as_ptr(), UTF8) })
    }
    fn field(&self, key: &CStr) -> Option<String> {
        let k = Self::string(key)?;
        // SAFETY: dict and key remain live while copying the borrowed value.
        unsafe {
            if CFGetTypeID(self.0) != CFDictionaryGetTypeID() {
                return None;
            }
            text(CFDictionaryGetValue(self.0, k.0))
        }
    }
}
// SAFETY: caller keeps a CF value (or null) live through this copy.
unsafe fn text(value: Ref) -> Option<String> {
    let mut buf = [0i8; 512];
    unsafe {
        if value.is_null()
            || CFGetTypeID(value) != CFStringGetTypeID()
            || CFStringGetCString(value, buf.as_mut_ptr(), buf.len() as isize, UTF8) == 0
        {
            return None;
        }
        let s = CStr::from_ptr(buf.as_ptr()).to_str().ok()?.trim();
        (!s.is_empty() && !s.chars().any(char::is_control)).then(|| s.to_owned())
    }
}
struct Entry(u32);
impl Drop for Entry {
    fn drop(&mut self) {
        // SAFETY: Entry owns one nonzero registry or iterator handle.
        unsafe {
            IOObjectRelease(self.0);
        }
    }
}
impl Entry {
    fn id(&self) -> Option<u64> {
        let mut id = 0;
        // SAFETY: valid entry and writable output.
        (unsafe { IORegistryEntryGetRegistryEntryID(self.0, &mut id) } == 0 && id != 0)
            .then_some(id)
    }
    fn is(&self, class: &CStr) -> bool {
        // SAFETY: live entry and terminated class name.
        unsafe { IOObjectConformsTo(self.0, class.as_ptr()) != 0 }
    }
    fn property(&self, key: &CStr) -> Option<Owned> {
        let k = Owned::string(key)?;
        // SAFETY: k remains live and the created property is retained.
        Owned::take(unsafe { IORegistryEntryCreateCFProperty(self.0, k.0, ptr::null(), 0) })
    }
    fn children(&self) -> Option<Vec<Entry>> {
        let mut it = 0;
        // SAFETY: static plane and valid iterator output.
        let result =
            unsafe { IORegistryEntryGetChildIterator(self.0, c"IOService".as_ptr(), &mut it) };
        entries(result, it)
    }
    fn media(&self) -> Option<Option<(u64, String, Media)>> {
        let mut result = None;
        for driver in self.children()? {
            if !driver.is(c"IOBlockStorageDriver") {
                continue;
            }
            for child in driver.children()? {
                if !child.is(c"IOMedia") {
                    continue;
                }
                if result.is_some() {
                    return None;
                }
                let name = child.property(c"BSD Name")?;
                // SAFETY: property is retained for the copy.
                let disk = unsafe { text(name.0) }?;
                let media = if child.is(c"IOBDMedia") {
                    Media::BluRay
                } else if child.is(c"IODVDMedia") {
                    Media::Dvd
                } else if child.is(c"IOCDMedia") {
                    Media::Cd
                } else if child.is(c"IOHDDVDMedia") {
                    Media::HdDvd
                } else {
                    Media::Other(0)
                };
                result = Some((child.id()?, disk, media));
            }
        }
        Some(result)
    }
    fn describe(&self, volumes: &[macos::Volume]) -> Option<Optical> {
        let device = self.property(c"Device Characteristics");
        let field = |key: &CStr| {
            device
                .as_ref()
                .and_then(|d| d.field(key))
                .unwrap_or_default()
        };
        let info = DriveInfo {
            maker: field(c"Vendor Name"),
            model: field(c"Product Name"),
            firmware: field(c"Product Revision Level"),
            serial: field(c"Serial Number"),
            bus: self
                .property(c"Protocol Characteristics")
                .and_then(|p| p.field(c"Physical Interconnect"))
                .unwrap_or_default(),
            reads_known: true,
            reads_cd: true,
            reads_dvd: self.is(c"IODVDServices") || self.is(c"IOBDServices"),
            reads_bluray: self.is(c"IOBDServices"),
            ..Default::default()
        };
        mac_drive::snapshot(self.id()?, info, self.media()?, volumes)
    }
}
fn entries(status: i32, it: u32) -> Option<Vec<Entry>> {
    if status != 0 || it == 0 {
        return None;
    }
    let owner = Entry(it);
    let mut rows = Vec::new();
    for _ in 0..256 {
        // SAFETY: IOIteratorNext hands out retained entries until exhausted.
        let next = unsafe { IOIteratorNext(owner.0) };
        if next == 0 {
            // A registry change can invalidate an iterator mid-snapshot.
            // SAFETY: the owned iterator stays live for this call.
            return (unsafe { IOIteratorIsValid(owner.0) } != 0).then_some(rows);
        }
        rows.push(Entry(next));
    }
    None
}
fn services() -> Vec<Entry> {
    let mut found = std::collections::BTreeMap::new();
    for class in [c"IOBDServices", c"IODVDServices", c"IOCompactDiscServices"] {
        let mut it = 0;
        // SAFETY: the matching call consumes the dictionary even on failure.
        let status = unsafe {
            let matching = IOServiceMatching(class.as_ptr());
            if matching.is_null() {
                continue;
            }
            IOServiceGetMatchingServices(0, matching, &mut it)
        };
        for service in entries(status, it).unwrap_or_default() {
            if let Some(id) = service.id() {
                found.insert(id, service);
            }
        }
    }
    found.into_values().collect()
}
pub fn list() -> Vec<Optical> {
    let mounts = macos::mounted();
    services()
        .into_iter()
        .filter_map(|s| s.describe(&mounts))
        .collect()
}
pub fn tray(id: &str, close: bool) -> Result<(), String> {
    let _guard = crate::firmware::DEVICE
        .try_lock()
        .map_err(|_| "Drive is busy.")?;
    let current = mac_drive::selected(list(), id)?;
    let entry = services()
        .into_iter()
        .find(|s| s.describe(&macos::mounted()).as_ref() == Some(&current))
        .ok_or("Device changed.")?;
    let mut path = [0i8; 4096];
    let unavailable = "macOS cannot control this tray. Use Finder or the drive button.";
    // SAFETY: buffer exceeds io_string_t. Only the freshly selected service
    // supplies a registry path. The retained DRDevice lives through the call.
    let result = unsafe {
        if IORegistryEntryGetPath(entry.0, c"IOService".as_ptr(), path.as_mut_ptr()) != 0 {
            return Err(unavailable.into());
        }
        let name = Owned::string(CStr::from_ptr(path.as_ptr())).ok_or(unavailable)?;
        let dr =
            Owned::take(DRDeviceCopyDeviceForIORegistryEntryPath(name.0)).ok_or(unavailable)?;
        if DRDeviceIsValid(dr.0) == 0
            || entry.describe(&macos::mounted()).as_ref() != Some(&current)
        {
            return Err("Drive or media changed.".into());
        }
        if close {
            DRDeviceCloseTray(dr.0)
        } else {
            DRDeviceEjectMedia(dr.0)
        }
    };
    if result != 0 {
        return Err(format!("{unavailable} macOS status {result}."));
    }
    Ok(())
}
pub fn open(item: &Optical) -> io::Result<(File, u64, Option<u32>)> {
    let disk = item
        .disk
        .as_deref()
        .filter(|s| mac_drive::whole_disk(s))
        .ok_or(io::ErrorKind::NotFound)?;
    let node = format!("/dev/r{disk}");
    let before = std::fs::symlink_metadata(&node)?;
    if !before.file_type().is_char_device() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&node)?;
    let after = file.metadata()?;
    if !after.file_type().is_char_device()
        || before.rdev() != after.rdev()
        || before.ino() != after.ino()
        || mac_drive::current(&item.drive.root).as_ref() != Ok(item)
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut size = 0u32;
    let mut count = 0u64;
    // SAFETY: Darwin sys/disk.h DKIOCGETBLOCKSIZE and DKIOCGETBLOCKCOUNT
    // are read-only _IOR requests with 4-byte and 8-byte outputs respectively.
    unsafe {
        if libc::ioctl(file.as_raw_fd(), 0x40046418, &mut size) != 0
            || libc::ioctl(file.as_raw_fd(), 0x40086419, &mut count) != 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    let bytes = mac_drive::capacity(size, count).ok_or(io::ErrorKind::InvalidData)?;
    Ok((file, bytes, None))
}
