//! C1 strict read-only shadow inspection and isolated offline workspace preparation.
//!
//! Shadow reads run inside a single `REPEATABLE READ READ ONLY` transaction under
//! a pinned, unprivileged `shadow` login and never acquire execution authority,
//! business table write rights, leases, HTTP handlers, devices, models, or tasks.
//! Offline preparation is isolated from `read` and only initializes a dedicated,
//! empty database without touching live accounts, active writers, or signup slots.

use super::{progress, wire};
use sqlx::PgPool;

mod prepare;
mod read;
#[cfg(test)]
mod tests;

pub(crate) use prepare::{PrepareSpec, prepare, verify_prepared};

/// Contract capacity ceilings shared across shadow reads and validation.
pub(crate) const MAX_BLOCKS: usize = 65_536;
pub(crate) const MAX_BLOCK_BYTES: usize = 16 * 1024 * 1024;
pub(crate) const MAX_TOTAL_BYTES: usize = wire::MAX_BATCH_BYTES;

/// Consistent read-only snapshot of a committed shadow workspace for offline audit.
pub struct View {
    pub batch: wire::Batch,
    pub proof: progress::TargetCommitProof,
    pub blocks: Vec<wire::Block>,
}

/// Reads the current committed shadow stream, receipt, and complete ordered block
/// image inside one short `REPEATABLE READ READ ONLY` transaction.
pub(crate) async fn read(pool: &PgPool, binding: &wire::Binding) -> wire::Result<View> {
    read::read(pool, binding).await
}

/// Maps SQLx errors into closed `wire::Failure` codes without exposing SQL text,
/// schema paths, keys, or row values.
pub(crate) fn map_sqlx_error(err: sqlx::Error) -> wire::Failure {
    match err {
        sqlx::Error::Database(db) => map_pg_sqlstate(db.code().as_deref()),
        sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed => wire::Failure::Busy,
        sqlx::Error::RowNotFound => wire::Failure::UnknownCommit,
        _ => wire::Failure::Storage,
    }
}

pub(crate) fn map_pg_sqlstate(code: Option<&str>) -> wire::Failure {
    match code {
        Some("42501" | "28000" | "28P01") => wire::Failure::Permission,
        Some("42P01" | "42883" | "42703" | "42804" | "3F000") => wire::Failure::Schema,
        Some("40001" | "40P01" | "55P03" | "57014" | "53300") => wire::Failure::Busy,
        Some("23505" | "23503" | "23514" | "23P01" | "P7001" | "P7002" | "P7003") => {
            wire::Failure::Conflict
        }
        Some("22P02" | "22023") => wire::Failure::Invalid,
        _ => wire::Failure::Storage,
    }
}

/// Strict PostgreSQL identifier check (`[a-z][a-z0-9_]{0,62}`).
pub(crate) fn valid_pg_ident(ident: &str) -> bool {
    let bytes = ident.as_bytes();
    (1..=63).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
}

/// Canonical Core ID check matching `site::setup::postgres`.
pub(crate) fn valid_core_id(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}
