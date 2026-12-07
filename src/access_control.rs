//! The app-wide padlock: access levels, salted SHA-256 password hashes and the idle lock.
//! A guard against mistakes, not security (the BMS itself takes every write). No Tauri types here.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::time::{Duration, Instant};

use serde::Serialize;
use sha2::{Digest, Sha256};

/// The PbmsTools defaults, so technicians already know them.
pub const DEFAULT_TECHNICIAN_PASSWORD: &str = "123456";
pub const DEFAULT_ADMIN_PASSWORD: &str = "888888";
/// The app locks itself after this long without use.
pub const IDLE_LOCK_TIMEOUT: Duration = Duration::from_secs(30 * 60);
pub const MINIMUM_PASSWORD_LENGTH: usize = 4;
const SALT_LENGTH: usize = 16;

/// What the user may do. Each level includes the ones below it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, serde::Deserialize)]
pub enum AccessLevel {
    /// End customers: view, poll, export, 1-click wake-up.
    Locked,
    /// Firmware update and automatic recovery (the light password).
    Technician,
    /// Everything: settings, calibration, rescue, serial numbers, MOSFETs, bootloader console.
    Admin,
}

impl AccessLevel {
    pub fn name(self) -> &'static str {
        match self {
            AccessLevel::Locked => "locked",
            AccessLevel::Technician => "technician",
            AccessLevel::Admin => "admin",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        match name {
            "technician" => Some(AccessLevel::Technician),
            "admin" => Some(AccessLevel::Admin),
            _ => None,
        }
    }
}

/// A salted SHA-256 hash of one password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasswordHash {
    salt: [u8; SALT_LENGTH],
    hash: [u8; 32],
}

impl PasswordHash {
    pub fn new(password: &str) -> Self {
        Self::with_salt(password, create_salt())
    }

    fn with_salt(password: &str, salt: [u8; SALT_LENGTH]) -> Self {
        Self { salt, hash: hash_password(password, &salt) }
    }

    pub fn matches(&self, password: &str) -> bool {
        hash_password(password, &self.salt) == self.hash
    }
}

fn hash_password(password: &str, salt: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(salt);
    hasher.update(password.as_bytes());
    hasher.finalize().into()
}

/// 16 bytes from the OS-seeded `RandomState` and the clock; enough for a mistake guard.
fn create_salt() -> [u8; SALT_LENGTH] {
    let mut salt = [0u8; SALT_LENGTH];
    for chunk in salt.chunks_mut(8) {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_nanos()));
        chunk.copy_from_slice(&hasher.finish().to_le_bytes());
    }
    salt
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn from_hex<const LENGTH: usize>(text: &str) -> Option<[u8; LENGTH]> {
    if text.len() != LENGTH * 2 || !text.is_ascii() {
        return None;
    }
    let mut bytes = [0u8; LENGTH];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(bytes)
}

/// The two password hashes, as kept in the config file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasswordStore {
    pub technician: PasswordHash,
    pub admin: PasswordHash,
}

impl Default for PasswordStore {
    fn default() -> Self {
        Self { technician: PasswordHash::new(DEFAULT_TECHNICIAN_PASSWORD), admin: PasswordHash::new(DEFAULT_ADMIN_PASSWORD) }
    }
}

impl PasswordStore {
    /// The highest level this password opens, or `None` if it opens nothing.
    pub fn level_for_password(&self, password: &str) -> Option<AccessLevel> {
        if self.admin.matches(password) {
            Some(AccessLevel::Admin)
        } else if self.technician.matches(password) {
            Some(AccessLevel::Technician)
        } else {
            None
        }
    }

