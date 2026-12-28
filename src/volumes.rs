// SPDX-License-Identifier: GPL-2.0-or-later
//! Disk Arbitration notifications for mounted, external USB rekordbox volumes.

use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr, CString, OsStr};
use std::fs::File;
use std::io::{self, ErrorKind};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr;
use std::sync::mpsc::{self, Receiver, Sender};

use core_foundation_sys::array::CFArrayRef;
use core_foundation_sys::base::{CFAllocatorRef, CFEqual, CFGetTypeID, CFRelease, CFTypeRef};
use core_foundation_sys::dictionary::{CFDictionaryGetValue, CFDictionaryRef};
use core_foundation_sys::number::{
    kCFBooleanFalse, kCFNumberSInt64Type, CFNumberGetTypeID, CFNumberGetValue,
};
use core_foundation_sys::runloop::{
    kCFRunLoopDefaultMode, CFRunLoopGetCurrent, CFRunLoopRef, CFRunLoopRun,
};
use core_foundation_sys::string::{
    kCFStringEncodingUTF8, CFStringGetCString, CFStringGetTypeID, CFStringRef,
};
use core_foundation_sys::url::{CFURLGetFileSystemRepresentation, CFURLGetTypeID};

use crate::link::{Eject, Export, VolumeChange};

type Session = *const c_void;
type Disk = *const c_void;
type DiskCallback = unsafe extern "C" fn(Disk, *mut c_void);
type DescriptionCallback = unsafe extern "C" fn(Disk, CFArrayRef, *mut c_void);

#[link(name = "DiskArbitration", kind = "framework")]
extern "C" {
    fn DASessionCreate(allocator: CFAllocatorRef) -> Session;
    fn DASessionScheduleWithRunLoop(session: Session, run_loop: CFRunLoopRef, mode: CFStringRef);
    fn DASessionUnscheduleFromRunLoop(session: Session, run_loop: CFRunLoopRef, mode: CFStringRef);
    fn DADiskGetBSDName(disk: Disk) -> *const c_char;
    fn DADiskCopyDescription(disk: Disk) -> CFDictionaryRef;
    fn DARegisterDiskAppearedCallback(
        session: Session,
        matching: CFDictionaryRef,
        callback: DiskCallback,
        context: *mut c_void,
    );
    fn DARegisterDiskDisappearedCallback(
        session: Session,
        matching: CFDictionaryRef,
        callback: DiskCallback,
        context: *mut c_void,
    );
    fn DARegisterDiskDescriptionChangedCallback(
        session: Session,
        matching: CFDictionaryRef,
        keys: CFArrayRef,
        callback: DescriptionCallback,
        context: *mut c_void,
    );
    static kDADiskDescriptionWatchVolumePath: CFArrayRef;
    static kDADiskDescriptionDeviceInternalKey: CFStringRef;
    static kDADiskDescriptionDeviceProtocolKey: CFStringRef;
    static kDADiskDescriptionMediaBlockSizeKey: CFStringRef;
    static kDADiskDescriptionMediaSizeKey: CFStringRef;
    static kDADiskDescriptionVolumeKindKey: CFStringRef;
    static kDADiskDescriptionVolumeNameKey: CFStringRef;
    static kDADiskDescriptionVolumePathKey: CFStringRef;
}

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOBSDNameMatching(port: u32, options: u32, name: *const c_char) -> CFDictionaryRef;
    fn IOServiceGetMatchingService(port: u32, matching: CFDictionaryRef) -> u32;
    fn IORegistryEntryGetRegistryEntryID(entry: u32, id: *mut u64) -> i32;
    fn IOObjectRelease(object: u32) -> i32;
}

fn media_id(bsd: &CStr) -> Option<u64> {
    // The matching dictionary is consumed by IOServiceGetMatchingService.
    unsafe {
        let matching = IOBSDNameMatching(0, 0, bsd.as_ptr());
        if matching.is_null() {
            return None;
        }
        let media = IOServiceGetMatchingService(0, matching);
        if media == 0 {
            return None;
        }
        let mut id = 0;
        let result = IORegistryEntryGetRegistryEntryID(media, &mut id);
        IOObjectRelease(media);
        (result == 0).then_some(id)
    }
}

pub(crate) struct Volume {
    bsd: CString,
    id: u64,
    pub(crate) path: std::path::PathBuf,
}

fn mount_source(path: &Path) -> Option<String> {
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(path.as_ptr(), &mut stat) } != 0 {
        return None;
    }
    let source = unsafe { CStr::from_ptr(stat.f_mntfromname.as_ptr()) };
    Some(source.to_string_lossy().into_owned())
}

impl Volume {
    /// Ejecting from a deck is Linux only so far.
    pub(crate) fn disk(&self) -> Option<&str> {
        None
    }

