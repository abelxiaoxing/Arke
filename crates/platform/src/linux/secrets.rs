//! Remembered remote passwords in the desktop's Secret Service. Use its encrypted D-Bus API
//! directly: no file fallback and no implicit unlock when browsing remote folders.

use arke_core::remote::RemoteUrl;
use arke_remote::creds::SecretStore;
use futures_lite::future::block_on;
use oo7::dbus::{Collection, Service};

/// The current user's desktop credential store.
pub struct DesktopSecrets;

fn attributes(origin: &str) -> [(&str, &str); 2] {
    [("application", "org.arke.Arke"), ("origin", origin)]
}

async fn unlocked_collection(create: bool) -> Option<Collection> {
    let service = Service::encrypted().await.ok()?;
    let collection = if create {
        service.default_collection().await.ok()?
    } else {
        service
            .with_alias(Service::DEFAULT_COLLECTION)
            .await
            .ok()??
    };
    (!collection.is_locked().await.ok()?).then_some(collection)
}

impl SecretStore for DesktopSecrets {
    fn load(&self, url: &RemoteUrl) -> Option<String> {
        block_on(async {
            let collection = unlocked_collection(false).await?;
            let items = collection
                .search_items(&attributes(&url.origin()))
                .await
                .ok()?;
            match &mut items.first()?.secret().await.ok()? {
                oo7::Secret::Text(text) => Some(std::mem::take(text)),
                oo7::Secret::Blob(bytes) => String::from_utf8(std::mem::take(bytes)).ok(),
            }
        })
    }

    fn save(&self, url: &RemoteUrl, secret: &str) -> bool {
        block_on(async {
            let Some(collection) = unlocked_collection(true).await else {
                return false;
            };
            let origin = url.origin();
            collection
                .create_item(
                    &format!("Arke: {origin}"),
                    &attributes(&origin),
                    secret,
                    true,
                    None,
                )
                .await
                .is_ok()
        })
    }

    fn forget(&self, url: &RemoteUrl) {
        block_on(async {
            let Some(collection) = unlocked_collection(false).await else {
                return;
            };
            if let Ok(items) = collection.search_items(&attributes(&url.origin())).await {
                for item in items {
                    if item.delete(None).await.is_err() {
                        log::warn!("Secret Service did not delete a remembered Arke credential");
                    }
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt as _;
    use std::process::{Child, Command, Stdio};

    // Re-execute only this test with a throwaway home and a bus with no service activation.
    // Never change the environment of other test threads or inherit desktop/keyring sockets.
    #[test]
    #[ignore = "needs dbus-run-session, gdbus and gnome-keyring-daemon"]
    fn private_secret_service() {
        const CHILD: &str = "ARKE_PRIVATE_SECRET_TEST_HOME";
        if let Ok(home) = env::var(CHILD) {
            assert_eq!(env::var("HOME").unwrap(), home);
            assert_eq!(env::var("XDG_RUNTIME_DIR").unwrap(), home);
            let address = env::var("DBUS_SESSION_BUS_ADDRESS").unwrap();
            assert!(!address.contains(';'));
            assert_eq!(
                address.split(',').next().unwrap(),
                format!("unix:path={home}/test-bus")
            );
            exercise_store();
            return;
        }

        let profile = tempfile::Builder::new()
            .prefix("arke-keyring-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .unwrap();
        let home = profile.path();
        let config = home.join("bus.conf");
        std::fs::write(
            &config,
            format!(
                r#"<busconfig>
                <type>session</type><listen>unix:path={}/test-bus</listen><auth>EXTERNAL</auth>
                <policy context="default"><allow own="*"/><allow send_destination="*"/>
                <allow receive_sender="*"/></policy></busconfig>"#,
                home.display()
            ),
        )
        .unwrap();
        let output = Command::new("dbus-run-session")
            .arg(format!("--config-file={}", config.display()))
            .arg("--")
            .arg(env::current_exe().unwrap())
            .args([
                "--exact",
                "linux::secrets::tests::private_secret_service",
                "--ignored",
                "--nocapture",
            ])
            .env_clear()
            .env("PATH", env::var_os("PATH").unwrap())
            .env(CHILD, home)
            .env("HOME", home)
            .env("XDG_RUNTIME_DIR", home)
            .env(
                "DBUS_SYSTEM_BUS_ADDRESS",
                format!("unix:path={}/test-bus", home.display()),
            )
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    struct Daemon(Child);

    impl Drop for Daemon {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn exercise_store() {
        let url = RemoteUrl::parse_input("sftp://alice@127.0.0.1:2222/folder").unwrap();
        let store = DesktopSecrets;
        // No Secret Service has registered on this bus yet.
        assert!(store.load(&url).is_none());
        assert!(!store.save(&url, "not persisted"));
        store.forget(&url);

        let mut daemon = Daemon(
            Command::new("gnome-keyring-daemon")
                .args(["--foreground", "--components=secrets", "--unlock"])
                .stdin(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        daemon
            .0
            .stdin
            .take()
            .unwrap()
            .write_all(b"throwaway login keyring")
            .unwrap();
        assert!(
            Command::new("gdbus")
                .args([
                    "wait",
                    "--session",
                    "--timeout=10",
                    "org.freedesktop.secrets"
                ])
                .status()
                .unwrap()
                .success()
        );

        assert!(store.load(&url).is_none());
        assert!(store.save(&url, "first"));
        let nested = url.join("another/folder");
        assert_eq!(store.load(&nested).as_deref(), Some("first"));
        assert!(store.save(&nested, "replacement"));
        assert_eq!(store.load(&url).as_deref(), Some("replacement"));

        let others = [
            "sftp://bob@127.0.0.1:2222",
            "sftp://alice@127.0.0.2:2222",
            "sftp://alice@127.0.0.1:2223",
            "https://alice@127.0.0.1:2222",
        ]
        .map(|s| RemoteUrl::parse_input(s).unwrap());
        for other in &others {
            assert!(store.load(other).is_none());
            assert!(store.save(other, "other origin"));
        }
        let collection = block_on(unlocked_collection(false)).unwrap();
        let origin = url.origin();
        let entries = block_on(collection.search_items(&attributes(&origin))).unwrap();
        assert_eq!(
            entries.len(),
            1,
            "replacement must not leave an older password"
        );
        let foreign = block_on(collection.create_item(
            "Another app",
            &[("application", "other"), ("origin", origin.as_str())],
            "another app's secret",
            true,
            None,
        ))
        .unwrap();
        store.forget(&nested);
        assert!(store.load(&url).is_none());
        for other in &others {
            assert_eq!(store.load(other).as_deref(), Some("other origin"));
        }
        assert_eq!(
            block_on(foreign.secret()).unwrap().as_bytes(),
            b"another app's secret"
        );

        block_on(collection.lock(None)).unwrap();
        assert!(store.load(&others[0]).is_none());
        assert!(!store.save(&others[0], "locked"));
    }
}
