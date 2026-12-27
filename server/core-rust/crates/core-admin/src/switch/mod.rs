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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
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
