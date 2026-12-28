// SPDX-License-Identifier: GPL-2.0-or-later
//! Mounted USB rekordbox sticks on Linux and Windows, found by polling.
//!
//! macOS gets Disk Arbitration events and reads FAT sticks raw (volumes.rs).
//! Here every stick, whatever its file system, is served from its mount as a
//! synthesized FAT32 volume ([`Export::mounted`]), so the bridge needs no raw
//! device access and no root. Cues and History are written through the mount.
//!
//! Linux: a stick is a mount in `/proc/self/mounts` whose block device sits
//! on a USB bus in sysfs. Windows: a drive letter of a removable or fixed
//! (USB hard drive) volume other than the system drive. On both, only volumes
//! holding a rekordbox `export.pdb` are offered.
//!
//! A stick can be mounted more than once, by a desktop session and an automount
//! rule for instance, and not every mount point need be readable by this user.
//! It is served from the first one whose library can be reached.
//!
//! Linux: USB STOP on a deck ejects a stick. The watcher first takes it out of
//! service, which closes its files, then unmounts every mount of the disk.

use std::collections::HashMap;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use crate::link::{Eject, Ejected, Export, VolumeChange};

const POLL: Duration = Duration::from_secs(1);
/// How often, and for how long, an eject retries a mount that is still busy.
const EJECT_RETRY: Duration = Duration::from_millis(200);
const EJECT_LIMIT: Duration = Duration::from_secs(10);
const PDB_PATHS: [&str; 2] = [
    "PIONEER/rekordbox/export.pdb",
    ".PIONEER/rekordbox/export.pdb",
];

/// What tells one mounting of a stick from another at the same place.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Identity {
    /// Linux: the canonical block device. Windows: the volume serial number.
    source: String,
}

/// A mounted stick, as found by one scan.
#[derive(Clone, Debug)]
struct Found {
    /// Short device name for logs and offers: `sdb1`, `E:`.
    device: String,
    /// The whole disk it is on: `sdb`. Empty where sticks cannot be ejected.
    disk: String,
    path: PathBuf,
    label: String,
    file_system: String,
    identity: Identity,
}

pub(crate) struct Volume {
    pub(crate) path: PathBuf,
    identity: Identity,
    disk: String,
}

impl Volume {
    /// The disk to eject this stick by, where the bridge can.
    pub(crate) fn disk(&self) -> Option<&str> {
        (!self.disk.is_empty()).then_some(self.disk.as_str())
    }

    /// Fails once the stick is gone or something else is mounted in its place.
    pub(crate) fn check(&self) -> io::Result<()> {
        match identity_at(&self.path) {
            Some(identity) if identity == self.identity && self.path.is_dir() => Ok(()),
            _ => Err(io::Error::new(
                ErrorKind::NotFound,
                "USB volume was removed or remounted",
            )),
        }
    }

    /// The volume mounted at `path`, for tests against a mounted stick.
    #[cfg(test)]
    pub(crate) fn at(path: &Path) -> io::Result<Self> {
        let identity = identity_at(path).ok_or_else(|| io::Error::from(ErrorKind::NotFound))?;
        Ok(Self {
            path: path.to_owned(),
            identity,
            disk: String::new(),
        })
    }
}

/// Whether the rekordbox library under `path` can be reached, or why not.
fn library(path: &Path) -> Result<(), String> {
    let mut reason = format!("no {}", PDB_PATHS[0]);
    for pdb in PDB_PATHS {
        match std::fs::metadata(path.join(pdb)) {
            Ok(meta) if meta.is_file() => return Ok(()),
            Err(error) if error.kind() != ErrorKind::NotFound => reason = error.to_string(),
            _ => {}
        }
    }
    Err(reason)
}

/// What is being served: device -> (identity, path).
type Served = HashMap<String, (Identity, PathBuf)>;

fn is_served(served: &Served, stick: &Found) -> bool {
    served
        .get(&stick.device)
        .is_some_and(|(identity, path)| identity == &stick.identity && path == &stick.path)
}

