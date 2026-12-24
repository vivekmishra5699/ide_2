//! Secrets (the Copilot sign-in token) kept out of plain files: in the
//! macOS Keychain, as generic passwords of the service `ide2`.
//!
//! Test runs must never reach the Keychain (a freshly built, unsigned
//! binary reading an item makes macOS ask for the login password on the
//! owner's screen). So whenever the config folder is redirected
//! (`IDE2_CONFIG_DIR`), the run is a background / scripted one, or the code
//! runs under `cargo test`, the same interface is backed by a file
//! (`<config>/secrets.json`, readable by the owner only) instead.

use std::collections::BTreeMap;
use std::path::PathBuf;

/// Where secrets are kept.
pub trait SecretStore: Send + Sync {
    fn get(&self, name: &str) -> Option<String>;
    fn set(&self, name: &str, value: &str) -> Result<(), String>;
    fn delete(&self, name: &str);
    /// For `dump`: "keychain" or "file".
    fn kind(&self) -> &'static str;
}

/// The Keychain for real use; the file store for tests and on other
/// systems.
pub fn store() -> Box<dyn SecretStore> {
    if use_file_store() {
        return Box::new(FileStore { path: crate::settings::config_dir().join("secrets.json") });
    }
    #[cfg(target_os = "macos")]
    {
        Box::new(Keychain { service: "ide2" })
    }
    #[cfg(not(target_os = "macos"))]
    {
        Box::new(FileStore { path: crate::settings::config_dir().join("secrets.json") })
    }
}

/// True for every run that must not touch the Keychain.
pub fn use_file_store() -> bool {
    cfg!(test) || std::env::var_os("IDE2_CONFIG_DIR").is_some_and(|d| !d.is_empty()) || crate::background_launch()
}

/// A JSON object of name → value in one file, mode 0600.
pub struct FileStore {
    pub path: PathBuf,
}

impl FileStore {
    fn read(&self) -> BTreeMap<String, String> {
        std::fs::read_to_string(&self.path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    fn write(&self, map: &BTreeMap<String, String>) -> Result<(), String> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let text = serde_json::to_string_pretty(map).map_err(|e| e.to_string())?;
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, &self.path).map_err(|e| e.to_string())
    }
}

impl SecretStore for FileStore {
    fn get(&self, name: &str) -> Option<String> {
        self.read().remove(name)
    }
    fn set(&self, name: &str, value: &str) -> Result<(), String> {
        let mut m = self.read();
        m.insert(name.to_string(), value.to_string());
        self.write(&m)
    }
    fn delete(&self, name: &str) {
        let mut m = self.read();
        if m.remove(name).is_some() {
            let _ = self.write(&m);
        }
    }
    fn kind(&self) -> &'static str {
        "file"
    }
}

/// The login Keychain. Written for real use; never run by tests (see the
/// module doc).
#[cfg(target_os = "macos")]
pub struct Keychain {
    service: &'static str,
}

#[cfg(target_os = "macos")]
impl SecretStore for Keychain {
    fn get(&self, name: &str) -> Option<String> {
        security_framework::passwords::get_generic_password(self.service, name).ok().and_then(|b| String::from_utf8(b).ok())
    }
    fn set(&self, name: &str, value: &str) -> Result<(), String> {
        security_framework::passwords::set_generic_password(self.service, name, value.as_bytes()).map_err(|e| e.to_string())
    }
    fn delete(&self, name: &str) {
        let _ = security_framework::passwords::delete_generic_password(self.service, name);
    }
    fn kind(&self) -> &'static str {
        "keychain"
    }
}

/// Read secret `name`; if it isn't stored yet but `legacy` (an old
/// plain-text file holding it) exists, move it into the store and delete
/// the file — only once the store has it.
pub fn get_migrating(store: &dyn SecretStore, name: &str, legacy: &std::path::Path) -> Option<String> {
    if let Some(v) = store.get(name) {
        if legacy.exists() {
            let _ = std::fs::remove_file(legacy);
        }
        return Some(v);
    }
    let raw = std::fs::read_to_string(legacy).ok()?;
    match store.set(name, &raw) {
        Ok(()) => {
            let _ = std::fs::remove_file(legacy);
            tracing::info!("moved {} into the {} store", legacy.display(), store.kind());
        }
        Err(e) => tracing::warn!("could not move {} into the {} store: {e}", legacy.display(), store.kind()),
    }
    Some(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tests_never_get_the_keychain() {
        assert!(use_file_store());
        assert_eq!(store().kind(), "file");
    }

    #[test]
    fn file_store_round_trip_and_migration() {
        let dir = std::env::temp_dir().join(format!("ide2-secrets-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let s = FileStore { path: dir.join("secrets.json") };
        assert_eq!(s.get("a"), None);
        s.set("a", "1").unwrap();
        s.set("b", "two").unwrap();
        assert_eq!(s.get("a").as_deref(), Some("1"));
        s.delete("a");
        assert_eq!(s.get("a"), None);
        assert_eq!(s.get("b").as_deref(), Some("two"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&s.path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // An old plain file moves into the store and is deleted.
        let legacy = dir.join("copilot-auth.json");
        std::fs::write(&legacy, "{\"github_token\":\"gho_x\"}").unwrap();
        assert_eq!(get_migrating(&s, "copilot-auth", &legacy).as_deref(), Some("{\"github_token\":\"gho_x\"}"));
        assert!(!legacy.exists());
        assert_eq!(s.get("copilot-auth").as_deref(), Some("{\"github_token\":\"gho_x\"}"));
        // Nothing stored and no file: nothing.
        s.delete("copilot-auth");
        assert_eq!(get_migrating(&s, "copilot-auth", &legacy), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
