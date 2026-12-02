//! Mounted file systems, from the kernel's own table (`/proc/self/mountinfo`): which one a path
//! is on, whether it is a network share or a removable disk, and how full it is. No daemon is
//! asked, so nothing here blocks on one; the table is small and reading it is cheap.

use std::path::{Path, PathBuf};

use flume::Sender;

/// A mounted file system.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    /// Where it is mounted.
    pub point: PathBuf,
    /// What is mounted: a device (`/dev/sda1`), a server share, or a name for the kernel's own
    /// (`tmpfs`).
    pub source: String,
    /// The file system as the kernel names it (`ext4`, `vfat`, `btrfs`, `nfs4`, `fuse.sshfs`).
    pub kind: String,
    /// The device's numbers in the table (`8:1`), by which `/sys` knows it; empty for none.
    pub device: String,
    /// The mount options as the table has them (`rw,noatime`): some say what the desktop makes
    /// of the mount.
    pub options: String,
}

/// The file systems that are one program's own view of a file or a folder, mounted by it for
/// its own use while it runs (an AppImage, a snapshot tool's image): a program's name follows
/// the `fuse.`. Network file systems of FUSE (`fuse.sshfs`, GVfs) are named in [`NETWORK`].
const PROGRAM_FUSE: &str = "fuse.";

/// The file systems read from a disc: a CD, a DVD, a Blu-ray.
const OPTICAL: &[&str] = &["iso9660", "udf"];

/// Where the system keeps its own files, which are no drive to show even where they are a
/// mount of their own: the boot loaders', the package managers' and the containers' folders.
const SYSTEM_PATHS: &[&str] = &[
    "/boot",
    "/efi",
    "/snap",
    "/var/lib",
    "/var/cache",
    "/usr",
    "/etc",
];

/// A mount option that says the desktop doesn't show the mount (`x-gvfs-hide`, as GVfs and
/// udisks read it).
const HIDDEN_OPTION: &str = "x-gvfs-hide";

/// The file systems that are another computer's storage.
const NETWORK: &[&str] = &[
    "afs",
    "ceph",
    "cifs",
    "fuse.gvfsd-fuse",
    "fuse.sshfs",
    "glusterfs",
    "lustre",
    "nfs",
    "nfs4",
    "smbfs",
    "smb3",
    "sshfs",
];

/// The file systems that are the kernel's bookkeeping, or one program's view of files
/// (containers' layers, packages, portals): nothing a file explorer shows as a drive.
const NOT_A_DRIVE: &[&str] = &[
    "autofs",
    "bdev",
    "binfmt_misc",
    "bpf",
    "cgroup",
    "cgroup2",
    "configfs",
    "debugfs",
    "devpts",
    "devtmpfs",
    "efivarfs",
    "fusectl",
    "fuse.portal",
    "hugetlbfs",
    "mqueue",
    "nsfs",
    "overlay",
    "proc",
    "pstore",
    "ramfs",
    "securityfs",
    "selinuxfs",
    "squashfs",
    "sysfs",
    "tmpfs",
    "tracefs",
];

impl Mount {
    /// Whether files on it live on another computer (an NFS or SMB share, SFTP, a phone or a
    /// network folder GVfs mounted for its program).
    pub fn is_network(&self) -> bool {
        NETWORK.contains(&self.kind.as_str())
    }

    /// Whether it is a drive to show, as the desktops' file managers do: not the kernel's own
    /// file systems, nor one the desktop asked to hide, nor the system's own folders that are
    /// a mount of their own. The root file system always is one.
    pub fn is_drive(&self) -> bool {
        self.point == Path::new("/")
            || (!NOT_A_DRIVE.contains(&self.kind.as_str())
                && !self.a_programs_own()
                && !self.hidden()
                && !self.in_a_system_folder()
                && !self.in_a_private_folder())
    }

    /// Whether it is a FUSE file system a program mounted for itself ([`PROGRAM_FUSE`]) or GVfs's
    /// own root folder, whose subfolders are the shares ([`Mount::share`]).
    fn a_programs_own(&self) -> bool {
        self.kind.starts_with(PROGRAM_FUSE) && !self.is_network()
            || (self.kind == "fuse.gvfsd-fuse"
                && self.point.file_name().is_some_and(|name| name == "gvfs"))
    }