    /// Sets the password for `level`. It must be long enough and must not be the other level's password.
    pub fn change_password(&mut self, level: AccessLevel, new_password: &str) -> Result<(), String> {
        if new_password.chars().count() < MINIMUM_PASSWORD_LENGTH {
            return Err(format!("the password needs at least {MINIMUM_PASSWORD_LENGTH} characters"));
        }
        let (changed, other) = match level {
            AccessLevel::Technician => (&mut self.technician, &self.admin),
            AccessLevel::Admin => (&mut self.admin, &self.technician),
            AccessLevel::Locked => return Err("the locked level has no password".into()),
        };
        if other.matches(new_password) {
            return Err("technician and admin need different passwords".into());
        }
        *changed = PasswordHash::new(new_password);
        Ok(())
    }

    /// One line per level: `<level> <salt hex> <SHA-256 hex>`.
    pub fn to_config_text(&self) -> String {
        [(AccessLevel::Technician, &self.technician), (AccessLevel::Admin, &self.admin)]
            .iter()
            .map(|(level, hash)| format!("{} {} {}\n", level.name(), to_hex(&hash.salt), to_hex(&hash.hash)))
            .collect()
    }

    /// Reads the config file text. A level that is missing or damaged gets its default password back.
    pub fn from_config_text(text: &str) -> Self {
        let mut store = Self::default();
        for line in text.lines() {
            let mut words = line.split_whitespace();
            let (Some(level), Some(salt), Some(hash)) = (words.next().and_then(AccessLevel::from_name), words.next(), words.next())
            else {
                continue;
            };
            let (Some(salt), Some(hash)) = (from_hex(salt), from_hex(hash)) else { continue };
            let password_hash = PasswordHash { salt, hash };
            match level {
                AccessLevel::Technician => store.technician = password_hash,
                AccessLevel::Admin => store.admin = password_hash,
                AccessLevel::Locked => {}
            }
        }
        store
    }
}

/// What the UI shows on the padlock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct AccessStatus {
    pub level: AccessLevel,
    /// Seconds until the idle lock, if unlocked.
    pub seconds_until_lock: Option<u64>,
}

/// The current unlock: which level, and when the user last did something.
#[derive(Debug, Default)]
pub struct AccessSession {
    unlocked: Option<(AccessLevel, Instant)>,
}

impl AccessSession {
    /// The level now; drops back to `Locked` once the idle timeout has passed.
    pub fn level(&mut self, now: Instant) -> AccessLevel {
        match self.unlocked {
            Some((level, last_activity)) if now.saturating_duration_since(last_activity) < IDLE_LOCK_TIMEOUT => level,
            _ => {
                self.unlocked = None;
                AccessLevel::Locked
            }
        }
    }

    pub fn status(&mut self, now: Instant) -> AccessStatus {
        let level = self.level(now);
        let seconds_until_lock =
            self.unlocked.map(|(_, last_activity)| IDLE_LOCK_TIMEOUT.saturating_sub(now.saturating_duration_since(last_activity)).as_secs());
        AccessStatus { level, seconds_until_lock }
    }

    pub fn unlock(&mut self, store: &PasswordStore, password: &str, now: Instant) -> Result<AccessLevel, String> {
        let level = store.level_for_password(password).ok_or("wrong password")?;
        self.unlocked = Some((level, now));
        Ok(level)
    }

    pub fn lock(&mut self) {
        self.unlocked = None;
    }

    /// The user did something: restart the idle timer (if still unlocked).
    pub fn record_activity(&mut self, now: Instant) {
        if self.level(now) != AccessLevel::Locked {
            if let Some((_, last_activity)) = self.unlocked.as_mut() {
                *last_activity = now;
            }
        }
    }

