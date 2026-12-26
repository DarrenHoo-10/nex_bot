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
    InternalI64,
    Int4,
    Real,
    Boolean,
    Jsonb,
    Timestamptz,
    Uuid,
    TextArray,
}

#[derive(Clone, Copy)]
pub struct RowView<'a> {
    names: &'a [&'static str],
    values: &'a [Value],
}
impl RowView<'_> {
    pub fn get(&self, name: &str) -> Result<&Value> {
        self.names
            .iter()
            .position(|n| *n == name)
            .and_then(|i| self.values.get(i))
            .ok_or(Error::Mapping)
    }
}

#[derive(Clone, Copy)]
pub struct Column {
    pub source: &'static str,
    pub target: &'static str,
    pub kind: Kind,
    pub nullable: bool,
    pub convert: Option<fn(Value) -> Result<Value>>,
    pub derive: Option<fn(RowView<'_>) -> Result<Value>>,
}
impl Column {
    pub const fn new(name: &'static str, kind: Kind) -> Self {
        Self {
            source: name,
            target: name,
            kind,
            nullable: false,
            convert: None,
            derive: None,
        }
    }
    pub const fn derived(
        name: &'static str,
        kind: Kind,
        f: fn(RowView<'_>) -> Result<Value>,
    ) -> Self {
        Self {
            source: "",
            derive: Some(f),
            ..Self::new(name, kind)
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, Debug)]
pub enum Disposition {
    Copy,
    Rebuild,
    Skip,
    Archive,
    Split,
    Merge,
}

#[derive(Clone, Copy)]
pub struct Mapping {
    pub source: &'static str,
    /// Bare table names default to app. Only app and control are valid.
    pub target: &'static str,
    pub disposition: Disposition,
    pub columns: &'static [Column],
    pub ignored: &'static [&'static str],
    pub defaults: &'static [&'static str],
    /// Ordered SQLite primary key, or ["rowid"] for a keyless table.
    pub keys: &'static [&'static str],
    pub sequence: Option<&'static str>,
    pub filter: fn(RowView<'_>) -> Result<bool>,
    pub validate: fn(RowView<'_>) -> Result<()>,
}
impl Mapping {
    pub const fn copy(
        source: &'static str,
        target: &'static str,
        keys: &'static [&'static str],
        columns: &'static [Column],
    ) -> Self {
        Self {
            source,
            target,
            keys,
            columns,
            disposition: Disposition::Copy,
            ignored: &[],
            defaults: &[],
            sequence: None,
            filter: |_| Ok(true),
            validate: |_| Ok(()),
        }
    }
    pub const fn omit(source: &'static str, disposition: Disposition) -> Self {
        Self {
            disposition,
            ..Self::copy(source, "", &[], &[])
        }
    }
    fn omitted(&self) -> bool {
        matches!(self.disposition, Disposition::Skip | Disposition::Rebuild)
    }
    fn table(&self) -> Result<String> {
        let (schema, name) = self.target.split_once('.').unwrap_or(("app", self.target));
        if !matches!(schema, "app" | "control") {
            return Err(Error::Mapping);
        }
        ident(name)?;
        Ok(format!("{schema}.{}", quote(name)))
    }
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
    pub filtered: u64,
    pub ignored_columns: u64,
    pub mappings: Vec<Audit>,
}

#[derive(serde::Serialize, Debug)]
pub struct Audit {
    pub snapshot: usize,
    pub source: &'static str,
    pub target: &'static str,
    pub disposition: Disposition,
    pub ignored: &'static [&'static str],
    pub defaults: &'static [&'static str],
    pub scanned: u64,
    pub filtered: u64,
}
impl Plan<'_> {
    /// Returning false at a durable page boundary pauses the import. For
    /// deferred foreign keys the final notification follows the group commit.
    /// Re-enter with the identical plan to resume.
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
        let mut targets = std::collections::BTreeMap::new();
        let mut combined = Context::new(&SHA256);
        for file in files {
            let hash = source::fingerprint(file.path)?;
            let db = source::Source::open(file.path, file.tables)?;
            for &m in file.tables {
                if m.omitted() {
                    continue;
                }
                if self.secrets.is_none() && m.columns.iter().any(|c| c.kind == Kind::Ciphertext) {
                    return Err(Error::Key);
                }
                use std::collections::btree_map::Entry;
                match targets.entry(m.table()?) {
                    Entry::Vacant(slot) => {
                        slot.insert((m, 0i64, None::<i64>, 0i64));
                    }
                    Entry::Occupied(slot) => {
                        let previous = slot.get().0;
                        if m.disposition != Disposition::Merge
                            || previous.disposition != Disposition::Merge
                            || previous.sequence != m.sequence
                        {
                            return Err(Error::Mapping);
                        }
                    }
                }
            }
            combined.update(&hash);
            sources.push((db, hash));
        }
        let version = format!("{}:{}", self.version, self.chunk_size);
        let snapshot = combined.finish();
        let mut dst =
            target::Destination::begin(pool, self.wid, snapshot.as_ref(), &version).await?;
        let mut report = Report {
            batch: dst.batch,
            ..Report::default()
        };
        let mut seen = BTreeSet::new();
        for (file_id, ((db, hash), file)) in sources.into_iter().zip(files).enumerate() {
            for m in file.tables {
                let source = format!("{file_id}:{}:{}", m.source, m.target);
                if !seen.insert(source.clone()) {
                    return Err(Error::Mapping);
                }
                let (count, _, high) = db.stats(m)?;
                let mut audit = Audit {
                    snapshot: file_id,
                    source: m.source,
                    target: m.target,
                    disposition: m.disposition,
                    ignored: m.ignored,
                    defaults: m.defaults,
                    scanned: 0,
                    filtered: 0,
                };
                report.tables += 1;
                if m.omitted() {
                    audit.scanned = count as u64;
                    report.mappings.push(audit);
                    continue;
                }
                report.ignored_columns += m.ignored.len() as u64;
                let pk = dst.prepare(m).await?;
                let (_, total, max, water) = targets.get_mut(&m.table()?).ok_or(Error::Mapping)?;
                *water = (*water).max(high);
                let mut last = Vec::new();
                let mut number = 0;
                loop {
                    let page = db.page(m, &last, self.chunk_size.into(), self.secrets)?;
                    if page.scanned == 0 {
                        break;
                    }
                    audit.scanned += page.scanned;
                    let filtered = page.scanned - page.rows.len() as u64;
                    audit.filtered += filtered;
                    report.filtered += filtered;
                    if !page.rows.is_empty() {
                        if let Some(seq) = m.sequence {
                            let index = m.index(seq)?;
                            for row in &page.rows {
                                let Value::Integer(n) = row[index] else {
                                    return Err(Error::Invalid);
                                };
                                *max = Some(max.map_or(n, |old| old.max(n)));
                            }
                        }
                        let inserted = dst.chunk(m, &source, &pk, number, &page).await?;
                        *total += page.rows.len() as i64;
                        report.inserted += inserted;
                        report.checked += page.rows.len() as u64;
                        report.chunks += 1;
                        if !dst.grouped && !progress(&report) {
                            return Err(Error::Interrupted);
                        }
                    }
                    number += 1;
                    last = page.last;
                }
                if audit.scanned != count as u64 {
                    return Err(Error::Integrity);
                }
                report.mappings.push(audit);
            }
            if source::fingerprint(file.path)? != hash {
                return Err(Error::Integrity);
            }
        }
        // Audit each destination once, after all contributing snapshots.
        let grouped = dst.grouped;
        dst.grouped = true;
        for (m, total, max, high) in targets.into_values() {
            dst.verify(&m, (total, max.unwrap_or(0), high)).await?;
        }
        dst.finish(self.seal).await?;
        report.sealed = self.seal;
        if grouped {
            progress(&report);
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