    pub(crate) fn check(&self) -> io::Result<()> {
        let expected = format!("/dev/{}", self.bsd.to_string_lossy());
        if media_id(&self.bsd) != Some(self.id)
            || !self.path.is_dir()
            || mount_source(&self.path).as_deref() != Some(expected.as_str())
        {
            return Err(io::Error::new(
                ErrorKind::NotFound,
                "USB volume was removed or remounted",
            ));
        }
        Ok(())
    }

    /// The volume mounted at `path`, for tests against a mounted disk image.
    #[cfg(test)]
    pub(crate) fn at(path: &Path) -> io::Result<Self> {
        let source = mount_source(path).ok_or_else(|| io::Error::from(ErrorKind::NotFound))?;
        let bsd = CString::new(source.trim_start_matches("/dev/")).unwrap();
        let id = media_id(&bsd).ok_or_else(|| io::Error::from(ErrorKind::NotFound))?;
        Ok(Self { bsd, id, path: path.to_owned() })
    }

    pub(crate) fn open(&self) -> io::Result<File> {
        let path = format!("/dev/r{}", self.bsd.to_string_lossy());
        let file = File::open(path)?;
        // Check after opening so a recycled disk name cannot route reads to a
        // different stick. Close after each request to let macOS eject normally.
        self.check()?;
        Ok(file)
    }
}

struct Description(CFDictionaryRef);

impl Description {
    fn get(&self, key: CFStringRef) -> CFTypeRef {
        unsafe { CFDictionaryGetValue(self.0, key.cast()) }
    }

    fn text(&self, key: CFStringRef) -> Option<String> {
        let value = self.get(key);
        let mut bytes = [0; 1024];
        if !value.is_null()
            && unsafe {
                CFGetTypeID(value) == CFStringGetTypeID()
                    && CFStringGetCString(
                        value.cast(),
                        bytes.as_mut_ptr(),
                        bytes.len() as _,
                        kCFStringEncodingUTF8,
                    ) != 0
            }
        {
            Some(
                unsafe { CStr::from_ptr(bytes.as_ptr()) }
                    .to_string_lossy()
                    .into_owned(),
            )
        } else {
            None
        }
    }

    fn number(&self, key: CFStringRef) -> Option<u64> {
        let value = self.get(key);
        let mut number: i64 = 0;
        if value.is_null()
            || !unsafe {
                CFGetTypeID(value) == CFNumberGetTypeID()
                    && CFNumberGetValue(
                        value.cast(),
                        kCFNumberSInt64Type,
                        (&mut number as *mut i64).cast(),
                    )
            }
        {
            return None;
        }
        number.try_into().ok()
    }

    /// The file system of an external USB volume the bridge can serve:
    /// "msdos" (FAT, read raw), or "exfat" or "hfs" (served from the mount).
    fn external_usb_kind(&self) -> Option<String> {
        let external = unsafe {
            let internal = self.get(kDADiskDescriptionDeviceInternalKey);
            !internal.is_null()
                && CFEqual(internal, kCFBooleanFalse.cast()) != 0
                && self.text(kDADiskDescriptionDeviceProtocolKey).as_deref() == Some("USB")
        };
        let kind = self.text(unsafe { kDADiskDescriptionVolumeKindKey })?;
        (external && matches!(kind.as_str(), "msdos" | "exfat" | "hfs")).then_some(kind)
    }
}

impl Drop for Description {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0.cast()) }
    }
}

struct Watcher {
    changes: Sender<VolumeChange>,
    mounted: HashMap<String, (u64, std::path::PathBuf)>,
}

impl Watcher {
    fn remove(&mut self, device: &str) {
        if self.mounted.remove(device).is_some() {
            let _ = self
                .changes
                .send(VolumeChange::Unmounted(device.to_owned()));
        }
    }