    /// Whether it is mounted where only the program that made it looks: a folder whose name
    /// starts with a dot, or the temp folders.
    fn in_a_private_folder(&self) -> bool {
        let point = self.point.to_string_lossy();
        self.point
            .components()
            .any(|component| component.as_os_str().to_string_lossy().starts_with('.'))
            || point == "/tmp"
            || point.starts_with("/tmp/")
            || point == "/var/tmp"
            || point.starts_with("/var/tmp/")
    }

    /// Whether the mount options ask the desktop to leave it out.
    fn hidden(&self) -> bool {
        self.options
            .split(',')
            .any(|option| option == HIDDEN_OPTION)
    }

    /// Whether it is mounted in one of the system's own folders ([`SYSTEM_PATHS`]: `/boot`,
    /// `/snap/...`, `/usr`...). Removable disks appear under `/media`, `/run/media` and `/mnt`,
    /// and GVfs mounts network places under `/run/user/<uid>/gvfs`: none is a system folder.
    fn in_a_system_folder(&self) -> bool {
        let point = self.point.to_string_lossy();
        SYSTEM_PATHS
            .iter()
            .any(|path| point == *path || point.starts_with(&format!("{path}/")))
    }

    /// Whether files on it are on a disk of this computer: not another computer's, nor a disc
    /// in a drive (those are for thumbnails and folder sizes, which would read the disc).
    pub fn is_local_disk(&self) -> bool {
        self.is_drive() && !self.is_network() && !OPTICAL.contains(&self.kind.as_str())
    }

    /// Whether it is a disc in a drive.
    pub fn is_optical(&self) -> bool {
        OPTICAL.contains(&self.kind.as_str())
    }

    /// Its name as the desktop's file managers give it: the disk's label where it has one
    /// (`/dev/disk/by-label`), else the file system (`ext4`); a network share is "share on
    /// server". A label can't be read from a device file that isn't there (a GVfs mount), nor
    /// does a share have one.
    pub fn label(&self) -> String {
        if let Some(share) = self.share() {
            return share;
        }
        disk_label(&self.source).unwrap_or_else(|| self.kind.clone())
    }

    /// "share on server" for a share, or `None` for a disk: from what is mounted, as the
    /// kernel writes it (`//server/share` for SMB, `server:/path` for NFS), or from the mount
    /// point of a GVfs mount (`.../gvfs/smb-share:server=nas,share=public`).
    fn share(&self) -> Option<String> {
        let source = self.source.as_str();
        let (server, share) = if let Some((server, share)) = source
            .strip_prefix("//")
            .and_then(|rest| rest.split_once('/'))
        {
            (server, share)
        } else if let Some((server, share)) = source.split_once(':') {
            (server, share)
        } else if self.point.to_string_lossy().contains("/gvfs/") {
            // The last two `key=value` pairs of the folder name are the share and the server.
            let name = self.point.file_name()?.to_string_lossy();
            let value = |key: &str| {
                name.split([',', ':']).find_map(|part| {
                    part.strip_prefix(key)
                        .and_then(|value| value.strip_prefix('='))
                })
            };
            let share = value("share").or_else(|| value("dir"))?;
            let server = value("server").unwrap_or_default();
            return Some(format!("{share} on {server}"));
        } else {
            return None;
        };
        let share = share.trim_matches('/');
        Some(format!(
            "{} on {server}",
            share.rsplit('/').next().unwrap_or(share)
        ))
    }

    /// Whether the disk it is on is a spinning one, where two reads at once slow each other.
    /// `None` when the kernel doesn't say.
    pub fn rotational(&self) -> Option<bool> {
        let disk = self.disk()?;
        let answer = std::fs::read_to_string(disk.join("queue/rotational")).ok()?;
        Some(answer.trim() == "1")
    }

    /// Whether the kernel says the disk can be removed while running (a USB stick, a card).
    /// `None` when it doesn't say.
    pub fn removable(&self) -> Option<bool> {
        let answer = std::fs::read_to_string(self.disk()?.join("removable")).ok()?;
        Some(answer.trim() == "1")
    }

