//! Independent first-cut controller. Its durable control record lives outside
//! both releases and databases. Never infer write authority from a timeout.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, path::Path};
use uuid::Uuid;
pub mod backup;
pub(crate) mod child;
mod engine;
mod evidence;
pub(crate) mod files;
mod journal;
pub(crate) mod limits;
pub(crate) mod node_db;
pub mod postgres;
pub mod protections;
pub use protections::{ProtectionDir, ProtectionDirs};
mod restore_check;
pub(crate) mod return_check;
pub(crate) mod target;
pub(crate) mod window;
pub use engine::*;
pub use evidence::*;
mod roster;
pub use roster::Accounts;
mod plan;
pub use plan::*;
mod cli;
pub mod host;
mod mac;
pub mod mode;
pub use cli::COMMANDS;
#[cfg(test)]
pub(crate) use cli::{next_cut, run_init};

pub(crate) type Result<T> = std::result::Result<T, Failure>;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Failure {
    Usage,
    InvalidConfig,
    NotEmpty,
    Locked,
    Journal,
    Stale,
    Disk,
    Backup,
    Restore,
    Import,
    Statistics,
    SingleWriter,
    Isolation,
    Account(Uuid),
    AccountDirectory {
        wid: Uuid,
        key_prefix: KeyPrefix,
        unresolved: bool,
    },
    Drill,
    Uncertain,
    Window,
    Permission,
    Desktop,
    Process,
    Postgres,
    Ledger,
    ProtectionUnavailable,
    Health,
    NodeWriterUnavailable,
    NodeActivityUnavailable,
    NodeIsolationProbeUnavailable,
    GrantUncertain,
}
pub(crate) fn now() -> i64 {
    // Anchor Unix milliseconds once for persistence across CLI invocations.
    // The clock used for all later elapsed times in this process is monotonic.
    static BASE: std::sync::OnceLock<(i64, std::time::Instant)> = std::sync::OnceLock::new();
    let (unix, at) = BASE.get_or_init(|| {
        (
            (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64,
            std::time::Instant::now(),
        )
    });
    unix.saturating_add(i64::try_from(at.elapsed().as_millis()).unwrap_or(i64::MAX))
}
pub(crate) fn digest(data: &[u8]) -> String {
    use ring::digest::{SHA256, digest};
    digest(&SHA256, data)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
pub(crate) fn valid_hash(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub use journal::Journal;
#[cfg(test)]
#[path = "../../../../fixtures/switch/drill.rs"]
mod drill;
#[cfg(test)]
mod tests;

/// The installer may update its templates only after a completed return and
/// preservation. Errors, including a malformed journal, are not an idle site.
pub fn installation_in_progress(root: &Path) -> Result<bool> {
    match root.join("handoff.db").symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Ok(meta) if meta.is_file() => {
            let s = Journal::read(root)?;
            Ok(s.pending
                || s.next != Step::Complete
                || s.rollback_id.is_none()
                || s.needs_preservation())
        }
        _ => Err(Failure::Journal),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct KeyPrefix([u8; 12]);

impl TryFrom<String> for KeyPrefix {
    type Error = &'static str;
    fn try_from(value: String) -> std::result::Result<Self, Self::Error> {
        if value.len() != 12
            || !value
                .bytes()
                .all(|x| x.is_ascii_hexdigit() && !x.is_ascii_uppercase())
        {
            return Err("invalid folder prefix");
        }
        let mut bytes = [0; 12];
        bytes.copy_from_slice(value.as_bytes());
        Ok(Self(bytes))
    }
}
impl From<KeyPrefix> for String {
    fn from(value: KeyPrefix) -> Self {
        String::from_utf8_lossy(&value.0).into_owned()
    }
}
impl Failure {
    pub(crate) fn roster(key: &str, unresolved: bool) -> Self {
        let Some(key_prefix) = key
            .get(..12)
            .and_then(|s| KeyPrefix::try_from(s.to_owned()).ok())
        else {
            return Self::Isolation;
        };
        Self::AccountDirectory {
            wid: crate::site::accounts::legacy_id(key),
            key_prefix,
            unresolved,
        }
    }
    pub(crate) fn with_roster(self, s: &State) -> Self {
        match self {
            Self::Account(id) => s
                .accounts
                .get(&id)
                .or_else(|| s.preflight_accounts().get(&id))
                .map_or(self, |k| Self::roster(k, false)),
            other => other,
        }
    }
}
