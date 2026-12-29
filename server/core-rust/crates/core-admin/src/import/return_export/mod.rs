//! Encrypted rollback evidence. No commands here start a service, change a
//! lease or write the frozen SQLite copy. See README.md for the wire format.
mod archive;
pub(crate) mod cleaner;
mod plan;
mod postgres;

use super::{Error, Result};
use crate::switch::{files, postgres::Cluster};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::{Path, PathBuf},
    process::ExitCode,
};
use uuid::Uuid;

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Scope {
    pub cut_id: Uuid,
    pub cut_epoch: u64,
    pub edge: Uuid,
    pub wid: Uuid,
}
impl Scope {
    fn validate(self) -> Result<()> {
        if self.edge == self.wid
            || self.edge.is_nil()
            || self.wid.is_nil()
            || self.cut_id.is_nil()
            || !(1..=i64::MAX as u64).contains(&self.cut_epoch)
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    scope: Scope,
    cluster: Cluster,
    directory: PathBuf,
    key_file: PathBuf,
}

type Tables = BTreeMap<String, Vec<Value>>;
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    format: u32,
    pub scope: Scope,
    pub captured_ms: i64,
    /// Both authority rows were FROZEN in the transaction that read the data.
    #[serde(default)]
    pub frozen: bool,
    pub public_ready: bool,
    pub primary_ready: bool,
    pub state: Tables,
    pub inventory: Tables,
    pub evidence: Tables,
    pub unavailable: Vec<String>,
}
impl Snapshot {
    fn new(scope: Scope, captured_ms: i64) -> Self {
        Self {
            format: 1,
            scope,
            captured_ms,
            frozen: false,
            public_ready: false,
            primary_ready: false,
            state: Tables::new(),
            inventory: Tables::new(),
            evidence: Tables::new(),
            unavailable: vec![],
        }
    }
}

pub use archive::{Supplement, load};

fn export(path: &Path) -> Result<Supplement> {
    let config: Config = files::json(path).map_err(|_| Error::Invalid)?;
    config.scope.validate()?;
    let store = archive::Store::open(&config.directory, &config.key_file, config.scope)?;
    let _lock = store.lock()?;
    let snapshot = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let pool = config.cluster.pool().await.map_err(|_| Error::Database)?;
            postgres::capture(&pool, config.scope).await
        })?;
    store.publish(&snapshot)
}

pub(super) fn run(args: &[OsString]) -> ExitCode {
    let [path] = args else {
        return ExitCode::FAILURE;
    };
    match export(Path::new(path)) {
        Ok(result) => match serde_json::to_string(&result) {
            Ok(line) => {
                println!("{line}");
                ExitCode::SUCCESS
            }
            Err(_) => ExitCode::FAILURE,
        },
        Err(e) => {
            eprintln!("export-return failed ({e})");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests;