    /// The folder of the whole disk in `/sys` that holds this mount's device (`/sys/.../sda`
    /// for `/dev/sda1`), by the numbers the mount table gives.
    fn disk(&self) -> Option<PathBuf> {
        if self.device.is_empty() {
            return None;
        }
        let device = std::fs::canonicalize(Path::new("/sys/dev/block").join(&self.device)).ok()?;
        // A partition (`sda1`) has a `partition` file; its parent is the disk. A whole disk is
        // its own folder.
        if device.join("partition").exists() {
            device.parent().map(Path::to_path_buf)
        } else {
            Some(device)
        }
    }
}

/// The mount table with the fields of each line: mount point, device numbers, file system and
/// source. The other fields are of no use here.
/// The mount point, device numbers, options, file system and source; the other fields of a
/// line are of no use here.
#[derive(Debug, PartialEq, Eq)]
struct Line {
    point: PathBuf,
    device: String,
    options: String,
    kind: String,
    source: String,
}

/// One line of `/proc/self/mountinfo`:
/// `36 35 98:0 /mnt1 /mnt2 rw,noatime master:1 - ext3 /dev/root rw,errors=continue`.
fn parse_line(line: &str) -> Option<Line> {
    let mut fields = line.split(' ');
    // Mount id, parent id, major:minor, root.
    let device = fields.nth(2)?.to_owned();
    let _root = fields.next()?;
    // The mount point and what follows may have spaces, written as `\040`; the file system and
    // source follow the `-` that ends the optional fields.
    let mut rest = fields.collect::<Vec<_>>().into_iter();
    let point = unescape(rest.next()?);
    let options = rest.next()?.to_owned();
    // Past the optional fields, which end at the `-` before the file system and the source.
    let mut after = rest.skip_while(|field| *field != "-");
    after.next()?;
    let kind = unescape(after.next()?);
    let source = unescape(after.next()?);
    Some(Line {
        point: PathBuf::from(point),
        device,
        options,
        kind,
        source,
    })
}

/// The label of the disk that is `source` (`/dev/sda1`), from the `by-label` folder of `/dev/disk`,
/// whose entries are links to their devices. `None` without one.
fn disk_label(source: &str) -> Option<String> {
    if !source.starts_with("/dev/") {
        return None;
    }
    let device = std::fs::canonicalize(source).ok()?;
    let entries = std::fs::read_dir("/dev/disk/by-label").ok()?;
    entries.flatten().find_map(|entry| {
        let link = std::fs::canonicalize(entry.path()).ok()?;
        (link == device).then(|| entry.file_name().to_string_lossy().into_owned())
    })
}

/// A field of the mount table with its escapes read (`\040` a space, `\011` a tab, `\012` a
/// newline, `\134` a backslash).
fn unescape(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        // `\040`: a backslash and three octal digits.
        let escape = bytes.get(at..at + 4).and_then(|escaped| {
            let octal = escaped.strip_prefix(b"\\")?;
            let value = std::str::from_utf8(octal).ok()?;
            u8::from_str_radix(value, 8).ok()
        });
        if let Some(value) = escape {
            out.push(value);
            at += 4;
            continue;
        }
        out.push(bytes[at]);
        at += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The mounts of this process, the deepest path first (so the first one a path is under is its
/// own). `None` where there is no mount table (not Linux).
pub fn mounts() -> Option<Vec<Mount>> {
    let text = std::fs::read_to_string("/proc/self/mountinfo").ok()?;
    let mut mounts: Vec<Mount> = text
        .lines()
        .filter_map(parse_line)
        .map(|line| Mount {
            point: line.point,
            source: line.source,
            kind: line.kind,
            device: line.device,
            options: line.options,
        })
        .collect();
    mounts.sort_by(|a, b| {
        b.point
            .components()
            .count()
            .cmp(&a.point.components().count())
    });
    Some(mounts)
}

/// The mount `path` is on: the one with the longest mount point that is a folder of it.
pub fn mount_of<'a>(mounts: &'a [Mount], path: &Path) -> Option<&'a Mount> {
    let absolute = std::path::absolute(path).ok()?;
    mounts
        .iter()
        .filter(|mount| absolute.starts_with(&mount.point))
        .max_by_key(|mount| mount.point.as_os_str().len())
}

