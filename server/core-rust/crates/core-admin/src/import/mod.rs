//! Offline import of closed SQLite backup copies. No SQL, row values,
//! credential material or paths are retained in errors or progress reports.
pub(crate) mod catalog;
pub mod commands;
pub(crate) mod forward;
mod history;
mod order;
mod parents;
pub use parents::{Rebuildable, RequiredParent};
mod privacy;
pub use privacy::verify_forget_state;
pub mod preferences;
mod preflight;
pub mod return_export;
mod secrets;
mod source;
mod target;

use crate::Command;
pub use history::UnknownRange;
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
    WalPresent,
    Unmapped,
    Mapping,
    Invalid,
    InvalidSource {
        table: &'static str,
        column: &'static str,
    },
    AlreadyRunning,
    BatchConflict,
    NewDatabaseRequired,
    AlreadySealed,
    Integrity,
    Busy,
    Database,
    Key,
    Interrupted,
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WalPresent => f.write_str("旧服务还没正常关闭，请重新取得无 WAL 的离线快照"),
            Self::BatchConflict => f.write_str("本次切换已有其他导入批次，请使用原快照和计划续跑"),
            Self::NewDatabaseRequired => {
                f.write_str("该工作区已有其他切换或代次的导入批次，请换新库")
            }
            Self::AlreadySealed => f.write_str("该导入批次已封存"),
            Self::AlreadyRunning => f.write_str("已有导入在运行"),
            Self::Busy => f.write_str("数据库繁忙，请稍后用原快照和原计划续跑"),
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
    fn from(error: sqlx::Error) -> Self {
        match core_store::postgres::db_error(error) {
            core_domain::CoreError::Busy => Self::Busy,
            _ => Self::Database,
        }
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
    pub(crate) fn encrypted(self) -> bool {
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
    /// Optional audit metadata for plans outside the built-in domain catalog.
    pub domain: Option<&'static str>,
    pub filter_reason: Option<&'static str>,
    /// Only regenerable vectors and indexes may discard missing parents.
    /// None leaves ordinary source and target FK enforcement unchanged.
    pub rebuildable: Option<Rebuildable>,
    /// The domain explicitly replaced source numbers in a staged projection.
    pub renumbered: bool,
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
#[inline(never)]
fn accept_all(_: RowView<'_>) -> Result<bool> {
    Ok(true)
}

impl Mapping {
    pub(crate) fn custom_filter(&self) -> bool {
        !std::ptr::fn_addr_eq(self.filter, accept_all as fn(RowView<'_>) -> Result<bool>)
    }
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
            domain: None,
            filter_reason: None,
            rebuildable: None,
            renumbered: false,
            target,
            keys,
            columns,
            disposition: Disposition::Copy,
            ignored: &[],
            defaults: &[],
            sequence: None,
            filter: accept_all,
            validate: |_| Ok(()),
        }
    }
    pub const fn omit(source: &'static str, disposition: Disposition) -> Self {
        Self {
            disposition,
            ..Self::copy(source, "", &[], &[])
        }
    }
    pub(crate) fn omitted(&self) -> bool {
        matches!(self.disposition, Disposition::Skip | Disposition::Rebuild)
    }
    pub(crate) fn sequence_source(&self) -> Option<&'static str> {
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
    pub(crate) fn table(&self) -> Result<String> {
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

pub(crate) fn ident(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 63
        || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
    {
        return Err(Error::Mapping);
    }
    Ok(())
}
pub(crate) const fn max_legacy_version() -> i64 {
    source::MAX_LEGACY_VERSION
}
pub(crate) fn legacy_migration_version(db: &rusqlite::Connection) -> Result<i64> {
    source::migration_version(db)
}
pub(crate) fn mapping_inputs(mapping: &Mapping) -> Vec<&'static str> {
    mapping.inputs()
}
pub(crate) fn history_owner(table: &str) -> Option<&'static str> {
    history::owner(table)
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
    pub omitted_rows: u64,
    pub sources: Vec<SourceAudit>,
    /// Physical rows that were verified to retain an unknown outcome.
    pub carried_unknown: BTreeMap<&'static str, UnknownRange>,
    /// Unique physical rows, including rows discarded by every projection.
    pub absent_ciphertext_rows: u64,
    pub ignored_columns: u64,
    pub mappings: Vec<Audit>,
    pub sessions: Option<crate::mapping::conversations::sessions::SessionReport>,
    pub domains: BTreeMap<&'static str, DomainAudit>,
}

#[derive(Default, serde::Serialize, Debug)]
pub struct SourceAudit {
    pub snapshot: usize,
    pub source: &'static str,
    pub owner: &'static str,
    pub source_rows: u64,
    pub matched_unique_rows: u64,
    pub dropped_rows: u64,
    /// Subset of dropped_rows, counted once across all projections.
    pub missing_parent: u64,
    pub omitted_rows: u64,
    pub absent_ciphertext_rows: u64,
    pub destinations: BTreeMap<&'static str, u64>,
    pub additional_copies: u64,
}

#[derive(Default, serde::Serialize, Debug)]
pub struct DomainAudit {
    /// Count each physical input once, assigned to its source owner.
    pub matched_unique_rows: u64,
    pub omitted_rows: u64,
    /// Per-destination skips for rows accepted by another projection.
    pub routed_away_rows: u64,
    pub routing_reasons: BTreeMap<&'static str, u64>,
    pub source_rows: u64,
    pub written_rows: u64,
    pub inserted_this_run: u64,
    pub filtered_rows: u64,
    pub filter_reasons: BTreeMap<&'static str, u64>,
    pub absent_ciphertext_rows: u64,
    pub renumbered_tables: BTreeSet<&'static str>,
    pub sequence_tables: BTreeSet<&'static str>,
}

#[derive(serde::Serialize, Debug)]
pub struct Audit {
    pub domain: &'static str,
    pub filter_reason: &'static str,
    pub inserted_this_run: u64,
    pub snapshot: usize,
    pub source: &'static str,
    pub target: &'static str,
    pub disposition: Disposition,
    pub ignored: &'static [&'static str],
    pub defaults: &'static [&'static str],
    pub scanned: u64,
    pub filtered: u64,
    /// Subset of this mapping's filtered rows rejected by a parent rule.
    pub missing_parent: u64,
    /// Source rows with at least one empty OptionalCiphertext, including filtered rows.
    pub absent_ciphertext_rows: u64,
}
struct Input<'a> {
    snapshot: usize,
    mapping: &'a Mapping,
    key: String,
    count: u64,
    routed_missing_parent: u64,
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
        progress: impl FnMut(&Report) -> bool,
    ) -> Result<Report> {
        self.run_checked(pool, files, seconds, None, progress).await
    }

    async fn run_checked(
        &self,
        pool: &PgPool,
        files: &[Snapshot<'_>],
        seconds: u32,
        mut cut: Option<commands::Cut<'_, '_>>,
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
            .map_err(|err| match err {
                sqlx::migrate::MigrateError::Execute(e) => match Error::from(e) {
                    Error::Busy => Error::Busy,
                    _ => Error::Integrity,
                },
                _ => Error::Integrity,
            })?;
        // Temporary relations outlive page commits. Never lend a session
        // with staging data to another caller, even after cancellation.
        let mut conn = pool.acquire().await?;
        conn.close_on_drop();
        let lock_key = target::lock_workspace(&mut conn, self.wid).await?;
        let result: Result<Report> = async {
            let mut import = Import::inspect(self, files, cut.as_ref())?;
            let mut on_page = |r: &Report| {
                if let Some(c) = &mut cut {
                    c.record(r)
                }
                progress(r)
            };
            let version = format!("{}:{}", self.version, self.chunk_size);
            if let Some(dst) = import
                .load(&mut conn, &version, seconds, &mut on_page)
                .await?
            {
                import
                    .complete(&mut conn, &dst, files, &mut progress, cut.as_mut())
                    .await?;
            } else {
                // All rows were filtered or omitted, or all tables empty.
                // The first durable result is verification itself. Nested
                // transactions here are savepoints of the same outer tx.
                let mut tx = target::scoped(&mut conn, self.wid).await?;
                let dst = target::Destination::start(&mut tx, self.wid, &import.snapshot, &version)
                    .await?;
                import.report.batch = dst.batch;
                import
                    .complete(&mut tx, &dst, files, &mut progress, cut.as_mut())
                    .await?;
                tx.commit().await?;
            }
            Ok(import.report)
        }
        .await;
        if result.is_err()
            && let Some(c) = &cut
        {
            c.discard_unsealed(&mut conn).await?;
        }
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
    fn inspect(
        plan: &'a Plan<'a>,
        files: &[Snapshot<'a>],
        cut: Option<&commands::Cut<'_, '_>>,
    ) -> Result<Self> {
        catalog::validate(catalog::DOMAINS)?;
        let mut sources = Vec::new();
        let mut inputs: Vec<Input<'_>> = Vec::new();
        let mut targets = BTreeMap::new();
        let mut seen = BTreeSet::new();
        let mut combined = Context::new(&SHA256);
        let mut report = Report::default();
        for (snapshot, file) in files.iter().enumerate() {
            let (db, hash) = source::Source::inspected(file.path, file.tables)?;
            privacy::check(
                &db.0,
                file,
                plan.secrets,
                cut.map_or(privacy::Journal::Sibling, commands::Cut::journal),
            )?;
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
                    routed_missing_parent: 0,
                });
                // Keep the audit in declaration order even when the graph
                // interleaves contributions from several snapshots.
                report.mappings.push(Audit {
                    domain: catalog::domain(m),
                    filter_reason: catalog::reason(m),
                    inserted_this_run: 0,
                    snapshot,
                    source: m.source,
                    target: m.target,
                    disposition: m.disposition,
                    ignored: m.ignored,
                    defaults: m.defaults,
                    scanned: if m.omitted() { count } else { 0 },
                    filtered: 0,
                    missing_parent: 0,
                    absent_ciphertext_rows: 0,
                });
            }
            combined.update(&hash);
            sources.push((db, hash));
        }
        let snapshot = combined.finish().as_ref().to_vec();
        if let Some(c) = cut {
            c.verify_digest(&snapshot)?;
        }
        Ok(Self {
            plan,
            sources,
            snapshot,
            inputs,
            targets,
            report,
        })
    }

    fn summarize(&mut self) -> Result<()> {
        let mut dropped = BTreeMap::new();
        for src in &self.report.sources {
            let summary = self.report.domains.entry(src.owner).or_default();
            summary.source_rows += src.source_rows;
            summary.matched_unique_rows += src.matched_unique_rows;
            summary.filtered_rows += src.dropped_rows;
            summary.omitted_rows += src.omitted_rows;
            summary.absent_ciphertext_rows += src.absent_ciphertext_rows;
            self.report.filtered += src.dropped_rows;
            self.report.omitted_rows += src.omitted_rows;

            dropped.insert((src.snapshot, src.source), src.dropped_rows);
            if src.missing_parent > 0 {
                *summary.filter_reasons.entry("missing_parent").or_default() += src.missing_parent;
            }
            let other = src
                .dropped_rows
                .checked_sub(src.missing_parent)
                .ok_or(Error::Integrity)?;
            if other != 0 {
                let reason = if src.destinations.len() > 1 {
                    "no_projection_matched"
                } else {
                    self.report
                        .mappings
                        .iter()
                        .find(|m| m.snapshot == src.snapshot && m.source == src.source)
                        .ok_or(Error::Mapping)?
                        .filter_reason
                };
                *summary.filter_reasons.entry(reason).or_default() += other;
            }
        }
        for (input, audit) in self.inputs.iter().zip(&self.report.mappings) {
            let m = input.mapping;
            if m.omitted() {
                continue;
            }
            let summary = self.report.domains.entry(audit.domain).or_default();
            let routed = audit
                .filtered
                .checked_sub(dropped[&(audit.snapshot, audit.source)])
                .ok_or(Error::Integrity)?;
            summary.routed_away_rows += routed;
            let other = routed
                .checked_sub(input.routed_missing_parent)
                .ok_or(Error::Integrity)?;
            if input.routed_missing_parent > 0 {
                *summary.routing_reasons.entry("missing_parent").or_default() +=
                    input.routed_missing_parent;
            }
            if other > 0 {
                *summary
                    .routing_reasons
                    .entry(audit.filter_reason)
                    .or_default() += other;
            }
            summary.written_rows += audit.scanned - audit.filtered;
            summary.inserted_this_run += audit.inserted_this_run;
            if m.renumbered && !m.omitted() {
                summary.renumbered_tables.insert(m.target);
            }
            if m.sequence_target()?.is_some() {
                summary.sequence_tables.insert(m.target);
            }
        }
        Ok(())
    }

    async fn complete(
        &mut self,
        conn: &mut sqlx::PgConnection,
        dst: &target::Destination,
        files: &[Snapshot<'_>],
        progress: &mut impl FnMut(&Report) -> bool,
        mut cut: Option<&mut commands::Cut<'_, '_>>,
    ) -> Result<()> {
        self.verify(conn, dst, progress).await?;
        self.summarize()?;
        self.rebuild_sessions(conn, dst, progress).await?;
        if let Some(cut) = cut.as_deref_mut() {
            cut.verify_origins(conn, dst, &self.report, progress)
                .await?;
        }
        // Check every companion journal before re-hashing any snapshot.
        // Both the ordinary and empty/filtered batch paths finish here.
        for ((db, _), file) in self.sources.iter().zip(files) {
            privacy::check(
                &db.0,
                file,
                self.plan.secrets,
                cut.as_deref()
                    .map_or(privacy::Journal::Sibling, commands::Cut::journal),
            )?;
        }
        for ((_, hash), file) in self.sources.iter().zip(files) {
            if source::fingerprint(file.path)? != *hash {
                return Err(Error::Integrity);
            }
        }
        if self.plan.seal {
            dst.finish(conn, cut, &self.report).await?;
            self.report.sealed = true;
        }
        Ok(())
    }

    async fn rebuild_sessions(
        &mut self,
        conn: &mut sqlx::PgConnection,
        dst: &target::Destination,
        progress: &mut impl FnMut(&Report) -> bool,
    ) -> Result<()> {
        let Some(core) = self.inputs.iter().find(|i| {
            i.mapping.source == "runtime_sessions" && i.mapping.target == "app.runtime_sessions"
        }) else {
            return Ok(());
        };
        let mut projections = self.inputs.iter().filter(|i| {
            i.mapping.source == "projections" && i.mapping.disposition == Disposition::Rebuild
        });
        let runtime = projections.next().ok_or(Error::Unmapped)?;
        if projections.next().is_some() {
            return Err(Error::Mapping);
        }
        // Reuse the verified SQLite transactions, never reopen either path.
        let [(core, _), (runtime, _)] = self
            .sources
            .get_disjoint_mut([core.snapshot, runtime.snapshot])
            .map_err(|_| Error::Mapping)?;
        self.report.sessions = Some(
            crate::mapping::conversations::sessions::import_sessions(
                conn,
                self.plan.wid,
                dst.batch,
                &mut core.0,
                &mut runtime.0,
            )
            .await?,
        );
        if !progress(&self.report) {
            return Err(Error::Interrupted);
        }
        Ok(())
    }

    async fn load(
        &mut self,
        conn: &mut sqlx::PgConnection,
        version: &str,
        cycle_seconds: u32,
        progress: &mut impl FnMut(&Report) -> bool,
    ) -> Result<Option<target::Destination>> {
        let mut destination: Option<target::Destination> = None;
        let rebuildable: BTreeSet<String> = self
            .targets
            .iter()
            .filter(|(_, table)| {
                table
                    .inputs
                    .iter()
                    .any(|&i| self.inputs[i].mapping.rebuildable.is_some())
            })
            .map(|(name, _)| name.clone())
            .collect();
        let groups =
            target::Destination::order(conn, self.targets.keys().cloned().collect(), &rebuildable)
                .await?;
        let backfill_after = if self.targets.contains_key(target::BOTS_TABLE) {
            if self.targets.contains_key(target::INBOX_TABLE) {
                Some(target::INBOX_TABLE)
            } else {
                Some(target::BOTS_TABLE)
            }
        } else {
            None
        };
        for group in groups {
            let mut tx = target::scoped(conn, self.plan.wid).await?;
            let mut bound = false;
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
                        audit.missing_parent +=
                            page.routes.iter().filter(|r| r.missing_parent).count() as u64;
                        if !page.rows.is_empty() {
                            let dst = match &destination {
                                Some(dst) => {
                                    if !bound {
                                        dst.bind(&mut tx).await?;
                                    }
                                    dst
                                }
                                None => {
                                    let dst = target::Destination::start(
                                        &mut tx,
                                        self.plan.wid,
                                        &self.snapshot,
                                        version,
                                    )
                                    .await?;
                                    self.report.batch = dst.batch;
                                    destination.insert(dst)
                                }
                            };
                            bound = true;
                            let inserted = table
                                .load(&mut tx, dst, input, number as i64, &page)
                                .await?;
                            self.report.inserted += inserted;
                            audit.inserted_this_run += inserted;
                            self.report.chunks += 1;
                        }
                        if !group.cyclic {
                            tx.commit().await?;
                            if !progress(&self.report) {
                                return Err(Error::Interrupted);
                            }
                            tx = target::scoped(conn, self.plan.wid).await?;
                            bound = false;
                        }
                    }
                    if self.report.mappings[index].scanned != input.count {
                        return Err(Error::Integrity);
                    }
                    self.report.tables += 1;
                }
                // Backfill missing app.inbox anchors right after app.inbox (or app.bots when
                // app.inbox is not mapped) so downstream tables with FKs to app.inbox load cleanly.
                if backfill_after == Some(name.as_str())
                    && let Some(dst) = &destination
                {
                    if !bound {
                        dst.bind(&mut tx).await?;
                        bound = true;
                    }
                    dst.ensure_bot_inboxes(&mut tx).await?;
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

        Ok(destination)
    }

    async fn verify(
        &mut self,
        conn: &mut sqlx::PgConnection,
        dst: &target::Destination,
        progress: &mut impl FnMut(&Report) -> bool,
    ) -> Result<()> {
        // No load transaction is open. Re-project one page at a time, even
        // for a large cycle, and never trust a saved checkpoint by itself.
        let mut chunks = 0_i64;
        let mut watermarks = 0_i64;
        // Every projection of the same physical table is ordered by its
        // checked SQLite primary key. Walk their keyset pages in lockstep.
        // Keep only route flags and the positions of parent misses across projections.
        let mut groups = BTreeMap::<_, Vec<usize>>::new();
        for (i, input) in self.inputs.iter().enumerate() {
            groups
                .entry((input.snapshot, input.mapping.source))
                .or_default()
                .push(i);
        }
        let mut verified = vec![0_i64; self.inputs.len()];
        for ((snapshot, source), indexes) in groups {
            let first = &self.inputs[indexes[0]];
            let owner = indexes
                .iter()
                .map(|&i| self.report.mappings[i].domain)
                .min_by_key(|d| (source == "secrets" && *d != "D16", *d))
                .ok_or(Error::Mapping)?;
            let mut audit = SourceAudit {
                snapshot,
                source,
                owner,
                source_rows: first.count,
                ..Default::default()
            };
            if first.mapping.omitted() {
                audit.omitted_rows = first.count;
                self.report.sources.push(audit);
                continue;
            }
            let db = &mut self.sources[snapshot].0;
            let mut after = Vec::new();
            let mut number = 0_i64;
            let mut routed_missing = BTreeMap::<usize, u64>::new();
            loop {
                let mut union = Vec::<source::Route>::new();
                let mut misses = Vec::new();
                let mut last = Vec::new();
                for &index in &indexes {
                    let input = &self.inputs[index];
                    let m = input.mapping;
                    let page =
                        db.page(m, &after, self.plan.chunk_size.into(), self.plan.secrets)?;
                    if index == indexes[0] {
                        union.resize(page.routes.len(), source::Route::default());
                        last = page.last.clone();
                    } else if page.last != last || page.routes.len() != union.len() {
                        return Err(Error::Integrity);
                    }
                    for (pos, (combined, route)) in union.iter_mut().zip(&page.routes).enumerate() {
                        combined.accepted |= route.accepted;
                        combined.absent |= route.absent;
                        combined.missing_parent |= route.missing_parent;
                        if route.missing_parent && indexes.len() > 1 {
                            misses.push((index, pos));
                        }
                    }
                    let n = page.rows.len() as u64;
                    *audit.destinations.entry(m.target).or_default() += n;
                    if n > 0 {
                        let mut tx = dst.transaction(conn).await?;
                        let table = self.targets.get_mut(&m.table()?).ok_or(Error::Mapping)?;
                        table.check(&mut tx, dst, input, number, &page).await?;
                        tx.commit().await?;
                        for at in page.carried_unknown {
                            self.report
                                .carried_unknown
                                .entry(source)
                                .or_default()
                                .record(at);
                        }
                        chunks += 1;
                        verified[index] += n as i64;
                        self.report.checked += n;
                    }
                    self.report.mappings[index].absent_ciphertext_rows +=
                        page.absent_ciphertext_rows;
                    if page.scanned > 0 && !progress(&self.report) {
                        return Err(Error::Interrupted);
                    }
                }
                if union.is_empty() {
                    break;
                }
                for (index, pos) in misses {
                    if union[pos].accepted {
                        *routed_missing.entry(index).or_default() += 1;
                    }
                }
                for route in union {
                    audit.matched_unique_rows += u64::from(route.accepted);
                    audit.dropped_rows += u64::from(!route.accepted);
                    audit.missing_parent += u64::from(!route.accepted && route.missing_parent);
                    audit.absent_ciphertext_rows += u64::from(route.absent);
                    self.report.absent_ciphertext_rows += u64::from(route.absent);
                }
                number += 1;
                after = last;
            }
            if audit.matched_unique_rows + audit.dropped_rows != first.count
                || indexes
                    .iter()
                    .any(|&i| verified[i] as u64 + self.report.mappings[i].filtered != first.count)
            {
                return Err(Error::Integrity);
            }
            for (index, count) in routed_missing {
                self.inputs[index].routed_missing_parent = count;
            }
            audit.additional_copies = audit
                .destinations
                .values()
                .sum::<u64>()
                .checked_sub(audit.matched_unique_rows)
                .ok_or(Error::Integrity)?;
            self.report.sources.push(audit);
        }
        let has_bots = self.targets.contains_key(target::BOTS_TABLE);
        for table in self.targets.values_mut() {
            let verified = table.inputs.iter().map(|&i| verified[i]).sum();
            let mut tx = dst.transaction(conn).await?;
            let mapping = self.inputs[table.inputs[0]].mapping;
            table
                .verify(&mut tx, dst, mapping, verified, has_bots)
                .await?;
            tx.commit().await?;
            watermarks += i64::from(mapping.sequence_source().is_some());
            self.report.verified_tables += 1;
            if !progress(&self.report) {
                return Err(Error::Interrupted);
            }
        }
        dst.check_inventory(conn, chunks, watermarks).await
    }
}

pub const COMMANDS: &[Command] = &[
    commands::COMMAND,
    Command {
        name: "export-return",
        run: return_export::run,
    },
    Command {
        name: "migrate",
        run: migrate_schema,
    },
    Command {
        name: "preflight",
        run: preflight::command,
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
pub(crate) mod tests;
