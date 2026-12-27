//! Independent first-cut controller. Its durable control record lives outside
//! both releases and databases. Never infer write authority from a timeout.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, path::Path};
use uuid::Uuid;
pub mod backup;
mod engine;
mod evidence;
pub(crate) mod files;
mod journal;
pub(crate) mod node_db;
pub mod postgres;
pub mod protections;
pub use protections::{ProtectionDir, ProtectionDirs};
mod restore_check;
pub(crate) mod return_check;
pub(crate) mod target;
pub use engine::*;
pub use evidence::*;
mod roster;
pub use roster::Accounts;
mod plan;
pub use plan::*;
mod cli;
pub mod host;
mod mac;
pub use cli::COMMANDS;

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
    Process,
    Postgres,
    Ledger,
    ProtectionUnavailable,
    Health,
    GrantUncertain,
}
pub(crate) fn now() -> i64 {
    (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64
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