/// The kernel's numbers for the mounted file system at `point`. `None` where it gives none (not
/// mounted, a fuse file system whose server is gone).
fn stat(point: &Path) -> Option<libc::statvfs> {
    use std::os::unix::ffi::OsStrExt as _;
    let path = std::ffi::CString::new(point.as_os_str().as_bytes()).ok()?;
    // SAFETY: `statvfs` is plain numbers; all zeros is a value the call overwrites.
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `path` is a NUL-terminated path and `stats` a live `statvfs` for the call.
    if unsafe { libc::statvfs(path.as_ptr(), &raw mut stats) } != 0 {
        return None;
    }
    Some(stats)
}

/// Bytes free for the user and bytes in all on the mounted file system at `point`.
pub fn space(point: &Path) -> Option<(u64, u64)> {
    let stats = stat(point)?;
    let unit = block_size_of(&stats);
    Some((bytes(stats.f_bavail, unit), bytes(stats.f_blocks, unit)))
}

/// `blocks` blocks of `unit` bytes.
fn bytes(blocks: libc::fsblkcnt_t, unit: u64) -> u64 {
    blocks.saturating_mul(unit)
}

/// The size of the blocks the file system counts in.
fn block_size_of(stats: &libc::statvfs) -> u64 {
    stats.f_frsize.max(1)
}

/// The size of the blocks the file system at `point` counts in bytes.
pub fn block_size(point: &Path) -> Option<u64> {
    stat(point).map(|stats| block_size_of(&stats))
}

/// The mounted file systems to show as drives ([`Mount::is_drive`]), each disk once: a bind
/// mount of a disk that is mounted elsewhere isn't another drive (the mount with the shortest
/// path stands for the disk), and `/` is first.
pub fn drives() -> Vec<Mount> {
    drives_from(mounts().unwrap_or_default())
}

/// [`drives`] of a mount table given.
pub fn drives_from(mut mounts: Vec<Mount>) -> Vec<Mount> {
    // `/` first, then by path, so that of a disk mounted twice the shorter path stands for it.
    mounts.sort_by(|a, b| {
        let root = |mount: &Mount| mount.point != Path::new("/");
        (root(a).cmp(&root(b))).then_with(|| a.point.cmp(&b.point))
    });
    let mut seen: Vec<String> = Vec::new();
    mounts.retain(|mount| {
        if !mount.is_drive() {
            return false;
        }
        // A network share and the root of GVfs have no device of their own to tell by.
        let device =
            (!mount.device.is_empty() && !mount.is_network()).then(|| mount.device.clone());
        let known = device.as_ref().is_some_and(|device| seen.contains(device));
        seen.extend(device);
        !known
    });
    mounts
}

/// Watches for file systems coming and going (a USB stick plugged in, a share mounted) and
/// sends `()` on `changes` each time the set of mount points changes. Polls the mount table
/// every two seconds: the kernel's mount notifications are a root-only socket. Runs until the
/// receiver is dropped.
pub fn watch(changes: Sender<()>) {
    crate::spawn_thread("mount-watch", move || {
        let mut last = mount_points();
        loop {
            std::thread::sleep(std::time::Duration::from_secs(2));
            let now = mount_points();
            if now != last {
                last = now;
                // Arke is closing: the receiver is gone, and this thread ends with it.
                if changes.send(()).is_err() {
                    return;
                }
            }
        }
    });
}

