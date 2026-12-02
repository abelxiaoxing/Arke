//! Where remembered passwords would go: the freedesktop Secret Service, which Arke doesn't talk
//! yet. Until then nothing is kept, and a password the user asked Arke to remember is logged as
//! not kept, where the saving is asked for.

use arke_core::remote::RemoteUrl;
use arke_remote::creds::SecretStore;

/// Keeps no secrets.
pub struct NoKeyring;

impl SecretStore for NoKeyring {
    fn load(&self, _url: &RemoteUrl) -> Option<String> {
        None
    }

    fn save(&self, url: &RemoteUrl, _secret: &str) {
        log::info!(
            "the password for {} isn't kept: the Secret Service isn't wired up on Linux yet",
            url.host
        );
    }

    fn forget(&self, _url: &RemoteUrl) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_kept() {
        let url = RemoteUrl::parse_input("sftp://me@example.com/docs").unwrap();
        let store = NoKeyring;
        assert_eq!(store.load(&url), None);
        store.save(&url, "not-stored");
        store.forget(&url);
    }
}
