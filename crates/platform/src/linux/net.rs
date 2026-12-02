//! Linux's answers about network paths for arke-core's `NetProbe`: which are on another
//! computer's storage (the kernel's mount table says: an NFS or SMB share, SFTP, a phone), and
//! whether a server answers (a TCP connection, as the C library resolves the name).

use std::path::{Path, PathBuf};
use std::time::Duration;

use arke_core::net::{NetProbe, Reach};

use crate::linux::mounts;

/// How long resolving the server's name may take before it counts as unreachable.
const RESOLVE_BUDGET: Duration = Duration::from_secs(3);
/// How long connecting to it may take.
const CONNECT_TIMEOUT: Duration = Duration::from_millis(1500);

/// The probe.
pub struct LinuxNetProbe;

impl NetProbe for LinuxNetProbe {
    /// The path itself when it is on a network share ([`Mount::is_network`]); `None` elsewhere.
    /// No network access.
    fn unc(&self, path: &Path) -> Option<PathBuf> {
        let mounts = mounts::mounts()?;
        mounts::mount_of(&mounts, path)
            .filter(|mount| mount.is_network())
            .map(|_| path.to_path_buf())
    }

    fn reach(&self, server: &str) -> Reach {
        arke_core::net::tcp_reach(server, RESOLVE_BUDGET, CONNECT_TIMEOUT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_network_mounts_are_network_paths() {
        let probe = LinuxNetProbe;
        assert_eq!(probe.unc(Path::new("/")), None);
        assert_eq!(probe.unc(Path::new("/relative/nowhere")), None);
    }
}