    /// `Ok` if the current level is at least `required` (and counts as activity); otherwise a message for the UI.
    pub fn require(&mut self, required: AccessLevel, now: Instant) -> Result<(), String> {
        if self.level(now) < required {
            return Err(format!("unlock as {} to use this (padlock in the top bar)", required.name()));
        }
        self.record_activity(now);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_passwords_open_their_levels() {
        let store = PasswordStore::default();
        assert_eq!(store.level_for_password("123456"), Some(AccessLevel::Technician));
        assert_eq!(store.level_for_password("888888"), Some(AccessLevel::Admin));
        assert_eq!(store.level_for_password("12345"), None);
        assert_eq!(store.level_for_password(""), None);
    }

    #[test]
    fn hash_is_salted_sha256() {
        let salt = [0u8; SALT_LENGTH];
        let hash = PasswordHash::with_salt("888888", salt);
        // SHA-256 of 16 zero bytes followed by "888888".
        let mut expected = Sha256::new();
        expected.update([0u8; 16]);
        expected.update(b"888888");
        assert_eq!(hash.hash, <[u8; 32]>::from(expected.finalize()));
        assert_ne!(PasswordHash::new("888888").salt, PasswordHash::new("888888").salt);
    }

    #[test]
    fn config_text_round_trips_and_holds_no_password() {
        let mut store = PasswordStore::default();
        store.change_password(AccessLevel::Admin, "secret-admin").unwrap();
        let text = store.to_config_text();
        assert!(!text.contains("secret-admin") && !text.contains("123456"));
        assert_eq!(text.lines().count(), 2);
        let loaded = PasswordStore::from_config_text(&text);
        assert_eq!(loaded, store);
        assert_eq!(loaded.level_for_password("secret-admin"), Some(AccessLevel::Admin));
        assert_eq!(loaded.level_for_password("888888"), None);
    }

    #[test]
    fn damaged_config_falls_back_to_defaults() {
        let store = PasswordStore::from_config_text("admin zz 00\ngarbage\n");
        assert_eq!(store.level_for_password("888888"), Some(AccessLevel::Admin));
        assert_eq!(store.level_for_password("123456"), Some(AccessLevel::Technician));
    }

    #[test]
    fn change_password_rules() {
        let mut store = PasswordStore::default();
        assert!(store.change_password(AccessLevel::Technician, "abc").is_err());
        assert!(store.change_password(AccessLevel::Technician, "888888").is_err());
        assert!(store.change_password(AccessLevel::Locked, "whatever").is_err());
        store.change_password(AccessLevel::Technician, "tech1").unwrap();
        assert_eq!(store.level_for_password("tech1"), Some(AccessLevel::Technician));
        assert_eq!(store.level_for_password("123456"), None);
    }

    #[test]
    fn session_unlocks_and_locks_after_idle_timeout() {
        let store = PasswordStore::default();
        let mut session = AccessSession::default();
        let start = Instant::now();
        assert_eq!(session.level(start), AccessLevel::Locked);
        assert!(session.unlock(&store, "nope", start).is_err());
        assert_eq!(session.unlock(&store, "123456", start), Ok(AccessLevel::Technician));
        assert!(session.require(AccessLevel::Technician, start).is_ok());
        assert!(session.require(AccessLevel::Admin, start).is_err());

        let almost = start + IDLE_LOCK_TIMEOUT - Duration::from_secs(1);
        assert_eq!(session.status(almost), AccessStatus { level: AccessLevel::Technician, seconds_until_lock: Some(1) });
        session.record_activity(almost);
        let after_first_timeout = start + IDLE_LOCK_TIMEOUT + Duration::from_secs(10);
        assert_eq!(session.level(after_first_timeout), AccessLevel::Technician);

        let idle = almost + IDLE_LOCK_TIMEOUT;
        assert_eq!(session.status(idle), AccessStatus { level: AccessLevel::Locked, seconds_until_lock: None });
        // Activity after the lock does not unlock again.
        session.record_activity(idle);
        assert_eq!(session.level(idle), AccessLevel::Locked);
    }

    #[test]
    fn admin_includes_technician_and_lock_clears() {
        let store = PasswordStore::default();
        let mut session = AccessSession::default();
        let now = Instant::now();
        session.unlock(&store, "888888", now).unwrap();
        assert!(session.require(AccessLevel::Technician, now).is_ok());
        assert!(session.require(AccessLevel::Admin, now).is_ok());
        session.lock();
        assert_eq!(session.level(now), AccessLevel::Locked);
    }
}