    fn update(&mut self, disk: Disk, bsd: &CStr, device: &str) {
        let description = unsafe { DADiskCopyDescription(disk) };
        if description.is_null() {
            return;
        }
        let description = Description(description);
        let path = description.get(unsafe { kDADiskDescriptionVolumePathKey });
        let kind = description.external_usb_kind();
        let Some(kind) = kind.filter(|_| {
            !path.is_null() && unsafe { CFGetTypeID(path) == CFURLGetTypeID() }
        }) else {
            self.remove(device);
            return;
        };
        let Some(id) = media_id(bsd) else { return };
        let mut buf = [0; 1024];
        if unsafe {
            CFURLGetFileSystemRepresentation(path.cast(), 0, buf.as_mut_ptr(), buf.len() as _)
        } == 0
        {
            self.remove(device);
            return;
        }
        let path = unsafe { CStr::from_ptr(buf.as_ptr().cast()) };
        let path = Path::new(OsStr::from_bytes(path.to_bytes()));
        if !path.join("PIONEER/rekordbox/export.pdb").is_file()
            && !path.join(".PIONEER/rekordbox/export.pdb").is_file()
        {
            self.remove(device);
            return;
        }
        if self.mounted.get(device) == Some(&(id, path.to_owned())) {
            return;
        }
        self.remove(device);
        let name = description
            .text(unsafe { kDADiskDescriptionVolumeNameKey })
            .unwrap_or_else(|| device.to_owned());
        let volume = Volume {
            bsd: bsd.to_owned(),
            id,
            path: path.to_owned(),
        };
        let export = if kind == "msdos" {
            let size = description.number(unsafe { kDADiskDescriptionMediaSizeKey });
            let block = description.number(unsafe { kDADiskDescriptionMediaBlockSizeKey });
            let Some(size) = size.filter(|&size| size >= 512 && block == Some(512)) else {
                eprintln!("USB volume {device}: expected a 512-byte-sector device");
                return;
            };
            Export::usb(volume, name, size)
        } else {
            let label = if kind == "exfat" { "exFAT" } else { "Mac OS Extended" };
            Export::mounted(volume, name, label)
        };
        match export {
            Ok(export) => {
                self.mounted
                    .insert(device.to_owned(), (id, path.to_owned()));
                let _ = self
                    .changes
                    .send(VolumeChange::Mounted(device.to_owned(), export));
            }
            Err(error) if error.kind() == ErrorKind::PermissionDenied => {
                eprintln!(
                    "USB volume {device}: raw read access denied; run the built bridge with sudo"
                );
            }
            Err(error) => eprintln!("USB volume {device}: {error}"),
        }
    }
}

unsafe fn disk_name(disk: &Disk) -> Option<(&CStr, &str)> {
    let bsd = DADiskGetBSDName(*disk);
    if bsd.is_null() {
        return None;
    }
    let bsd = CStr::from_ptr(bsd);
    let name = bsd.to_str().ok()?;
    let suffix = name.strip_prefix("disk")?;
    suffix
        .split('s')
        .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        .then_some((bsd, name))
}

// Disk Arbitration invokes all three callbacks on the same thread. The context
// points to that thread's Watcher until its session is unscheduled.
unsafe extern "C" fn appeared(disk: Disk, context: *mut c_void) {
    if let Some((bsd, name)) = disk_name(&disk) {
        (*context.cast::<Watcher>()).update(disk, bsd, name);
    }
}

unsafe extern "C" fn changed(disk: Disk, _keys: CFArrayRef, context: *mut c_void) {
    appeared(disk, context);
}

unsafe extern "C" fn disappeared(disk: Disk, context: *mut c_void) {
    if let Some((_, name)) = disk_name(&disk) {
        (*context.cast::<Watcher>()).remove(name);
    }
}

pub(crate) fn watch() -> io::Result<(Receiver<VolumeChange>, Option<Sender<Eject>>)> {
    let (changes, events) = mpsc::channel();
    let (started, ready) = mpsc::sync_channel(0);
    std::thread::Builder::new()
        .name("usb-volumes".into())
        .spawn(move || unsafe {
            let mut watcher = Watcher {
                changes,
                mounted: HashMap::new(),
            };
            let session = DASessionCreate(ptr::null());
            if session.is_null() {
                return;
            }
            let context = (&mut watcher as *mut Watcher).cast();
            let run_loop = CFRunLoopGetCurrent();
            let mode = kCFRunLoopDefaultMode;
            DARegisterDiskAppearedCallback(session, ptr::null(), appeared, context);
            DARegisterDiskDescriptionChangedCallback(
                session,
                ptr::null(),
                kDADiskDescriptionWatchVolumePath,
                changed,
                context,
            );
            DARegisterDiskDisappearedCallback(session, ptr::null(), disappeared, context);
            DASessionScheduleWithRunLoop(session, run_loop, mode);
            if started.send(()).is_ok() {
                CFRunLoopRun();
            }
            DASessionUnscheduleFromRunLoop(session, run_loop, mode);
            CFRelease(session);
        })?;
    ready
        .recv()
        .map_err(|_| io::Error::other("could not start macOS Disk Arbitration"))?;
    println!("Watching for mounted USB rekordbox exports");
    Ok((events, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_source_reports_the_root_volume() {
        assert!(mount_source(Path::new("/")).is_some());
    }

    #[test]
    fn a_missing_media_id_fails_the_volume_check() {
        let volume = Volume {
            bsd: CString::new("usbdjlink-not-a-disk").unwrap(),
            id: 1,
            path: std::path::PathBuf::from("/"),
        };
        assert!(volume.check().is_err());
    }
}