/// One usable mount per device, and the mounts of devices that have none, with
/// the reason. The mount being served stays the choice while it is usable.
fn select(
    mut mounted: Vec<Found>,
    served: &Served,
    usable: impl Fn(&Path) -> Result<(), String>,
) -> (Vec<Found>, Vec<(Found, String)>) {
    mounted.sort_by_key(|stick| !is_served(served, stick));
    let mut chosen: Vec<Found> = Vec::new();
    let mut skipped = Vec::new();
    for stick in mounted {
        if chosen.iter().any(|other| other.device == stick.device) {
            continue;
        }
        match usable(&stick.path) {
            Ok(()) => chosen.push(stick),
            Err(reason) => skipped.push((stick, reason)),
        }
    }
    skipped.retain(|(stick, _)| !chosen.iter().any(|other| other.device == stick.device));
    (chosen, skipped)
}

struct Ejecting {
    request: Eject,
    deadline: Instant,
}

/// One go at unmounting every mount of a disk. `None`: busy, worth another go.
fn unmount_disk(
    disk: &str,
    scan: impl Fn() -> Vec<Found>,
    unmount: impl Fn(&Found) -> Result<(), Unmount>,
    held: impl Fn(&str) -> bool,
) -> Option<Ejected> {
    let mounted = || scan().into_iter().filter(|stick| stick.disk == disk);
    for stick in mounted() {
        match unmount(&stick) {
            Ok(()) => {}
            Err(Unmount::Busy) => return None,
            Err(Unmount::Failed(reason)) => {
                eprintln!("Cannot unmount {}: {reason}", stick.path.display());
                return Some(Ejected::Failed);
            }
        }
    }
    // Safe to remove only once nothing is mounted, here or where this mount
    // table does not show it (a service can have a mount namespace of its own).
    (mounted().next().is_none() && !held(disk)).then_some(Ejected::Done)
}

enum Unmount {
    Busy,
    Failed(String),
}

/// Watch for rekordbox sticks being mounted and removed. Also returns where to
/// ask for a stick to be ejected, on systems where that works.
pub(crate) fn watch() -> io::Result<(Receiver<VolumeChange>, Option<Sender<Eject>>)> {
    let (changes, receiver) = mpsc::channel();
    let (ejector, requests) = mpsc::channel::<Eject>();
    std::thread::Builder::new()
        .name("usb volume scan".into())
        .spawn(move || {
            platform::quiet_errors();
            let mut served = Served::new();
            // Mounts that failed to open, not retried until they change.
            let mut failed: HashMap<PathBuf, Identity> = HashMap::new();
            // Mounts reported as skipped, and why, so each is logged once.
            let mut reported: HashMap<PathBuf, (Identity, String)> = HashMap::new();
            let mut ejecting: Vec<Ejecting> = Vec::new();
            loop {
                let mut mounted = platform::scan();
                // Out of service first, so nothing the bridge does keeps it busy.
                mounted.retain(|stick| {
                    !ejecting.iter().any(|eject| eject.request.disk == stick.disk)
                });
                failed.retain(|path, identity| {
                    mounted
                        .iter()
                        .any(|stick| &stick.path == path && &stick.identity == identity)
                });
                mounted.retain(|stick| failed.get(&stick.path) != Some(&stick.identity));
                let (found, skipped) = select(mounted, &served, library);
                let mut now = HashMap::new();
                for (stick, reason) in skipped {
                    let entry = (stick.identity, reason);
                    if reported.get(&stick.path) != Some(&entry) {
                        eprintln!(
                            "Skipping {} at {}: {}",
                            stick.device,
                            stick.path.display(),
                            entry.1
                        );
                    }
                    now.insert(stick.path, entry);
                }
                reported = now;
                let gone: Vec<String> = served
                    .iter()
                    .filter(|(device, (identity, path))| {
                        !found.iter().any(|stick| {
                            &stick.device == *device
                                && &stick.identity == identity
                                && &stick.path == path
                        })
                    })
                    .map(|(device, _)| device.clone())
                    .collect();
                for device in gone {
                    served.remove(&device);
                    if changes.send(VolumeChange::Unmounted(device)).is_err() {
                        return;
                    }
                }
                for stick in found {
                    if served.contains_key(&stick.device) {
                        continue;
                    }
                    let volume = Volume {
                        path: stick.path.clone(),
                        identity: stick.identity.clone(),
                        disk: stick.disk.clone(),
                    };
                    match Export::mounted(volume, stick.label.clone(), &stick.file_system) {
                        Ok(export) => {
                            served.insert(
                                stick.device.clone(),
                                (stick.identity.clone(), stick.path.clone()),
                            );
                            if changes
                                .send(VolumeChange::Mounted(stick.device, export))
                                .is_err()
                            {
                                return;
                            }
                        }
                        Err(error) => {
                            eprintln!("USB volume {}: {error}", stick.device);
                            failed.insert(stick.path, stick.identity);
                        }
                    }
                }
                ejecting.retain(|eject| {
                    let disk = &eject.request.disk;
                    let result = match unmount_disk(
                        disk,
                        platform::scan,
                        platform::unmount,
                        platform::held,
                    ) {
                        None if Instant::now() >= eject.deadline => {
                            eprintln!("Cannot eject {disk}: another program is using it");
                            Ejected::InUse
                        }
                        None => return true,
                        Some(result) => result,
                    };
                    if result == Ejected::Done {
                        println!("Safe to remove: {disk}");
                    }
                    let _ = eject.request.done.send(result);
                    false
                });
                let wait = if ejecting.is_empty() { POLL } else { EJECT_RETRY };
                match requests.recv_timeout(wait) {
                    Ok(request) => ejecting.push(Ejecting {
                        request,
                        deadline: Instant::now() + EJECT_LIMIT,
                    }),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => std::thread::sleep(wait),
                }
            }
        })?;
    Ok((receiver, platform::CAN_EJECT.then_some(ejector)))
}

