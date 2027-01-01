//! The saved cloud server list, with sign-in tokens kept in the OS keychain.
//!
//! A token is written to the JSON file only when the keychain refuses it, so
//! that nobody is signed out on a system without one.

use std::path::Path;

use crate::core::types::CloudServer;

fn service() -> &'static str {
    match crate::util::path_helpers::test_dir() {
        Some(_) => "pulsar-hub-cloud-test",
        None => "pulsar-hub-cloud",
    }
}

pub trait SecretStore {
    fn get(&self, account: &str) -> Option<String>;
    fn set(&self, account: &str, secret: &str) -> Result<(), String>;
    fn delete(&self, account: &str);
}

/// Windows Credential Manager, macOS Keychain or the Linux Secret Service.
pub struct Keychain;

impl SecretStore for Keychain {
    fn get(&self, account: &str) -> Option<String> {
        match keyring::Entry::new(service(), account).and_then(|e| e.get_password()) {
            Ok(secret) => Some(secret),
            Err(keyring::Error::NoEntry) => None,
            Err(e) => {
                tracing::warn!("Could not read from the keychain: {e}");
                None
            }
        }
    }

    fn set(&self, account: &str, secret: &str) -> Result<(), String> {
        keyring::Entry::new(service(), account)
            .and_then(|e| e.set_password(secret))
            .map_err(|e| e.to_string())
    }

    fn delete(&self, account: &str) {
        match keyring::Entry::new(service(), account).and_then(|e| e.delete_credential()) {
            Ok(()) | Err(keyring::Error::NoEntry) => {}
            Err(e) => tracing::warn!("Could not delete from the keychain: {e}"),
        }
    }
}

/// Read the list and fill in tokens. Plain-text tokens left by older versions
/// are moved into the keychain.
pub fn load_cloud_servers(path: &Path, store: &dyn SecretStore) -> Vec<CloudServer> {
    let mut servers: Vec<CloudServer> = std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let has_plain_text = servers.iter().any(|s| !s.auth_token.is_empty());
    for server in servers.iter_mut().filter(|s| s.auth_token.is_empty()) {
        server.auth_token = store.get(&server.id).unwrap_or_default();
    }
    if has_plain_text {
        if let Err(e) = save_cloud_servers(path, &servers, store) {
            tracing::warn!("{e}");
        }
    }
    servers
}

pub fn save_cloud_servers(
    path: &Path,
    servers: &[CloudServer],
    store: &dyn SecretStore,
) -> Result<(), String> {
    let on_disk: Vec<CloudServer> = servers
        .iter()
        .map(|server| {
            let mut server = server.clone();
            // An empty token is left alone: it may only mean a failed read.
            if !server.auth_token.is_empty() {
                match store.set(&server.id, &server.auth_token) {
                    Ok(()) => server.auth_token.clear(),
                    Err(e) => tracing::warn!(
                        "Keychain unavailable, keeping the token for {} in {}: {e}",
                        server.alias,
                        path.display()
                    ),
                }
            }
            server
        })
        .collect();
    let failed = |e: &dyn std::fmt::Display| format!("Could not save the server list: {e}");
    let json = serde_json::to_string(&on_disk).map_err(|e| failed(&e))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| failed(&e))?;
    }
    std::fs::write(path, json).map_err(|e| failed(&e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| failed(&e))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use super::*;

    #[derive(Default)]
    struct Memory {
        secrets: RefCell<HashMap<String, String>>,
        broken: bool,
    }

    impl SecretStore for Memory {
        fn get(&self, account: &str) -> Option<String> {
            self.secrets.borrow().get(account).cloned()
        }
        fn set(&self, account: &str, secret: &str) -> Result<(), String> {
            if self.broken {
                return Err("no keychain".into());
            }
            self.secrets
                .borrow_mut()
                .insert(account.into(), secret.into());
            Ok(())
        }
        fn delete(&self, account: &str) {
            self.secrets.borrow_mut().remove(account);
        }
    }

    fn server() -> CloudServer {
        CloudServer {
            id: "id-1".into(),
            auth_token: "tok-abc".into(),
            ..Default::default()
        }
    }

    #[test]
    fn keeps_the_token_out_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cloud_servers.json");
        let store = Memory::default();
        save_cloud_servers(&path, &[server()], &store).unwrap();
        assert!(!std::fs::read_to_string(&path).unwrap().contains("tok-abc"));
        assert_eq!(load_cloud_servers(&path, &store)[0].auth_token, "tok-abc");
    }

    #[test]
    fn moves_an_old_plain_text_token_into_the_keychain() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cloud_servers.json");
        std::fs::write(&path, serde_json::to_string(&[server()]).unwrap()).unwrap();
        let store = Memory::default();
        assert_eq!(load_cloud_servers(&path, &store)[0].auth_token, "tok-abc");
        assert_eq!(store.get("id-1").as_deref(), Some("tok-abc"));
        assert!(!std::fs::read_to_string(&path).unwrap().contains("tok-abc"));
    }

    #[test]
    fn keeps_the_sign_in_when_there_is_no_keychain() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cloud_servers.json");
        let store = Memory {
            broken: true,
            ..Default::default()
        };
        save_cloud_servers(&path, &[server()], &store).unwrap();
        assert_eq!(load_cloud_servers(&path, &store)[0].auth_token, "tok-abc");
    }

    /// Touches the real OS keychain, so it only runs when asked for.
    #[test]
    #[ignore]
    fn real_keychain_persists_between_entries() {
        let account = format!("test-{}", std::process::id());
        Keychain.set(&account, "throwaway").unwrap();
        let read = Keychain.get(&account);
        Keychain.delete(&account);
        assert_eq!(read.as_deref(), Some("throwaway"));
        assert_eq!(Keychain.get(&account), None);
    }
}
