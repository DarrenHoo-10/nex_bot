//! Offline import of closed SQLite backup copies. No SQL, row values,
//! credential material or paths are retained in errors or progress reports.
mod order;
mod privacy;
pub use privacy::verify_forget_state;
pub mod preferences;
mod secrets;
mod source;
mod target;

use crate::Command;
use ring::digest::{Context, SHA256};
pub use rusqlite::types::Value;
pub use secrets::Secrets;
use sqlx::PgPool;
use std::collections::BTreeMap;
use std::{collections::BTreeSet, ffi::OsString, io::BufRead, path::Path, process::ExitCode};
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Source,
    Unmapped,
    Mapping,
    Invalid,
    InvalidSource {
        table: &'static str,
        column: &'static str,
    },
    AlreadyRunning,
    Integrity,
    Database,
    Key,
    Interrupted,
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AlreadyRunning => f.write_str("已有导入在运行"),
            Self::InvalidSource { table, column } => write!(f, "源数据无效（{table}.{column}）"),
            _ => write!(f, "{self:?}"),
        }
    }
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
    /// An empty string means absent. The filter sees the original value.
    /// Retained rows require a nullable column and project the sentinel to NULL.
    OptionalCiphertext,
    /// Empty text requires a nonblank object key and a SHA-256 digest.
    /// By default both are source columns on this row.
    OffloadableCiphertext {
        object_key: &'static str,
        ciphertext_hash: &'static str,
        lookup: Option<ObjectLookup>,
    },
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ObjectLookup {
    pub table: &'static str,
    pub foreign_key: &'static str,
    pub local_key: &'static str,
}

