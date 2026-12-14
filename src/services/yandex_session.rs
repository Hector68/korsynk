//! Yandex Books sessions, one per sync user, in a file of their own.
//!
//! The cookie belongs to a person, not to the server, so it is kept per user and never in the
//! compose environment: several people can point the same KorSynk at their own libraries, and
//! replacing a cookie does not need a restart.
//!
//! The file sits beside the state file and is written atomically (temp file + rename) with owner
//! only permissions, because a session cookie is a bearer credential.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use serde::{Deserialize, Serialize};

use crate::services::store::Result;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    /// The Yandex login the cookie belongs to, for the status page.
    #[serde(default)]
    pub login: String,
    /// The public id in `books.yandex.ru/@<id>/books/all`.
    pub public_id: String,
    /// A `Cookie:` header copied from a signed-in session.
    pub cookie: String,
    /// When it was stored, in milliseconds.
    #[serde(default)]
    pub saved_at: i64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    #[serde(default)]
    sessions: BTreeMap<String, Session>,
}

pub struct SessionStore {
    path: PathBuf,
    state: RwLock<State>,
}

impl SessionStore {
    pub fn open(path: &Path) -> Result<Self> {
        let state = match std::fs::read(path) {
            Ok(bytes) if !bytes.is_empty() => serde_json::from_slice(&bytes)?,
            _ => State::default(),
        };

        Ok(Self {
            path: path.to_owned(),
            state: RwLock::new(state),
        })
    }

    pub fn get(&self, user: &str) -> Option<Session> {
        self.read().sessions.get(user).cloned()
    }

    pub fn save(&self, user: &str, session: Session) -> Result<()> {
        {
            let mut state = self.write();
            state.sessions.insert(user.to_owned(), session);
            self.persist(&state)?;
        }

        Ok(())
    }

    pub fn remove(&self, user: &str) -> Result<bool> {
        let mut state = self.write();
        let removed = state.sessions.remove(user).is_some();
        if removed {
            self.persist(&state)?;
        }

        Ok(removed)
    }

    pub fn users(&self) -> Vec<String> {
        self.read().sessions.keys().cloned().collect()
    }

    fn persist(&self, state: &State) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(state)?;
        let temporary = self.path.with_extension("json.tmp");
        std::fs::write(&temporary, bytes)?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600));
        }

        std::fs::rename(&temporary, &self.path)?;

        Ok(())
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, State> {
        self.state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, State> {
        self.state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Session {
    pub fn new(public_id: impl Into<String>, cookie: impl Into<String>, login: impl Into<String>) -> Self {
        // Wall clock rather than the framework's: a session is stored the same way in a test.
        let saved_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis() as i64);

        Self {
            login: login.into(),
            public_id: public_id.into(),
            cookie: cookie.into(),
            saved_at,
        }
    }

    /// The cookie as a header value, trimmed of the whitespace a copy-paste brings along.
    pub fn cookie_header(&self) -> &str {
        self.cookie.trim()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("korsynk-sessions-{name}-{}.json", std::process::id()))
    }

    #[test]
    fn sessions_survive_a_reopen_and_are_per_user() {
        let path = temp_path("roundtrip");
        let _ = std::fs::remove_file(&path);

        {
            let store = SessionStore::open(&path).unwrap();
            store
                .save("alice", Session::new("111", "Session_id=a", "alice-ya"))
                .unwrap();
            store
                .save("bob", Session::new("222", "Session_id=b", "bob-ya"))
                .unwrap();
        }

        let store = SessionStore::open(&path).unwrap();
        assert_eq!(store.get("alice").unwrap().public_id, "111");
        assert_eq!(store.get("bob").unwrap().login, "bob-ya");
        assert!(store.get("carol").is_none());
        assert_eq!(store.users().len(), 2);

        assert!(store.remove("alice").unwrap());
        assert!(!store.remove("alice").unwrap());

        let _ = std::fs::remove_file(&path);
    }
}