fn identity_at(path: &Path) -> Option<Identity> {
    platform::identity_at(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DESKTOP: &str = "/media/dj/FABI";
    const RULE: &str = "/media/usb/sda1";

    fn mount(device: &str, path: &str) -> Found {
        Found {
            device: device.into(),
            path: path.into(),
            label: "FABI".into(),
            file_system: "vfat".into(),
            disk: device.trim_end_matches(|c: char| c.is_ascii_digit()).into(),
            identity: Identity {
                source: format!("/dev/{device}"),
            },
        }
    }

    fn paths(found: &[Found]) -> Vec<&str> {
        found.iter().map(|stick| stick.path.to_str().unwrap()).collect()
    }

    #[test]
    fn unreadable_first_mount_falls_back_to_the_second() {
        let mounted = vec![mount("sda1", DESKTOP), mount("sda1", RULE)];
        let (chosen, skipped) = select(mounted, &Served::new(), |path| {
            if path == Path::new(RULE) {
                Ok(())
            } else {
                Err("denied".into())
            }
        });
        assert_eq!(paths(&chosen), [RULE]);
        assert!(skipped.is_empty());
    }

    #[test]
    fn a_stick_is_chosen_once_and_keeps_the_mount_being_served() {
        let mounted = vec![mount("sda1", DESKTOP), mount("sda1", RULE)];
        let (chosen, _) = select(mounted.clone(), &Served::new(), |_| Ok(()));
        assert_eq!(paths(&chosen), [DESKTOP]);
        let identity = mounted[1].identity.clone();
        let served = Served::from([("sda1".into(), (identity, RULE.into()))]);
        let (chosen, _) = select(mounted, &served, |_| Ok(()));
        assert_eq!(paths(&chosen), [RULE]);
    }

    #[test]
    fn a_stick_without_a_usable_mount_is_reported() {
        let mounted = vec![mount("sda1", DESKTOP), mount("sda1", RULE)];
        let (chosen, skipped) = select(mounted, &Served::new(), |_| Err("denied".into()));
        assert!(chosen.is_empty());
        assert_eq!(skipped.len(), 2);
        assert_eq!(skipped[0].1, "denied");
    }

    /// Runs one go at ejecting `sda` over a mount table that `unmount` edits.
    fn eject(
        table: &[(&str, &str)],
        held: bool,
        unmount: impl Fn(&mut Vec<Found>, &Found) -> Result<(), Unmount>,
    ) -> (Option<Ejected>, Vec<String>) {
        let table = std::cell::RefCell::new(
            table.iter().map(|(device, path)| mount(device, path)).collect::<Vec<_>>(),
        );
        let result = unmount_disk(
            "sda",
            || table.borrow().clone(),
            |stick| unmount(&mut table.borrow_mut(), stick),
            |_| held,
        );
        let left = paths(&table.borrow()).into_iter().map(str::to_owned).collect();
        (result, left)
    }

    #[test]
    fn eject_unmounts_every_mount_of_the_disk_and_no_other() {
        let table = [("sda1", DESKTOP), ("sda1", RULE), ("sda2", "/mnt/two"), ("sdb1", "/mnt/b")];
        let (result, left) = eject(&table, false, |table, stick| {
            table.retain(|other| other.path != stick.path);
            Ok(())
        });
        assert_eq!(result, Some(Ejected::Done));
        assert_eq!(left, ["/mnt/b"]);
    }

    #[test]
    fn eject_is_only_done_when_nothing_is_left_mounted() {
        let table = [("sda1", RULE)];
        // Reported as unmounted, but an automounter put it straight back.
        assert_eq!(eject(&table, false, |_, _| Ok(())).0, None);
        assert_eq!(eject(&table, false, |_, _| Err(Unmount::Busy)).0, None);
        let denied = eject(&table, false, |_, _| Err(Unmount::Failed("denied".into())));
        assert_eq!(denied, (Some(Ejected::Failed), vec![RULE.to_owned()]));
        assert_eq!(eject(&[], false, |_, _| unreachable!()).0, Some(Ejected::Done));
        // Still mounted in another mount namespace.
        assert_eq!(eject(&[], true, |_, _| unreachable!()).0, None);
    }

    #[test]
    fn library_is_found_or_says_why_not() {
        let dir = std::env::temp_dir().join(format!("usbdjlink-library-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("PIONEER/rekordbox")).unwrap();
        assert_eq!(library(&dir), Err(format!("no {}", PDB_PATHS[0])));
        std::fs::write(dir.join(PDB_PATHS[0]), b"").unwrap();
        assert_eq!(library(&dir), Ok(()));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::{Found, Identity, Unmount};
    use std::path::{Path, PathBuf};
    use std::process::Command;

    pub(super) const CAN_EJECT: bool = true;

    /// Unmount normally, never forced or lazily: success has to mean that
    /// everything is on the stick. `umount` works for root, for `user` mounts
    /// in fstab and for a desktop session's own mounts; udisks covers what
    /// polkit allows.
    pub(super) fn unmount(stick: &Found) -> Result<(), Unmount> {
        let error = match run(Command::new("umount").arg("--").arg(&stick.path)) {
            Ok(()) => return Ok(()),
            Err(error) if error.contains("busy") => return Err(Unmount::Busy),
            Err(error) => error,
        };
        let mut udisks = Command::new("udisksctl");
        udisks
            .args(["unmount", "--no-user-interaction", "--block-device"])
            .arg(&stick.identity.source);
        match run(&mut udisks) {
            Ok(()) => Ok(()),
            Err(reason) if reason.contains("busy") => Err(Unmount::Busy),
            Err(reason) => Err(Unmount::Failed(format!("{error}; {reason}"))),
        }
    }

    /// Whether the kernel still holds the disk or a partition of it for a
    /// mount, in any mount namespace: an exclusive open is then refused. A user
    /// who may not open the disk gets no answer, and the mount table decides.
    pub(super) fn held(disk: &str) -> bool {
        use std::os::unix::fs::OpenOptionsExt;
        const O_EXCL: i32 = 0o200;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(O_EXCL)
            .open(Path::new("/dev").join(disk))
            .is_err_and(|error| error.kind() == std::io::ErrorKind::ResourceBusy)
    }

    fn run(command: &mut Command) -> Result<(), String> {
        let name = command.get_program().to_string_lossy().into_owned();
        match command.env("LC_ALL", "C").output() {
            Ok(output) if output.status.success() => Ok(()),
            Ok(output) => Err(String::from_utf8_lossy(&output.stderr).trim().to_owned()),
            Err(error) => Err(format!("{name}: {error}")),
        }
    }

    /// The disk a partition is on, from its place in sysfs (`.../sdb/sdb1`).
    fn disk(name: &str) -> Option<String> {
        let sys = Path::new("/sys/class/block").join(name).canonicalize().ok()?;
        if !sys.join("partition").exists() {
            return Some(name.to_owned());
        }
        Some(sys.parent()?.file_name()?.to_str()?.to_owned())
    }

    pub(super) fn quiet_errors() {}

    /// A mount table entry: device, mount point, file system type.
    struct Mount {
        source: String,
        point: PathBuf,
        kind: String,
    }

    /// Undo the mount table's octal escapes (`\040` for a space).
    fn unescape(field: &str) -> String {
        let bytes = field.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\\' && i + 4 <= bytes.len() {
                let digits = std::str::from_utf8(&bytes[i + 1..i + 4]).unwrap_or("");
                if let Ok(value) = u8::from_str_radix(digits, 8) {
                    out.push(value);
                    i += 4;
                    continue;
                }
            }
            out.push(bytes[i]);
            i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    fn mounts() -> Vec<Mount> {
        let table = std::fs::read_to_string("/proc/self/mounts").unwrap_or_default();
        parse_mounts(&table)
    }

    fn parse_mounts(table: &str) -> Vec<Mount> {
        table
            .lines()
            .filter_map(|line| {
                let mut fields = line.split(' ');
                let source = unescape(fields.next()?);
                let point = PathBuf::from(unescape(fields.next()?));
                let kind = fields.next()?.to_owned();
                source.starts_with("/dev/").then_some(Mount {
                    source,
                    point,
                    kind,
                })
            })
            .collect()
    }

    /// The canonical block device, if it hangs off a USB bus.
    fn usb_device(source: &str) -> Option<PathBuf> {
        let device = Path::new(source).canonicalize().ok()?;
        let name = device.file_name()?;
        // Loop devices stand in for sticks in tools/check_usbb_eject.py.
        #[cfg(debug_assertions)]
        if std::env::var_os("USBDJLINK_TEST_DISK").is_some_and(|disk| device == Path::new(&disk)) {
            return Some(device);
        }
        let sys = Path::new("/sys/class/block")
            .join(name)
            .canonicalize()
            .ok()?;
        sys.components()
            .any(|part| part.as_os_str().to_string_lossy().starts_with("usb"))
            .then_some(device)
    }

    /// The file system label udev publishes for a device, if any.
    fn label(device: &Path) -> Option<String> {
        for entry in std::fs::read_dir("/dev/disk/by-label").ok()?.flatten() {
            if entry.path().canonicalize().ok().as_deref() == Some(device) {
                return Some(unescape_udev(&entry.file_name().to_string_lossy()));
            }
        }
        None
    }

    /// Undo udev's `\x20`-style escapes in a by-label link name.
    fn unescape_udev(name: &str) -> String {
        let mut out = Vec::new();
        let bytes = name.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i..].starts_with(b"\\x") && i + 4 <= bytes.len() {
                let digits = std::str::from_utf8(&bytes[i + 2..i + 4]).unwrap_or("");
                if let Ok(value) = u8::from_str_radix(digits, 16) {
                    out.push(value);
                    i += 4;
                    continue;
                }
            }
            out.push(bytes[i]);
            i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    pub(super) fn scan() -> Vec<Found> {
        let mut found: Vec<Found> = Vec::new();
        for mount in mounts() {
            let Some(device) = usb_device(&mount.source) else {
                continue;
            };
            let source = device.to_string_lossy().into_owned();
            let name = device
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| source.clone());
            let label = label(&device).unwrap_or_else(|| {
                mount
                    .point
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| name.clone())
            });
            found.push(Found {
                disk: disk(&name).unwrap_or_default(),
                device: name,
                path: mount.point,
                label,
                file_system: mount.kind,
                identity: Identity { source },
            });
        }
        found
    }

    pub(super) fn identity_at(path: &Path) -> Option<Identity> {
        // The last mount at a point is the one in effect.
        let mount = mounts()
            .into_iter()
            .rev()
            .find(|mount| mount.point == path)?;
        let device = Path::new(&mount.source).canonicalize().ok()?;
        Some(Identity {
            source: device.to_string_lossy().into_owned(),
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn mount_table_escapes_are_undone() {
            let table = "/dev/sdb1 /media/dj/DJ\\040USB vfat rw 0 0\n\
                         proc /proc proc rw 0 0\n";
            let mounts = parse_mounts(table);
            assert_eq!(mounts.len(), 1);
            assert_eq!(mounts[0].source, "/dev/sdb1");
            assert_eq!(mounts[0].point, PathBuf::from("/media/dj/DJ USB"));
            assert_eq!(mounts[0].kind, "vfat");
        }

        #[test]
        fn udev_label_escapes_are_undone() {
            assert_eq!(unescape_udev("DJ\\x20USB"), "DJ USB");
            assert_eq!(unescape_udev("PLAIN"), "PLAIN");
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::{Found, Identity, Unmount};
    use std::path::{Path, PathBuf};

    pub(super) const CAN_EJECT: bool = false;

    pub(super) fn unmount(_: &Found) -> Result<(), Unmount> {
        Err(Unmount::Failed("not supported on Windows".into()))
    }

    pub(super) fn held(_: &str) -> bool {
        true
    }

    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    const SEM_FAILCRITICALERRORS: u32 = 0x0001;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetLogicalDrives() -> u32;
        fn GetDriveTypeW(root: *const u16) -> u32;
        fn GetVolumeInformationW(
            root: *const u16,
            name: *mut u16,
            name_len: u32,
            serial: *mut u32,
            max_component: *mut u32,
            flags: *mut u32,
            file_system: *mut u16,
            file_system_len: u32,
        ) -> i32;
        fn SetThreadErrorMode(mode: u32, old: *mut u32) -> i32;
    }

    /// No "insert a disk" dialog for an empty card reader slot.
    pub(super) fn quiet_errors() {
        let mut old = 0;
        // SAFETY: plain flags and a valid out pointer.
        unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, &mut old) };
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    fn text(buf: &[u16]) -> String {
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end])
    }

    struct Info {
        label: String,
        file_system: String,
        serial: u32,
    }

    fn info(root: &str) -> Option<Info> {
        let root = wide(root);
        let mut name = [0u16; 261];
        let mut file_system = [0u16; 261];
        let mut serial = 0;
        // SAFETY: a NUL-terminated root and buffers of the lengths passed.
        let ok = unsafe {
            GetVolumeInformationW(
                root.as_ptr(),
                name.as_mut_ptr(),
                name.len() as u32,
                &mut serial,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                file_system.as_mut_ptr(),
                file_system.len() as u32,
            )
        };
        (ok != 0).then(|| Info {
            label: text(&name),
            file_system: text(&file_system),
            serial,
        })
    }

    fn system_drive() -> Option<char> {
        std::env::var("SystemDrive")
            .ok()
            .and_then(|drive| drive.chars().next())
            .map(|letter| letter.to_ascii_uppercase())
    }

    pub(super) fn scan() -> Vec<Found> {
        let system = system_drive();
        // SAFETY: no arguments.
        let drives = unsafe { GetLogicalDrives() };
        let mut found = Vec::new();
        for (bit, letter) in ('A'..='Z').enumerate() {
            if drives & (1 << bit) == 0 || Some(letter) == system {
                continue;
            }
            let root = format!("{letter}:\\");
            // SAFETY: a NUL-terminated root path.
            let kind = unsafe { GetDriveTypeW(wide(&root).as_ptr()) };
            if kind != DRIVE_REMOVABLE && kind != DRIVE_FIXED {
                continue;
            }
            let Some(info) = info(&root) else { continue };
            let device = format!("{letter}:");
            found.push(Found {
                label: if info.label.is_empty() {
                    device.clone()
                } else {
                    info.label
                },
                device,
                disk: String::new(),
                path: PathBuf::from(root),
                file_system: info.file_system,
                identity: Identity {
                    source: format!("{:08X}", info.serial),
                },
            });
        }
        found
    }

    pub(super) fn identity_at(path: &Path) -> Option<Identity> {
        let root = path.to_str()?;
        let root = if root.ends_with('\\') {
            root.to_owned()
        } else {
            format!("{root}\\")
        };
        info(&root).map(|info| Identity {
            source: format!("{:08X}", info.serial),
        })
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod platform {
    use super::{Found, Identity};
    use std::path::Path;

    pub(super) fn quiet_errors() {}

    pub(super) fn scan() -> Vec<Found> {
        Vec::new()
    }

    pub(super) fn identity_at(_: &Path) -> Option<Identity> {
        None
    }
}