impl Kind {
    fn encrypted(self) -> bool {
        matches!(
            self,
            Self::Ciphertext | Self::OptionalCiphertext | Self::OffloadableCiphertext { .. }
        )
    }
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
    /// Opt in to a wrapped object key on an OffloadableCiphertext column.
    pub envelope_prefix: Option<&'static str>,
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
            envelope_prefix: None,
            convert: None,
            derive: None,
        }
    }

    /// Preserve physical order independently of the SQLite pagination key.
    pub const fn legacy_seq() -> Self {
        Self {
            target: "legacy_seq",
            ..Self::new("rowid", Kind::InternalI64)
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
    /// Source column for the high-water mark. A legacy_seq target implies
    /// its source column when this is omitted.
    pub sequence: Option<&'static str>,
    pub filter: fn(RowView<'_>) -> Result<bool>,
    pub validate: fn(RowView<'_>) -> Result<()>,
}
impl Mapping {
    fn invalid_source(&self, c: &Column) -> Error {
        Error::InvalidSource {
            table: self.source,
            column: if c.source.is_empty() {
                c.target
            } else {
                c.source
            },
        }
    }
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
    fn sequence_source(&self) -> Option<&'static str> {
        self.sequence.or_else(|| {
            self.columns
                .iter()
                .find(|c| c.target == "legacy_seq")
                .map(|c| c.source)
        })
    }
    fn sequence_target(&self) -> Result<Option<&'static str>> {
        self.sequence_source()
            .map(|name| self.index(name).map(|i| self.columns[i].target))
            .transpose()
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
    pub verified_tables: u64,
    pub inserted: u64,
    pub sealed: bool,
    pub filtered: u64,
    /// Sum of mapping counts, accumulated only during verification.
    pub absent_ciphertext_rows: u64,
    pub ignored_columns: u64,
    pub mappings: Vec<Audit>,
    pub sessions: Option<crate::mapping::conversations::sessions::SessionReport>,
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
    /// Source rows with at least one empty OptionalCiphertext, including filtered rows.
    pub absent_ciphertext_rows: u64,
}
struct Input<'a> {
    snapshot: usize,
    mapping: &'a Mapping,
    key: String,
    count: u64,
}

impl Plan<'_> {
    /// A false return pauses at a committed page, a completed cycle, or a
    /// verification boundary. Re-enter with the same plan to recheck and resume.
    pub async fn run(
        &self,
        pool: &PgPool,
        files: &[Snapshot<'_>],
        progress: impl FnMut(&Report) -> bool,
    ) -> Result<Report> {
        self.run_with_cycle_timeout(pool, files, 300, progress)
            .await
    }

    /// Override only the transaction deadline for a single cyclic component.
    pub async fn run_with_cycle_timeout(
        &self,
        pool: &PgPool,
        files: &[Snapshot<'_>],
        seconds: u32,
        mut progress: impl FnMut(&Report) -> bool,
    ) -> Result<Report> {
        if self.version.is_empty()
            || files.is_empty()
            || !(1..=10_000).contains(&self.chunk_size)
            || !(1..=2_147_483).contains(&seconds)
        {
            return Err(Error::Mapping);
        }
        let _running = target::Running::enter(self.wid)?;
        core_store::postgres::migrate(pool, core_store::postgres::Migration::VerifyImport)
            .await
            .map_err(|_| Error::Integrity)?;
        // Temporary relations outlive page commits. Never lend a session
        // with staging data to another caller, even after cancellation.
        let mut conn = pool.acquire().await?;
        conn.close_on_drop();
        let lock_key = target::lock_workspace(&mut conn, self.wid).await?;
        let result: Result<Report> = async {
            let mut import = Import::inspect(self, files)?;
            let version = format!("{}:{}", self.version, self.chunk_size);
            let dst =
                target::Destination::begin(&mut conn, self.wid, &import.snapshot, &version).await?;
            import.report.batch = dst.batch;
            import.load(&mut conn, &dst, seconds, &mut progress).await?;
            import.verify(&mut conn, &dst, &mut progress).await?;
            // Rebuild only from the same frozen SQLite transactions we just
            // verified. A caller cannot accidentally seal a batch without the
            // privacy pass, or supply a different runtime.db on a retry.
            let find = |name: &str| import.inputs.iter().find(|i| i.mapping.source == name);
            if let Some(core) =
                find("runtime_sessions").filter(|i| i.mapping.target == "app.runtime_sessions")
            {
                let runtime = find("projections")
                    .filter(|i| i.mapping.disposition == Disposition::Rebuild)
                    .ok_or(Error::Unmapped)?;
                let [(core, _), (runtime, _)] = import
                    .sources
                    .get_disjoint_mut([core.snapshot, runtime.snapshot])
                    .map_err(|_| Error::Mapping)?;
                import.report.sessions = Some(
                    crate::mapping::conversations::sessions::import_sessions(
                        &mut conn,
                        self.wid,
                        dst.batch,
                        &mut core.0,
                        &mut runtime.0,
                    )
                    .await?,
                );
                if !progress(&import.report) {
                    return Err(Error::Interrupted);
                }
            }
            for ((db, hash), file) in import.sources.iter().zip(files) {
                privacy::preflight(&db.0, file, self.secrets)?;
                if source::fingerprint(file.path)? != *hash {
                    return Err(Error::Integrity);
                }
            }
            if self.seal {
                dst.finish(&mut conn).await?;
                import.report.sealed = true;
            }
            Ok(import.report)
        }
        .await;
        // Release synchronously for immediate retries. Dropping the dedicated
        // connection is the fallback when cancelled or disconnected.
        let unlocked = sqlx::query("SELECT pg_advisory_unlock($1)")
            .bind(lock_key)
            .execute(&mut *conn)
            .await;
        let report = result?;
        unlocked?;
        Ok(report)
    }
}

struct Import<'a> {
    plan: &'a Plan<'a>,
    sources: Vec<(source::Source, Vec<u8>)>,
    snapshot: Vec<u8>,
    inputs: Vec<Input<'a>>,
    targets: BTreeMap<String, target::Table>,
    report: Report,
}

impl<'a> Import<'a> {
    fn inspect(plan: &'a Plan<'a>, files: &[Snapshot<'a>]) -> Result<Self> {
        let mut sources = Vec::new();
        let mut inputs: Vec<Input<'_>> = Vec::new();
        let mut targets = BTreeMap::new();
        let mut seen = BTreeSet::new();
        let mut combined = Context::new(&SHA256);
        let mut report = Report::default();
        for (snapshot, file) in files.iter().enumerate() {
            let hash = source::fingerprint(file.path)?;
            let db = source::Source::open(file.path, file.tables)?;
            privacy::preflight(&db.0, file, plan.secrets)?;
            for m in file.tables {
                let key = format!("{snapshot}:{}:{}", m.source, m.target);
                if !seen.insert(key.clone()) {
                    return Err(Error::Mapping);
                }
                let (count, _, high) = db.stats(m)?;
                let count = count as u64;
                if m.omitted() {
                    report.tables += 1;
                } else {
                    if plan.secrets.is_none() && m.columns.iter().any(|c| c.kind.encrypted()) {
                        return Err(Error::Key);
                    }
                    let table = targets
                        .entry(m.table()?)
                        .or_insert_with(|| target::Table::new(inputs.len()));
                    if let Some(&first) = table.inputs.first() {
                        let previous = inputs[first].mapping;
                        if m.disposition != Disposition::Merge
                            || previous.disposition != Disposition::Merge
                            || previous.sequence_source() != m.sequence_source()
                            || previous.sequence_target()? != m.sequence_target()?
                        {
                            return Err(Error::Mapping);
                        }
                    }
                    table.inputs.push(inputs.len());
                    table.high = table.high.max(high);
                    report.ignored_columns += m.ignored.len() as u64;
                }
                inputs.push(Input {
                    snapshot,
                    mapping: m,
                    key,
                    count,
                });
                // Keep the audit in declaration order even when the graph
                // interleaves contributions from several snapshots.
                report.mappings.push(Audit {
                    snapshot,
                    source: m.source,
                    target: m.target,
                    disposition: m.disposition,
                    ignored: m.ignored,
                    defaults: m.defaults,
                    scanned: if m.omitted() { count } else { 0 },
                    filtered: 0,
                    absent_ciphertext_rows: 0,
                });
            }
            combined.update(&hash);
            sources.push((db, hash));
        }
        Ok(Self {
            plan,
            sources,
            snapshot: combined.finish().as_ref().to_vec(),
            inputs,
            targets,
            report,
        })
    }

    async fn load(
        &mut self,
        conn: &mut sqlx::PgConnection,
        dst: &target::Destination,
        cycle_seconds: u32,
        progress: &mut impl FnMut(&Report) -> bool,
    ) -> Result<()> {
        let groups = dst
            .order(conn, self.targets.keys().cloned().collect())
            .await?;
        for group in groups {
            let mut tx = dst.transaction(conn).await?;
            if group.cyclic {
                sqlx::query("SELECT set_config('transaction_timeout',$1,true)")
                    .bind(format!("{cycle_seconds}s"))
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("SET CONSTRAINTS ALL DEFERRED")
                    .execute(&mut *tx)
                    .await?;
            }
            for name in group.tables {
                let table = self.targets.get_mut(&name).ok_or(Error::Mapping)?;
                for index in table.inputs.clone() {
                    let input = &self.inputs[index];
                    let m = input.mapping;
                    table.prepare(&mut tx, m).await?;
                    let db = &mut self.sources[input.snapshot].0;
                    for (number, page) in db.pages(m, self.plan).enumerate() {
                        let page = page?;
                        let audit = &mut self.report.mappings[index];
                        audit.scanned += page.scanned;
                        let filtered = page.scanned - page.rows.len() as u64;
                        audit.filtered += filtered;
                        self.report.filtered += filtered;
                        if !page.rows.is_empty() {
                            self.report.inserted += table
                                .load(&mut tx, dst, input, number as i64, &page)
                                .await?;
                            self.report.chunks += 1;
                        }
                        if !group.cyclic {
                            tx.commit().await?;
                            if !progress(&self.report) {
                                return Err(Error::Interrupted);
                            }
                            tx = dst.transaction(conn).await?;
                        }
                    }
                    if self.report.mappings[index].scanned != input.count {
                        return Err(Error::Integrity);
                    }
                    self.report.tables += 1;
                }
            }
            if group.cyclic {
                sqlx::query("SET CONSTRAINTS ALL IMMEDIATE")
                    .execute(&mut *tx)
                    .await
                    .map_err(target::write_error)?;
            }
            tx.commit().await?;
            if group.cyclic && !progress(&self.report) {
                return Err(Error::Interrupted);
            }
        }

        Ok(())
    }

    async fn verify(
        &mut self,
        conn: &mut sqlx::PgConnection,
        dst: &target::Destination,
        progress: &mut impl FnMut(&Report) -> bool,
    ) -> Result<()> {
        // No load transaction is open. Re-project one page at a time, even
        // for a large cycle, and never trust a saved checkpoint by itself.
        for table in self.targets.values_mut() {
            let mut verified = 0;
            for index in table.inputs.clone() {
                let input = &self.inputs[index];
                let db = &mut self.sources[input.snapshot].0;
                for (number, page) in db.pages(input.mapping, self.plan).enumerate() {
                    let page = page?;
                    if !page.rows.is_empty() {
                        let mut tx = dst.transaction(conn).await?;
                        table
                            .check(&mut tx, dst, input, number as i64, &page)
                            .await?;
                        tx.commit().await?;
                        verified += page.rows.len() as i64;
                        self.report.checked += page.rows.len() as u64;
                    }
                    // A fully filtered page has no target rows or checkpoint.
                    self.report.mappings[index].absent_ciphertext_rows +=
                        page.absent_ciphertext_rows;
                    self.report.absent_ciphertext_rows += page.absent_ciphertext_rows;
                    if !progress(&self.report) {
                        return Err(Error::Interrupted);
                    }
                }
            }
            let mut tx = dst.transaction(conn).await?;
            table
                .verify(&mut tx, dst, self.inputs[table.inputs[0]].mapping, verified)
                .await?;
            tx.commit().await?;
            self.report.verified_tables += 1;
            if !progress(&self.report) {
                return Err(Error::Interrupted);
            }
        }
        Ok(())
    }
}

pub const COMMANDS: &[Command] = &[
    Command {
        name: "migrate",
        run: migrate_schema,
    },
    Command {
        name: "verify-secrets",
        run: verify_secrets,
    },
    Command {
        name: "import-preferences",
        run: import_preferences,
    },
];

// Usage: core-admin migrate <migration-directory>. The owner connection
// must never be handed to an importer, runtime process or HTTP handler.
fn migrate_schema(args: &[OsString]) -> ExitCode {
    let [dir] = args else {
        return ExitCode::FAILURE;
    };
    let Ok(url) = std::env::var("CORE_RUST_MIGRATION_DATABASE_URL") else {
        return ExitCode::FAILURE;
    };
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return ExitCode::FAILURE;
    };
    rt.block_on(async {
        let Ok(pool) = PgPool::connect(&url).await else {
            return ExitCode::FAILURE;
        };
        let result = core_store::postgres::migrate(
            &pool,
            core_store::postgres::Migration::Apply(Path::new(dir)),
        )
        .await;
        match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(
                sqlx::migrate::MigrateError::Execute(sqlx::Error::Database(e))
                | sqlx::migrate::MigrateError::ExecuteMigration(sqlx::Error::Database(e), _),
            ) if e.message().starts_with("unregistered bot_id tables:") => {
                eprintln!("{}", e.message());
                ExitCode::FAILURE
            }
            Err(_) => {
                eprintln!("Schema migration failed");
                ExitCode::FAILURE
            }
        }
    })
}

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
            eprintln!("Import failed ({error})");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests;
