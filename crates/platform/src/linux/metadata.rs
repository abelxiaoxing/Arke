//! Properties of the item itself, including dangling links. Called on the Properties worker:
//! the file system, the shared MIME database and NSS can all block.

use std::ffi::CStr;
use std::fs;
use std::mem::MaybeUninit;
use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
use std::path::Path;
use std::ptr;

use super::desktop;
use crate::types::{FileDetails, UnixFileDetails};

/// Extra properties of an OS path (already decoded from Arke's lossless listing names).
/// Read the link text as stored, not canonicalized: `..` can come after another symlink.
/// A missing/unreadable item has no properties, not UID 0 or mode 0000.
pub fn file_details(path: &Path) -> FileDetails {
    file_details_in(path, desktop::Dirs::from_env)
}

fn file_details_in(path: &Path, dirs: impl FnOnce() -> desktop::Dirs) -> FileDetails {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return FileDetails::default();
    };
    let kind = meta.file_type();
    let mime = if kind.is_file() {
        desktop::mime_type_of(&arke_core::name::encode_name(path), &dirs().data)
    } else {
        let mime = if kind.is_symlink() {
            "inode/symlink"
        } else if kind.is_dir() {
            desktop::DIRECTORY
        } else if kind.is_fifo() {
            "inode/fifo"
        } else if kind.is_socket() {
            "inode/socket"
        } else if kind.is_char_device() {
            "inode/chardevice"
        } else if kind.is_block_device() {
            "inode/blockdevice"
        } else {
            desktop::OCTET_STREAM
        };
        mime.to_owned()
    };
    let target = if kind.is_symlink() {
        fs::read_link(path)
            .ok()
            .map(|target| arke_core::name::encode_path(&target))
    } else {
        None
    };
    FileDetails {
        accessed: meta.accessed().ok(),
        size_on_disk: (!kind.is_dir()).then(|| meta.blocks() * 512),
        unix: Some(UnixFileDetails {
            is_regular: kind.is_file(),
            owner: account(meta.uid(), libc::getpwuid_r, |p| p.pw_name),
            group: account(meta.gid(), libc::getgrgid_r, |g| g.gr_name),
            mime,
            target,
        }),
    }
}

/// Reads video resolution, duration and bitrate with the optional system `ffprobe`, inside the
/// thumbnail host. Give the probe only the open file: embedded URLs cannot initiate network or
/// local file accesses. No probe, unsupported codecs or absent tags mean no known details.
pub fn media_details(path: &Path) -> Option<arke_core::media_info::MediaDetails> {
    use std::os::unix::fs::OpenOptionsExt as _;
    use std::os::unix::process::CommandExt as _;
    use std::process::{Command, Stdio};

    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let parent = std::process::id();
    let mut command = Command::new("ffprobe");
    command
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "pipe",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height:format=duration,bit_rate",
            "-of",
            "json",
            "-i",
            "pipe:0",
        ])
        .stdin(file)
        .stderr(Stdio::null());
    // A timed-out thumbnail host must not leave its decoder running.
    let follow_parent = move || {
        // SAFETY: PR_SET_PDEATHSIG takes a signal number, not a userspace pointer.
        if unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: getppid takes no arguments and has no memory preconditions.
        if u32::try_from(unsafe { libc::getppid() }) != Ok(parent) {
            return Err(std::io::Error::from_raw_os_error(libc::ECANCELED));
        }
        Ok(())
    };
    // SAFETY: between fork and exec this closure uses only syscalls and raw errno values.
    unsafe { command.pre_exec(follow_parent) };
    let probe = command.output().ok()?;
    if !probe.status.success() {
        return None;
    }
    probe_details(&probe.stdout)
}

