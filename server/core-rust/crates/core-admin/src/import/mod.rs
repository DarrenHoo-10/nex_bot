//! Offline import of closed SQLite backup copies. No SQL, row values,
//! credential material or paths are retained in errors or progress reports.
pub mod preferences;
mod secrets;
mod source;
mod target;

use crate::Command;
use ring::digest::{Context, SHA256};
pub use rusqlite::types::Value;
pub use secrets::Secrets;
use sqlx::PgPool;
use std::{collections::BTreeSet, ffi::OsString, io::BufRead, path::Path, process::ExitCode};
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Source,
    Unmapped,
    Mapping,
    Invalid,
    Integrity,
    Database,
    Key,
    Interrupted,
}
pub type Result<T> = std::result::Result<T, Error>;
impl From<rusqlite::Error> for Error {
    fn from(_: rusqlite::Error) -> Self {
        Self::Source
    }
}
impl From<std::io::Error> for Error {
    fn from(_: std::io::Error) -> Self {
        Self::Source
    }
}
impl From<sqlx::Error> for Error {
    fn from(_: sqlx::Error) -> Self {
        Self::Database
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Text,
    Ciphertext,
    Bytes,
    Integer,
    Real,
    Boolean,
}
pub struct Column {
    pub source: &'static str,
    pub target: &'static str,
    pub kind: Kind,
    pub nullable: bool,
    pub convert: Option<fn(Value) -> Result<Value>>,
}
impl Column {
    pub const fn new(name: &'static str, kind: Kind) -> Self {
        Self {
            source: name,
            target: name,
            kind,
            nullable: false,
            convert: None,
        }
    }
}
pub struct Mapping {
    pub source: &'static str,
    pub target: &'static str,
    pub columns: &'static [Column],
    /// All source PK columns, in declared order.
    pub keys: &'static [&'static str],
    pub sequence: Option<&'static str>,
    pub validate: fn(&[Value]) -> Result<()>,
}
impl Mapping {
    fn index(&self, name: &str) -> Result<usize> {
        self.columns
            .iter()
            .position(|c| c.source == name)
            .ok_or(Error::Mapping)
    }
}
fn ident(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 63
        || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
    {
        return Err(Error::Mapping);
    }
    Ok(())
}
fn quote(name: &str) -> String {
    format!("\"{name}\"")
}

pub struct Snapshot<'a> {
    pub path: &'a Path,
    pub tables: &'a [Mapping],
}
pub struct Plan<'a> {
    pub wid: Uuid,
    pub version: &'a str,
    pub chunk_size: u32,
    pub secrets: Option<&'a Secrets>,
    pub seal: bool,
}

#[derive(Default, serde::Serialize, Debug)]
pub struct Report {
    pub batch: Uuid,
    pub tables: u64,
    pub chunks: u64,
    pub checked: u64,
    pub inserted: u64,
    pub sealed: bool,
}

impl Plan<'_> {
    /// The progress callback runs only after a durable checkpoint. Returning
    /// false stops at that boundary. Re-enter with the identical plan to resume.
    pub async fn run(
        &self,
        pool: &PgPool,
        files: &[Snapshot<'_>],
        mut progress: impl FnMut(&Report) -> bool,
    ) -> Result<Report> {
        if self.version.is_empty() || files.is_empty() || !(1..=10_000).contains(&self.chunk_size) {
            return Err(Error::Mapping);
        }
        let mut sources = Vec::new();
        let mut seen = BTreeSet::new();
        let mut targets = BTreeSet::new();
        let mut combined = Context::new(&SHA256);
        for file in files {
            let hash = source::fingerprint(file.path)?;
            let db = source::Source::open(file.path, file.tables)?;
            for table in file.tables {
                if !seen.insert(table.source) || !targets.insert(table.target) {
                    return Err(Error::Mapping);
                }
            }
            combined.update(&hash);
            sources.push((db, hash));
        }
        let version = format!("{}:{}", self.version, self.chunk_size);
        let snapshot = combined.finish();
        let dst = target::Destination::begin(pool, self.wid, snapshot.as_ref(), &version).await?;
        let mut report = Report {
            batch: dst.batch,
            ..Report::default()
        };
        for ((db, hash), file) in sources.into_iter().zip(files) {
            for m in file.tables {
                let mut last = Vec::new();
                let mut number = 0;
                let mut count = 0;
                loop {
                    let page = db.page(m, &last, self.chunk_size.into(), self.secrets)?;
                    if page.rows.is_empty() {
                        break;
                    }
                    let inserted = dst.chunk(m, number, &page).await?;
                    count += page.rows.len() as i64;
                    report.inserted += inserted;
                    report.checked += page.rows.len() as u64;
                    report.chunks += 1;
                    if !progress(&report) {
                        return Err(Error::Interrupted);
                    }
                    number += 1;
                    last = page.last;
                }
                let stats = db.stats(m)?;
                if stats.0 != count {
                    return Err(Error::Integrity);
                }
                dst.verify(m, stats).await?;
                report.tables += 1;
            }
            if source::fingerprint(file.path)? != hash {
                return Err(Error::Integrity);
            }
        }
        if self.seal {
            dst.seal().await?;
            report.sealed = true;
        }
        Ok(report)
    }
}

pub const COMMANDS: &[Command] = &[
    Command {
        name: "verify-secrets",
        run: verify_secrets,
    },
    Command {
        name: "import-preferences",
        run: import_preferences,
    },
];

fn verify_secrets(args: &[OsString]) -> ExitCode {
    let key = match args {
        [dir] => Secrets::load(Path::new(dir), None),
        [dir, name] => name
            .to_str()
            .ok_or(Error::Key)
            .and_then(|name| Secrets::load(Path::new(dir), Some(name))),
        _ => Err(Error::Key),
    };
    let (mut success, mut failure) = (0_u64, 0_u64);
    for line in std::io::stdin().lock().lines() {
        match line {
            Ok(value) if key.as_ref().is_ok_and(|k| k.verify(&value)) => success += 1,
            Ok(_) => failure += 1,
            Err(_) => {
                failure += 1;
                break;
            }
        }
    }
    println!("success={success} failure={failure}");
    if key.is_ok() && success > 0 && failure == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn import_preferences(args: &[OsString]) -> ExitCode {
    let [path] = args else {
        return ExitCode::FAILURE;
    };
    let Ok(url) = std::env::var("CORE_RUST_IMPORT_DATABASE_URL") else {
        return ExitCode::FAILURE;
    };
    let Some(wid) = std::env::var("CORE_RUST_IMPORT_WID")
        .ok()
        .and_then(|w| Uuid::parse_str(&w).ok())
    else {
        return ExitCode::FAILURE;
    };
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return ExitCode::FAILURE;
    };
    let result = rt.block_on(async {
        let pool = PgPool::connect(&url).await?;
        let plan = Plan {
            wid,
            version: "preferences-1",
            chunk_size: 512,
            secrets: None,
            seal: false,
        };
        plan.run(
            &pool,
            &[Snapshot {
                path: Path::new(path),
                tables: preferences::TABLES,
            }],
            |_| true,
        )
        .await
    });
    match result {
        Ok(report) => {
            println!(
                "tables={} checked={} inserted={}",
                report.tables, report.checked, report.inserted
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("Import failed ({error:?})");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests;