/// The mount points of the drives (those [`Mount::is_drive`]), sorted, as a set to compare.
fn mount_points() -> Vec<PathBuf> {
    let mut points: Vec<PathBuf> = mounts()
        .unwrap_or_default()
        .into_iter()
        .filter(Mount::is_drive)
        .map(|mount| mount.point)
        .collect();
    points.sort();
    points
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str) -> Option<Line> {
        parse_line(text)
    }

    #[test]
    fn a_line_of_the_table_reads() {
        let parsed =
            line("36 35 98:0 /mnt1 /mnt2 rw,noatime master:1 - ext3 /dev/root rw,errors=continue")
                .unwrap();
        assert_eq!(parsed.device, "98:0");
        assert_eq!(parsed.point, PathBuf::from("/mnt2"));
        assert_eq!(parsed.kind, "ext3");
        assert_eq!(parsed.source, "/dev/root");
        // Optional fields may be missing, and the separator is always there.
        let parsed =
            line("28 1 0:23 / /sys rw,nosuid,nodev,noexec,relatime shared:6 - sysfs sysfs rw")
                .unwrap();
        assert_eq!(parsed.point, PathBuf::from("/sys"));
        assert_eq!(parsed.kind, "sysfs");
        assert_eq!(parsed.source, "sysfs");
        assert_eq!(parsed.device, "0:23");
        assert_eq!(line("garbage"), None);
    }

    #[test]
    fn escapes_in_the_mount_point_are_read() {
        let parsed =
            line("60 40 8:17 / /media/user/My\\040Disk rw shared:28 - vfat /dev/sdb1 rw").unwrap();
        assert_eq!(parsed.point, PathBuf::from("/media/user/My Disk"));
        assert_eq!(unescape("a\\011b\\134c"), "a\tb\\c");
        assert_eq!(unescape("a\\0404"), "a 4");
        // Not three octal digits: a backslash as it is.
        assert_eq!(unescape("a\\04"), "a\\04");
        assert_eq!(unescape("a\\08x"), "a\\08x");
    }

    /// Every absolute path is on some mount (at least the root), and the mount found is a
    /// folder of it.
    #[test]
    fn every_path_has_its_mount() {
        let Some(mounts) = mounts() else {
            return;
        };
        for path in ["/", "/etc", "/home/nobody/else", "/proc/self"] {
            let mount = mount_of(&mounts, Path::new(path)).unwrap();
            assert!(Path::new(path).starts_with(&mount.point), "{path}");
        }
        assert!(mount_of(&mounts, Path::new("/")).unwrap().is_drive());
        // A mount inside another (`/tmp` on the root file system) is the one its paths are on.
        if let Some(tmp) = mounts.iter().find(|m| m.point == Path::new("/tmp")) {
            assert_eq!(
                mount_of(&mounts, Path::new("/tmp/x")).unwrap().point,
                tmp.point
            );
        }
    }

    #[test]
    fn the_systems_own_mounts_are_no_drives_and_the_others_are() {
        let mount = |point: &str, kind: &str, options: &str| Mount {
            point: PathBuf::from(point),
            source: String::new(),
            kind: kind.into(),
            device: String::new(),
            options: options.into(),
        };
        assert!(mount("/", "ext4", "").is_drive());
        assert!(mount("/home", "ext4", "").is_drive());
        assert!(mount("/media/me/USB", "vfat", "rw,nosuid").is_drive());
        assert!(mount("/mnt/data", "btrfs", "").is_local_disk());
        assert!(
            mount(
                "/run/user/1000/gvfs/smb-share:server=nas,share=public",
                "fuse.gvfsd-fuse",
                "rw"
            )
            .is_drive()
        );
        assert!(!mount("/boot/efi", "vfat", "").is_drive());
        assert!(!mount("/snap/firefox/9036", "squashfs", "ro").is_drive());
        assert!(!mount("/var/lib/docker/overlay2/..", "overlay", "").is_drive());
        assert!(!mount("/mnt/secret", "ext4", "rw,x-gvfs-hide").is_drive());
        // A network share and a disc are drives, but not local disks.
        assert!(!mount("/mnt/nas", "nfs4", "").is_local_disk());
        assert!(mount("/mnt/nas", "nfs4", "").is_drive());
        assert!(mount("/media/cdrom0", "iso9660", "ro").is_optical());
        assert!(!mount("/", "ext4", "").is_optical());
    }

    #[test]
    fn shares_are_named_by_share_and_server() {
        let mount = |point: &str, source: &str| Mount {
            point: PathBuf::from(point),
            source: source.into(),
            kind: "cifs".into(),
            device: String::new(),
            options: String::new(),
        };
        assert_eq!(
            mount("/mnt/nas", "//nas.local/public/").share().as_deref(),
            Some("public on nas.local")
        );
        assert_eq!(
            mount("/mnt/nas", "nas:/srv/files").share().as_deref(),
            Some("files on nas")
        );
        assert_eq!(
            mount(
                "/run/user/1000/gvfs/smb-share:server=NAS,share=public",
                "gvfsd-fuse"
            )
            .share()
            .as_deref(),
            Some("public on NAS")
        );
        assert_eq!(mount("/", "/dev/sda2").share(), None);
        // No label to be had from a source that is no device.
        assert_eq!(mount("/x", "tmpfs").label(), "cifs");
        assert_eq!(disk_label("/dev/no-such-device-xyz"), None);
    }

    #[test]
    fn the_kinds_are_told_apart() {
        let kind = |kind: &str| Mount {
            point: PathBuf::from("/x"),
            source: String::new(),
            kind: kind.into(),
            device: String::new(),
            options: String::new(),
        };
        assert!(kind("nfs4").is_network());
        assert!(kind("cifs").is_network());
        assert!(!kind("ext4").is_network());
        assert!(kind("ext4").is_drive());
        assert!(kind("vfat").is_drive());
        assert!(!kind("proc").is_drive());
        assert!(!kind("squashfs").is_drive());
        // Network shares are drives too: the sidebar's network places.
        assert!(kind("nfs").is_drive());
        // A program's own FUSE mount, GVfs's root folder, and mounts in private folders.
        let mount = |point: &str, kind: &str| Mount {
            point: PathBuf::from(point),
            source: String::new(),
            kind: kind.into(),
            device: String::new(),
            options: String::new(),
        };
        assert!(!mount("/tmp/.mount_appXYZ", "fuse.myapp.AppImage").is_drive());
        assert!(!mount("/run/user/1000/gvfs", "fuse.gvfsd-fuse").is_drive());
        assert!(
            mount(
                "/run/user/1000/gvfs/smb-share:server=nas,share=public",
                "fuse.gvfsd-fuse"
            )
            .is_drive()
        );
        assert!(!mount("/home/me/.hidden-mount", "ext4").is_drive());
        assert!(!mount("/var/tmp/xyz", "ext4").is_drive());
        assert!(mount("/media/me/USB Disk", "fuseblk").is_drive());
    }

    /// Each disk is listed once, however many times it is mounted; `/` comes first.
    #[test]
    fn drives_are_each_disk_once() {
        let make = |point: &str, device: &str, kind: &str| Mount {
            point: PathBuf::from(point),
            source: String::new(),
            kind: kind.into(),
            device: device.into(),
            options: String::new(),
        };
        let listed = drives_from(vec![
            make("/home", "8:2", "ext4"),
            make("/mnt/data", "8:3", "ext4"),
            // The disk of `/home`, bound elsewhere: no other drive.
            make("/mnt/bind", "8:2", "ext4"),
            make("/", "8:1", "ext4"),
            make("/proc", "0:4", "proc"),
            make("/tmp/.mount_app", "7:9", "fuse.app.AppImage"),
        ]);
        let points: Vec<&Path> = listed.iter().map(|mount| mount.point.as_path()).collect();
        assert_eq!(
            points,
            [Path::new("/"), Path::new("/home"), Path::new("/mnt/data")]
        );
        // The real table: the root first, and only drives, each disk once.
        let real = drives();
        assert_eq!(
            real.first().map(|mount| mount.point.clone()),
            Some(PathBuf::from("/"))
        );
        assert!(real.iter().all(Mount::is_drive));
        let mut devices: Vec<&str> = real
            .iter()
            .filter(|mount| !mount.is_network() && !mount.device.is_empty())
            .map(|mount| mount.device.as_str())
            .collect();
        devices.sort_unstable();
        let total = devices.len();
        devices.dedup();
        assert_eq!(total, devices.len(), "a disk listed twice: {devices:?}");
    }

    /// The root file system answers with its size, and nothing does for what isn't there.
    #[test]
    fn space_is_asked_of_the_kernel() {
        let (free, total) = space(Path::new("/")).unwrap();
        assert!(total > 0);
        assert!(free <= total);
        assert!(block_size(Path::new("/")).unwrap() >= 512);
        assert_eq!(space(Path::new("/no/such/mount/point/anywhere")), None);
        assert_eq!(block_size(Path::new("/no/such/mount/point/anywhere")), None);
    }
}
