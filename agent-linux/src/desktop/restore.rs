//! The portal's restore token, kept so KDE does not ask again.
//!
//! A restore token lets the *same host user* start a ScreenCast session
//! without KDE's dialog. It is not a Windowcast credential: it says nothing
//! about which peer may watch, and it is never sent to a peer or stored in the
//! identity or trust stores. Two different things, kept apart:
//!
//! * **same-host reconnect**: a peer already trusted by this host reconnects
//!   and resumes without a PIN (the pairing and trust path);
//! * **portal restore after a host restart**: this module; it only skips
//!   KDE's own prompt.
//!
//! A reconnecting peer therefore never makes the host skip the Windowcast
//! grant, and a valid token never makes the host skip pairing.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

/// A token longer than this, or with anything but printable ASCII, is
/// treated as garbage.
const MAX_TOKEN: usize = 512;

/// One token in one file, written only by the host's own user.
pub struct RestoreStore {
    path: PathBuf,
}

impl RestoreStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        RestoreStore { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The saved token, or `None` when there is none or the file is not a
    /// token (a damaged file is the same as no file: KDE just asks again).
    pub fn load(&self) -> Option<String> {
        let text = fs::read_to_string(&self.path).ok()?;
        let token = text.trim_end_matches(['\n', '\r']);
        valid(token).then(|| token.to_string())
    }

    /// Saves `token`, replacing any earlier one atomically, readable by the
    /// owner only.
    pub fn save(&self, token: &str) -> io::Result<()> {
        if !valid(token) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a restore token",
            ));
        }
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let temp = self.path.with_extension("tmp");
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temp)?;
        file.write_all(token.as_bytes())?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        fs::rename(&temp, &self.path)
    }

    /// Removes the saved token (KDE revoked it, or the owner asked).
    pub fn forget(&self) -> io::Result<()> {
        match fs::remove_file(&self.path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

fn valid(token: &str) -> bool {
    !token.is_empty() && token.len() <= MAX_TOKEN && token.bytes().all(|b| (0x21..=0x7e).contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("windowcast-restore-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_saved_token_comes_back() {
        let dir = dir("roundtrip");
        let store = RestoreStore::new(dir.join("state/token"));
        assert_eq!(store.load(), None);
        store.save("abc-123_DEF").unwrap();
        assert_eq!(store.load().as_deref(), Some("abc-123_DEF"));
        store.save("second").unwrap();
        assert_eq!(store.load().as_deref(), Some("second"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_file_is_private_to_the_owner() {
        let dir = dir("mode");
        let store = RestoreStore::new(dir.join("token"));
        store.save("secret").unwrap();
        let mode = fs::metadata(store.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "mode {mode:o}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn garbage_is_not_a_token() {
        let dir = dir("garbage");
        let store = RestoreStore::new(dir.join("token"));
        assert!(store.save("").is_err());
        assert!(store.save("has space").is_err());
        assert!(store.save(&"x".repeat(MAX_TOKEN + 1)).is_err());
        fs::create_dir_all(&dir).unwrap();
        fs::write(store.path(), b"two words\n").unwrap();
        assert_eq!(store.load(), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn forgetting_is_idempotent() {
        let dir = dir("forget");
        let store = RestoreStore::new(dir.join("token"));
        store.forget().unwrap();
        store.save("t").unwrap();
        store.forget().unwrap();
        assert_eq!(store.load(), None);
        store.forget().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }
}