fn probe_details(bytes: &[u8]) -> Option<arke_core::media_info::MediaDetails> {
    use arke_core::media_info::MediaDetails;
    let json: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let stream = &json["streams"][0];
    let dimension = |key: &str| u32::try_from(stream[key].as_u64()?).ok().filter(|n| *n > 0);
    let size = dimension("width").zip(dimension("height"));
    let format = &json["format"];
    let duration_ms = format["duration"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .and_then(|seconds| std::time::Duration::try_from_secs_f64(seconds).ok())
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .filter(|ms| *ms > 0);
    let details = MediaDetails {
        width: size.map(|s| s.0),
        height: size.map(|s| s.1),
        duration_ms,
        bitrate: format["bit_rate"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .filter(|b| *b > 0),
    };
    (!details.is_empty()).then_some(details)
}

/// The two reentrant NSS APIs have the same calling convention. Let NSS grow past the
/// initial buffer (in particular, a group may have many members). Copy the name while the
/// caller-owned record and buffer are alive; no process-global passwd/group storage is used.
fn account<T>(
    id: u32,
    lookup: unsafe extern "C" fn(u32, *mut T, *mut libc::c_char, usize, *mut *mut T) -> libc::c_int,
    name: impl Fn(&T) -> *const libc::c_char,
) -> String {
    let mut record = MaybeUninit::<T>::uninit();
    let mut buffer = vec![0u8; 1024];
    loop {
        let mut result = ptr::null_mut();
        // SAFETY: both callers supply the corresponding libc lookup for T. All three output
        // buffers are live and writable, and NSS is given the actual length of the byte buffer.
        let rc = unsafe {
            lookup(
                id,
                record.as_mut_ptr(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &raw mut result,
            )
        };
        if rc == libc::ERANGE {
            let len = buffer.len();
            if buffer.try_reserve_exact(len).is_err() {
                break;
            }
            buffer.resize(len * 2, 0);
            continue;
        }
        if rc == 0 && !result.is_null() {
            // SAFETY: a successful lookup with non-null result initialized the returned record.
            let p = name(unsafe { &*result });
            if !p.is_null() {
                // SAFETY: pw_name/gr_name is a NUL-terminated string in the still-live buffer.
                let name = unsafe { CStr::from_ptr(p) };
                if !name.to_bytes().is_empty() {
                    return format!("{} ({id})", name.to_string_lossy());
                }
            }
        }
        break;
    }
    id.to_string()
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use arke_core::{Fs as _, RealFs};

    use super::*;

    #[test]
    fn probe_preserves_partial_media_details_without_inventing_dimensions() {
        let details = probe_details(
            br#"{"streams":[{"width":640}],"format":{"duration":"1.25","bit_rate":"320000"}}"#,
        )
        .unwrap();
        assert_eq!(details.resolution(), None);
        assert_eq!(details.duration_ms, Some(1250));
        assert_eq!(details.bitrate, Some(320_000));
        assert_eq!(
            probe_details(br#"{"streams":[],"format":{"duration":"N/A"}}"#),
            None
        );
    }

    #[test]
    fn properties_and_listing_describe_the_item_not_its_referent() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(OsStr::from_bytes(b"\xff.txt"));
        fs::write(&file, b"hello").unwrap();
        let listed = || {
            RealFs
                .read_dir(dir.path())
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
        };
        fs::set_permissions(&file, fs::Permissions::from_mode(0o7751)).unwrap();
        assert_eq!(listed().attributes_text(), "rwsr-s--t (7751)");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o7640)).unwrap();
        let entry = listed();
        assert_eq!(entry.attributes_text(), "rwSr-S--T (7640)");
        assert!(!entry.is_hidden());
        let encoded = dir.path().join(&*entry.name);
        let details = file_details_in(
            &arke_core::name::decode_path(&encoded),
            desktop::Dirs::default,
        )
        .unix
        .unwrap();
        assert!(details.is_regular);
        assert_eq!(details.mime, "text/plain");
        let meta = file.metadata().unwrap();
        for (label, id) in [(details.owner, meta.uid()), (details.group, meta.gid())] {
            assert!(label == id.to_string() || label.ends_with(&format!(" ({id})")));
        }

        let link = dir.path().join("broken.txt");
        let raw = Path::new(OsStr::from_bytes(b"absent/../\xfe"));
        symlink(raw, &link).unwrap();
        let details = file_details(&link).unix.unwrap();
        assert_eq!(details.mime, "inode/symlink");
        assert!(!details.is_regular);
        assert_eq!(
            arke_core::name::decode_path(details.target.as_deref().unwrap()).as_ref(),
            raw
        );
        assert_eq!(
            file_details(dir.path()).unix.unwrap().mime,
            "inode/directory"
        );
    }
}
