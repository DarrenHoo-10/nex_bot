//! Executable source-table catalog and read-only SQLite schema verifier for
//! forward-only migration (`core.db` and `runtime.db` -> PostgreSQL).
//!
//! Every business table entry is derived directly from the production
//! `import::catalog::DOMAINS`, `import::commands::mappings::Registry`, and
//! `mapping/**` `Mapping` declarations so forward consumers (`B1`/`B2`) reuse
//! the exact offline projections without guessing by table name or duplicating
//! hundreds of schemas.
//!
//! No file paths, SQL statements, row/PK values, credentials, or raw unknown
//! identifiers are emitted in errors.

use super::Source;
use crate::import::{
    self, Disposition, Mapping, catalog as import_catalog, commands::mappings as import_mappings,
};
use rusqlite::{Connection, OptionalExtension};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Exact CDC metadata table name per the forward-migration contract.
pub const CDC_META_TABLE: &str = "__nex_cdc_meta";

/// Exact CDC change-hint event table name per the forward-migration contract.
pub const CDC_EVENTS_TABLE: &str = "__nex_cdc_events";

/// The ONLY two allowed CDC internal tables. Any other `__nex_cdc_*` table is
/// rejected as [`FindingKind::RogueCdcTable`].
pub const CDC_INTERNAL_TABLES: &[&str] = &[CDC_META_TABLE, CDC_EVENTS_TABLE];

/// Reserved CDC prefix shared by CDC triggers and internal tables.
pub const CDC_TRIGGER_PREFIX: &str = "__nex_cdc_";

/// Maximum legacy SQLite `schema_migrations` version verified by the catalog.
pub const MAX_LEGACY_SCHEMA_VERSION: i64 = import::max_legacy_version();

/// Schema-qualified PostgreSQL targets rebuilt by `import_sessions` from
/// `runtime_sessions` (`core.db`) + `projections`/`projection_entries`
/// (`runtime.db`) + `context_checkpoints`/`conversation_handovers` (`core.db`).
pub const SESSION_DERIVED_TARGETS: &[&str] = &[
    "app.session_event",
    "app.session_branch",
    "app.session_checkpoint",
    "app.chat_provenance",
    "app.pending_tool",
    "app.runtime_handover_proof",
    "app.conversation_handovers",
    "app.context_checkpoints",
    "app.runtime_proposal",
];

const CONTEXT_CHECKPOINT_TARGETS: &[&str] = &["app.context_checkpoints"];
const CONVERSATION_HANDOVER_TARGETS: &[&str] = &["app.conversation_handovers"];
const APPROVAL_DERIVED_TARGETS: &[&str] = &["app.legacy_approval_proof"];
const CONTROL_STOCK_TARGETS: &[&str] = &["control.stock_import_origin"];
const APP_STOCK_TARGETS: &[&str] = &["app.stock_import_origin"];

/// Exact schema specification of a contract-defined CDC internal table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct CdcInternalSpec {
    pub table: &'static str,
    pub keys: &'static [&'static str],
    pub columns: &'static [&'static str],
    pub strategy: MigrationStrategy,
    pub reason: &'static str,
}

const CDC_META_SPEC: CdcInternalSpec = CdcInternalSpec {
    table: CDC_META_TABLE,
    keys: &["id"],
    columns: &[
        "id",
        "version",
        "source",
        "workspace_key",
        "generation",
        "schema_version",
        "head",
        "floor",
        "max_events",
        "state",
    ],
    strategy: MigrationStrategy::CdcInternal,
    reason: "cdc_internal_metadata_watermark_and_state",
};

const CDC_EVENTS_SPEC: CdcInternalSpec = CdcInternalSpec {
    table: CDC_EVENTS_TABLE,
    keys: &["seq"],
    columns: &["seq", "table_name", "op", "old_rowid", "new_rowid", "at_ms"],
    strategy: MigrationStrategy::CdcInternal,
    reason: "cdc_internal_change_hint_log",
};

/// Returns `true` ONLY for the two contract-defined CDC internal tables
/// (`__nex_cdc_meta` and `__nex_cdc_events`). Returns `false` for any other
/// `__nex_cdc_*` table so rogue tables are never silently skipped.
pub fn is_cdc_internal_table(table: &str) -> bool {
    matches!(table, CDC_META_TABLE | CDC_EVENTS_TABLE)
}

/// Returns `true` if `table` uses the reserved `__nex_cdc_` prefix.
pub fn has_cdc_prefix(table: &str) -> bool {
    table.starts_with(CDC_TRIGGER_PREFIX)
}

/// Returns the contract schema specification for an exact CDC internal table.
pub fn cdc_internal_spec(table: &str) -> Option<CdcInternalSpec> {
    match table {
        CDC_META_TABLE => Some(CDC_META_SPEC),
        CDC_EVENTS_TABLE => Some(CDC_EVENTS_SPEC),
        _ => None,
    }
}

/// Fixed source schema for omitted `Disposition::Rebuild` real SQLite tables
/// whose rows are converted by `mapping::conversations::sessions::import_sessions`.
struct FixedRebuildSchema {
    table: &'static str,
    keys: &'static [&'static str],
    columns: &'static [&'static str],
    derived_targets: &'static [&'static str],
    reason: &'static str,
}

const FIXED_REBUILD_SCHEMAS: &[FixedRebuildSchema] = &[
    FixedRebuildSchema {
        table: "projections",
        keys: &["id"],
        columns: &["id", "entries"],
        derived_targets: SESSION_DERIVED_TARGETS,
        reason: "pi_session_legacy_projection_rebuilt_via_import_sessions",
    },
    FixedRebuildSchema {
        table: "projection_entries",
        keys: &["runtime_id", "seq"],
        columns: &["runtime_id", "seq", "entry_id", "json"],
        derived_targets: SESSION_DERIVED_TARGETS,
        reason: "pi_session_entries_rebuilt_via_import_sessions",
    },
    FixedRebuildSchema {
        table: "context_checkpoints",
        keys: &["id"],
        columns: &[
            "id",
            "bot_id",
            "task_id",
            "conversation_id",
            "summary",
            "first_entry",
            "last_entry",
            "tokens_before",
            "created_at",
        ],
        derived_targets: CONTEXT_CHECKPOINT_TARGETS,
        reason: "pi_session_context_checkpoints_rebuilt_via_import_sessions",
    },
    FixedRebuildSchema {
        table: "conversation_handovers",
        keys: &["conversation_id"],
        columns: &[
            "conversation_id",
            "bot_id",
            "first_entry",
            "last_entry",
            "started_at",
            "ended_at",
            "body",
            "model",
            "input_tokens",
            "output_tokens",
            "cache_read",
            "cache_write",
            "duration_ms",
            "notes_snapshot_json",
            "gathered_at",
            "created_at",
        ],
        derived_targets: CONVERSATION_HANDOVER_TARGETS,
        reason: "pi_session_handovers_rebuilt_via_import_sessions",
    },
];

fn fixed_rebuild_schema(table: &str) -> Option<&'static FixedRebuildSchema> {
    FIXED_REBUILD_SCHEMAS
        .iter()
        .find(|spec| spec.table == table)
}

const FTS5_SHADOW_SUFFIXES: &[&str] = &["_data", "_idx", "_content", "_docsize", "_config"];

fn fts5_table_kind(table: &str) -> Option<SourceTableKind> {
    if table.ends_with("_search") {
        return Some(SourceTableKind::Virtual);
    }
    for suffix in FTS5_SHADOW_SUFFIXES {
        if let Some(stem) = table.strip_suffix(suffix)
            && stem.ends_with("_search")
        {
            return Some(SourceTableKind::Shadow);
        }
    }
    None
}

/// Target PostgreSQL authority schema.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Authority {
    Control,
    App,
    None,
}

/// Expected SQLite object type from `PRAGMA main.table_list`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceTableKind {
    Table,
    Virtual,
    Shadow,
    CdcInternal,
}

impl SourceTableKind {
    pub const fn sqlite_type(self) -> &'static str {
        match self {
            Self::Table | Self::CdcInternal => "table",
            Self::Virtual => "virtual",
            Self::Shadow => "shadow",
        }
    }
}

/// High-level forward-migration strategy for a source SQLite table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationStrategy {
    /// Direct projection (`Copy`/`Split`/`Merge`/`Archive`) through real `Mapping`s.
    DirectMap,
    /// Derived or rebuildable state: Pi session projections, FTS5 search indexes,
    /// and regenerable vector/chunk tables.
    DerivedRebuild,
    /// Protected credentials, auth/session/secret ledgers, encrypted columns, or
    /// deletion/forgetting/privacy/lifecycle markers.
    ProtectedCredentialOrPrivacy,
    /// Passive execution, task, team, device call/lease, delivery, outbound,
    /// outbox, command, approval, and usage evidence. Never execute or replay on
    /// the Rust replica.
    EvidenceOnly,
    /// Explicitly skipped with a verified reason (e.g. `schema_migrations`).
    ExplicitSkip,
    /// Reserved exclusively for `__nex_cdc_meta` and `__nex_cdc_events`.
    CdcInternal,
}

/// Non-ordinary classification tags used by forward consumers (`B1`/`B2`) to
/// route specialized pipelines without guessing from table names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpecialCategory {
    PiSession,
    DeviceState,
    TaskAndTeamReceipt,
    DeletionAndForgetMarker,
    RebuildableIndex,
    CredentialAndSecret,
    EncryptedPayload,
    AuthoritySplit,
}

/// Policy controlling whether the two exact CDC internal tables must be present,
/// optional (as a complete pair), or forbidden during schema auditing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CdcTablesPolicy {
    /// Both `__nex_cdc_meta` and `__nex_cdc_events` may be absent, or both must
    /// exist together with valid contract schemas.
    Optional,
    /// Both `__nex_cdc_meta` and `__nex_cdc_events` must exist and match the
    /// contract schemas.
    Required,
    /// Neither CDC internal table may exist.
    Forbidden,
}

/// Executable projection metadata derived directly from a real `import::Mapping`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TargetProjection {
    pub domain: &'static str,
    pub target: &'static str,
    pub authority: Authority,
    pub disposition: Disposition,
    pub keys: &'static [&'static str],
    pub source_columns: Vec<&'static str>,
    pub target_columns: Vec<&'static str>,
    pub ignored_columns: &'static [&'static str],
    pub default_columns: &'static [&'static str],
    pub encrypted_columns: Vec<&'static str>,
    pub sequence_source: Option<&'static str>,
    pub custom_filter: bool,
    pub filter_reason: &'static str,
    pub rebuildable: bool,
    pub renumbered: bool,
}

/// Catalog entry describing one physical SQLite source table in `core.db` or `runtime.db`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TableEntry {
    pub source: Source,
    pub table: &'static str,
    pub expected_kind: SourceTableKind,
    /// Whether Node CDC installs `__nex_cdc_{i,u,d}_<table>` triggers on this table.
    pub cdc_captured: bool,
    /// Ordered SQLite primary key columns, `&["rowid"]` for keyless tables, or `&[]`
    /// for FTS5 virtual/shadow tables.
    pub keys: &'static [&'static str],
    /// Expected physical SQLite columns reported by `PRAGMA table_xinfo`
    /// (excluding synthetic `rowid`). Empty only for FTS5 virtual/shadow tables
    /// and `schema_migrations` (verified via `legacy_migration_version`).
    pub expected_columns: Vec<&'static str>,
    /// Whether SQLite implicit `rowid` must be physically available (keyless table
    /// or `Column::legacy_seq()`).
    pub requires_rowid: bool,
    pub domains: Vec<&'static str>,
    pub strategy: MigrationStrategy,
    pub categories: Vec<SpecialCategory>,
    pub reason: &'static str,
    pub requires_vault_key: bool,
    pub do_not_execute: bool,
    pub forget_journal_guarded: bool,
    /// Additional or rebuilt PostgreSQL targets written outside ordinary `Mapping` copies.
    pub derived_targets: &'static [&'static str],
    pub projections: Vec<TargetProjection>,
}

/// Blocking schema audit finding category.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingKind {
    UnknownTable,
    RogueCdcTable,
    MissingTable,
    CdcTablePolicyViolation,
    TableTypeMismatch,
    MissingColumn,
    ExtraColumn,
    PrimaryKeyMismatch,
    RowidUnavailable,
    SchemaVersionMismatch,
    InvalidIdentifier,
}

/// Single blocking finding produced by read-only SQLite schema auditing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SchemaFinding {
    pub kind: FindingKind,
    /// Safe ASCII schema identifier or `"_"` when the raw SQLite name is invalid.
    pub table: String,
    /// Safe ASCII column identifier when applicable, or `"_"` when invalid.
    pub column: Option<String>,
    /// Known owning domain when available (including retired-table hints).
    pub domain: Option<&'static str>,
    /// Static diagnostic code (never contains SQL, paths, row values, or secrets).
    pub detail: &'static str,
}

/// Result of a read-only SQLite schema audit against the forward catalog.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SchemaAudit {
    pub source: Source,
    pub cdc_policy: CdcTablesPolicy,
    pub schema_version: Option<i64>,
    pub cdc_tables_present: Vec<&'static str>,
    pub checked_tables: usize,
    pub virtual_or_shadow_tables: usize,
    pub findings: Vec<SchemaFinding>,
}

impl SchemaAudit {
    pub fn is_ok(&self) -> bool {
        self.findings.is_empty()
    }

    pub fn has_finding(&self, kind: FindingKind) -> bool {
        self.findings.iter().any(|finding| finding.kind == kind)
    }

    pub fn findings_for<'a>(&'a self, table: &'a str) -> impl Iterator<Item = &'a SchemaFinding> {
        self.findings
            .iter()
            .filter(move |finding| finding.table == table)
    }
}

/// Leak-free domain error type for forward catalog construction and schema verification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CatalogError {
    InvalidCatalog(&'static str),
    IncompleteCatalog,
    Busy,
    SourceQuery,
    SchemaRejected(SchemaAudit),
}

impl fmt::Display for CatalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCatalog(code) => write!(f, "forward catalog invalid ({code})"),
            Self::IncompleteCatalog => f.write_str("forward catalog incomplete"),
            Self::Busy => f.write_str("forward catalog source database busy"),
            Self::SourceQuery => f.write_str("forward catalog source query failed"),
            Self::SchemaRejected(audit) => write!(
                f,
                "forward catalog rejected {} schema ({} findings)",
                audit.source.name(),
                audit.findings.len()
            ),
        }
    }
}

impl std::error::Error for CatalogError {}

impl From<rusqlite::Error> for CatalogError {
    fn from(err: rusqlite::Error) -> Self {
        match err.sqlite_error_code() {
            Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked) => {
                Self::Busy
            }
            _ => Self::SourceQuery,
        }
    }
}

/// Executable forward-migration catalog partitioned into `core.db` and `runtime.db`.
pub struct Catalog {
    core: Vec<TableEntry>,
    runtime: Vec<TableEntry>,
    core_index: BTreeMap<&'static str, usize>,
    runtime_index: BTreeMap<&'static str, usize>,
    core_mappings: BTreeMap<&'static str, Vec<Mapping>>,
    runtime_mappings: BTreeMap<&'static str, Vec<Mapping>>,
}

impl Catalog {
    /// Build and validate the production forward catalog directly from
    /// `import::catalog::DOMAINS` and `import::commands::mappings::Registry`.
    pub fn production() -> Result<Self, CatalogError> {
        let missing = import_mappings::missing_domains(import_catalog::DOMAINS);
        if !missing.is_empty() {
            return Err(CatalogError::IncompleteCatalog);
        }
        let registry = import_mappings::Registry::production()
            .map_err(|_| CatalogError::InvalidCatalog("registry_production_failed"))?;
        Self::from_registry(registry)
    }

    /// Build a catalog from a validated `import::commands::mappings::Registry`.
    pub(crate) fn from_registry(registry: import_mappings::Registry) -> Result<Self, CatalogError> {
        let (core, core_index, core_mappings) =
            build_source_entries(Source::Core, registry.preflight_core)?;
        let (runtime, runtime_index, runtime_mappings) =
            build_source_entries(Source::Runtime, registry.primary.companion)?;

        for table in core_index.keys() {
            if runtime_index.contains_key(table) {
                return Err(CatalogError::InvalidCatalog(
                    "duplicate_table_across_sources",
                ));
            }
        }
        if runtime.len() != 2
            || !runtime_index.contains_key("projections")
            || !runtime_index.contains_key("projection_entries")
        {
            return Err(CatalogError::InvalidCatalog("invalid_runtime_source_set"));
        }
        if !core_index.contains_key("schema_migrations") {
            return Err(CatalogError::InvalidCatalog("missing_schema_migrations"));
        }

        Ok(Self {
            core,
            runtime,
            core_index,
            runtime_index,
            core_mappings,
            runtime_mappings,
        })
    }

    /// All registered domain codes and names (`D01..D27`).
    pub fn domains(&self) -> &'static [(&'static str, &'static str)] {
        import_mappings::REQUIRED_DOMAINS
    }

    /// Ordered catalog entries for `Source::Core` (`core.db`) or `Source::Runtime` (`runtime.db`).
    pub fn entries(&self, source: Source) -> &[TableEntry] {
        match source {
            Source::Core => &self.core,
            Source::Runtime => &self.runtime,
        }
    }

    /// Iterator over all catalog entries across `core.db` and `runtime.db`.
    pub fn all_entries(&self) -> impl Iterator<Item = &TableEntry> {
        self.core.iter().chain(self.runtime.iter())
    }

    /// Look up a source table entry in the specified SQLite database.
    pub fn get(&self, source: Source, table: &str) -> Option<&TableEntry> {
        match source {
            Source::Core => self.core_index.get(table).map(|&i| &self.core[i]),
            Source::Runtime => self.runtime_index.get(table).map(|&i| &self.runtime[i]),
        }
    }

    /// Return the exact underlying `import::Mapping` projections for `(source, table)`.
    /// Empty if the table is not registered for `source`.
    pub fn mappings(&self, source: Source, table: &str) -> &[Mapping] {
        let map = match source {
            Source::Core => &self.core_mappings,
            Source::Runtime => &self.runtime_mappings,
        };
        map.get(table).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Source table names in `source` that Node CDC captures via triggers
    /// (`type = 'table'`, excluding `sqlite_*` and `__nex_cdc_*`).
    pub fn cdc_captured_tables(&self, source: Source) -> Vec<&'static str> {
        self.entries(source)
            .iter()
            .filter(|entry| entry.cdc_captured)
            .map(|entry| entry.table)
            .collect()
    }

    /// Filter entries in `source` by high-level migration strategy.
    pub fn entries_by_strategy(
        &self,
        source: Source,
        strategy: MigrationStrategy,
    ) -> Vec<&TableEntry> {
        self.entries(source)
            .iter()
            .filter(|entry| entry.strategy == strategy)
            .collect()
    }

    /// Filter entries in `source` by specialized category tag.
    pub fn entries_by_category(
        &self,
        source: Source,
        category: SpecialCategory,
    ) -> Vec<&TableEntry> {
        self.entries(source)
            .iter()
            .filter(|entry| entry.categories.contains(&category))
            .collect()
    }

    /// All entries (across both databases) owned by `domain` (e.g. `"D08"`).
    pub fn entries_by_domain(&self, domain: &str) -> Vec<&TableEntry> {
        self.all_entries()
            .filter(|entry| entry.domains.iter().any(|&d| d == domain))
            .collect()
    }

    /// Read-only scan of `PRAGMA main.table_list`, `PRAGMA table_xinfo`, and
    /// (for `Source::Core`) `schema_migrations` inside the caller's existing
    /// read-only connection/transaction. Never mutates PRAGMAs or transaction state.
    pub fn audit_connection(
        &self,
        db: &Connection,
        source: Source,
        cdc_policy: CdcTablesPolicy,
    ) -> Result<SchemaAudit, CatalogError> {
        let mut audit = SchemaAudit {
            source,
            cdc_policy,
            schema_version: None,
            cdc_tables_present: Vec::new(),
            checked_tables: 0,
            virtual_or_shadow_tables: 0,
            findings: Vec::new(),
        };

        let mut stmt = db.prepare(
            "SELECT name, type, wr FROM pragma_table_list
             WHERE schema='main' AND type<>'view' AND name NOT GLOB 'sqlite_*'
             ORDER BY name",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, bool>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut cdc_found: BTreeMap<&'static str, (String, bool)> = BTreeMap::new();
        let mut business_found: BTreeMap<String, (String, bool)> = BTreeMap::new();

        for (name, table_type, without_rowid) in rows {
            if let Some(spec) = cdc_internal_spec(&name) {
                cdc_found.insert(spec.table, (table_type, without_rowid));
            } else if has_cdc_prefix(&name) {
                if import::ident(&name).is_err() {
                    audit.findings.push(SchemaFinding {
                        kind: FindingKind::InvalidIdentifier,
                        table: "_".to_owned(),
                        column: None,
                        domain: None,
                        detail: "invalid_cdc_prefixed_table_identifier",
                    });
                }
                audit.findings.push(SchemaFinding {
                    kind: FindingKind::RogueCdcTable,
                    table: sanitize_ident(&name),
                    column: None,
                    domain: None,
                    detail: "unknown_table_with_cdc_prefix",
                });
            } else {
                business_found.insert(name, (table_type, without_rowid));
            }
        }

        // Record present CDC tables in canonical order and enforce CdcTablesPolicy.
        for &cdc_name in CDC_INTERNAL_TABLES {
            if cdc_found.contains_key(cdc_name) {
                audit.cdc_tables_present.push(cdc_name);
            }
        }
        match cdc_policy {
            CdcTablesPolicy::Forbidden => {
                for &cdc_name in &audit.cdc_tables_present {
                    audit.findings.push(SchemaFinding {
                        kind: FindingKind::CdcTablePolicyViolation,
                        table: cdc_name.to_owned(),
                        column: None,
                        domain: None,
                        detail: "cdc_table_forbidden_by_policy",
                    });
                }
            }
            CdcTablesPolicy::Required => {
                for &cdc_name in CDC_INTERNAL_TABLES {
                    if !cdc_found.contains_key(cdc_name) {
                        audit.findings.push(SchemaFinding {
                            kind: FindingKind::CdcTablePolicyViolation,
                            table: cdc_name.to_owned(),
                            column: None,
                            domain: None,
                            detail: "required_cdc_table_missing",
                        });
                    }
                }
            }
            CdcTablesPolicy::Optional => {
                if cdc_found.len() == 1 {
                    for &cdc_name in CDC_INTERNAL_TABLES {
                        if !cdc_found.contains_key(cdc_name) {
                            audit.findings.push(SchemaFinding {
                                kind: FindingKind::CdcTablePolicyViolation,
                                table: cdc_name.to_owned(),
                                column: None,
                                domain: None,
                                detail: "incomplete_cdc_table_pair",
                            });
                        }
                    }
                }
            }
        }

        // Whenever either contract CDC table is present, validate its type, columns, and PK.
        for &cdc_name in CDC_INTERNAL_TABLES {
            if let Some((table_type, without_rowid)) = cdc_found.get(cdc_name) {
                let spec = cdc_internal_spec(cdc_name)
                    .ok_or(CatalogError::InvalidCatalog("cdc_spec_missing"))?;
                if table_type != "table" {
                    audit.findings.push(SchemaFinding {
                        kind: FindingKind::TableTypeMismatch,
                        table: cdc_name.to_owned(),
                        column: None,
                        domain: None,
                        detail: "cdc_table_must_be_regular_table",
                    });
                    continue;
                }
                audit_table_columns_and_keys(
                    db,
                    spec.table,
                    None,
                    spec.columns,
                    spec.keys,
                    false,
                    *without_rowid,
                    &mut audit.findings,
                )?;
            }
        }

        // Report every unknown business / virtual / shadow table not registered for `source`.
        for name in business_found.keys() {
            if self.get(source, name).is_none() {
                if import::ident(name).is_err() {
                    audit.findings.push(SchemaFinding {
                        kind: FindingKind::InvalidIdentifier,
                        table: "_".to_owned(),
                        column: None,
                        domain: None,
                        detail: "invalid_unknown_table_identifier",
                    });
                }
                audit.findings.push(SchemaFinding {
                    kind: FindingKind::UnknownTable,
                    table: sanitize_ident(name),
                    column: None,
                    domain: import::history_owner(name),
                    detail: "unregistered_source_table",
                });
            }
        }

        // Verify every cataloged table for `source` exists with matching type, columns, and PK.
        for entry in self.entries(source) {
            let primary_domain = entry.domains.first().copied();
            let Some((table_type, without_rowid)) = business_found.get(entry.table) else {
                audit.findings.push(SchemaFinding {
                    kind: FindingKind::MissingTable,
                    table: entry.table.to_owned(),
                    column: None,
                    domain: primary_domain,
                    detail: "catalog_table_missing",
                });
                continue;
            };
            if table_type != entry.expected_kind.sqlite_type() {
                audit.findings.push(SchemaFinding {
                    kind: FindingKind::TableTypeMismatch,
                    table: entry.table.to_owned(),
                    column: None,
                    domain: primary_domain,
                    detail: match entry.expected_kind {
                        SourceTableKind::Table | SourceTableKind::CdcInternal => {
                            "expected_regular_table"
                        }
                        SourceTableKind::Virtual => "expected_virtual_table",
                        SourceTableKind::Shadow => "expected_shadow_table",
                    },
                });
                continue;
            }
            audit.checked_tables += 1;
            if matches!(
                entry.expected_kind,
                SourceTableKind::Virtual | SourceTableKind::Shadow
            ) {
                audit.virtual_or_shadow_tables += 1;
                continue;
            }
            if entry.table == "schema_migrations" {
                match import::legacy_migration_version(db) {
                    Ok(version) => audit.schema_version = Some(version),
                    Err(_) => audit.findings.push(SchemaFinding {
                        kind: FindingKind::SchemaVersionMismatch,
                        table: "schema_migrations".to_owned(),
                        column: Some("version".to_owned()),
                        domain: primary_domain,
                        detail: "legacy_schema_version_unsupported",
                    }),
                }
                continue;
            }
            audit_table_columns_and_keys(
                db,
                entry.table,
                primary_domain,
                &entry.expected_columns,
                entry.keys,
                entry.requires_rowid,
                *without_rowid,
                &mut audit.findings,
            )?;
        }

        Ok(audit)
    }

    // A child must still pass the root tombstone lookup before and after capture.
    pub(super) fn verify_live_core(
        &self,
        db: &Connection,
        child: bool,
    ) -> Result<(), CatalogError> {
        let audit = self.audit_connection(db, Source::Core, CdcTablesPolicy::Required)?;
        if audit.is_ok()
            || (child
                && audit.findings.iter().all(|f| {
                    f.kind == FindingKind::MissingTable && super::host_tables::host_only(&f.table)
                }))
        {
            Ok(())
        } else {
            Err(CatalogError::SchemaRejected(audit))
        }
    }

    /// Blocking schema verification wrapper over [`Self::audit_connection`].
    /// Returns `Err(CatalogError::SchemaRejected(audit))` if ANY finding exists.
    pub fn verify_connection(
        &self,
        db: &Connection,
        source: Source,
        cdc_policy: CdcTablesPolicy,
    ) -> Result<SchemaAudit, CatalogError> {
        let audit = self.audit_connection(db, source, cdc_policy)?;
        if audit.is_ok() {
            Ok(audit)
        } else {
            Err(CatalogError::SchemaRejected(audit))
        }
    }

    /// Read-only schema audit of a single table inside the caller's connection.
    /// Rejects unknown tables, rogue `__nex_cdc_*` tables, wrong table types,
    /// column mismatches, PK order drift, unavailable `rowid`, and invalid
    /// `schema_migrations` version.
    pub fn audit_table(
        &self,
        db: &Connection,
        source: Source,
        table: &str,
    ) -> Result<SchemaAudit, CatalogError> {
        let mut audit = SchemaAudit {
            source,
            cdc_policy: CdcTablesPolicy::Optional,
            schema_version: None,
            cdc_tables_present: Vec::new(),
            checked_tables: 0,
            virtual_or_shadow_tables: 0,
            findings: Vec::new(),
        };

        if let Some(spec) = cdc_internal_spec(table) {
            let meta: Option<(String, bool)> = db
                .query_row(
                    "SELECT type, wr FROM pragma_table_list
                     WHERE schema='main' AND name=?1 AND type<>'view'",
                    [spec.table],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let Some((table_type, without_rowid)) = meta else {
                audit.findings.push(SchemaFinding {
                    kind: FindingKind::MissingTable,
                    table: spec.table.to_owned(),
                    column: None,
                    domain: None,
                    detail: "cdc_table_missing",
                });
                return Ok(audit);
            };
            audit.cdc_tables_present.push(spec.table);
            if table_type != "table" {
                audit.findings.push(SchemaFinding {
                    kind: FindingKind::TableTypeMismatch,
                    table: spec.table.to_owned(),
                    column: None,
                    domain: None,
                    detail: "cdc_table_must_be_regular_table",
                });
                return Ok(audit);
            }
            audit.checked_tables = 1;
            audit_table_columns_and_keys(
                db,
                spec.table,
                None,
                spec.columns,
                spec.keys,
                false,
                without_rowid,
                &mut audit.findings,
            )?;
            return Ok(audit);
        }

        if has_cdc_prefix(table) {
            if import::ident(table).is_err() {
                audit.findings.push(SchemaFinding {
                    kind: FindingKind::InvalidIdentifier,
                    table: "_".to_owned(),
                    column: None,
                    domain: None,
                    detail: "invalid_cdc_prefixed_table_identifier",
                });
            }
            audit.findings.push(SchemaFinding {
                kind: FindingKind::RogueCdcTable,
                table: sanitize_ident(table),
                column: None,
                domain: None,
                detail: "unknown_table_with_cdc_prefix",
            });
            return Ok(audit);
        }

        let Some(entry) = self.get(source, table) else {
            if import::ident(table).is_err() {
                audit.findings.push(SchemaFinding {
                    kind: FindingKind::InvalidIdentifier,
                    table: "_".to_owned(),
                    column: None,
                    domain: None,
                    detail: "invalid_unknown_table_identifier",
                });
            }
            audit.findings.push(SchemaFinding {
                kind: FindingKind::UnknownTable,
                table: sanitize_ident(table),
                column: None,
                domain: import::history_owner(table),
                detail: "unregistered_source_table",
            });
            return Ok(audit);
        };

        let primary_domain = entry.domains.first().copied();
        let meta: Option<(String, bool)> = db
            .query_row(
                "SELECT type, wr FROM pragma_table_list
                 WHERE schema='main' AND name=?1 AND type<>'view'",
                [entry.table],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((table_type, without_rowid)) = meta else {
            audit.findings.push(SchemaFinding {
                kind: FindingKind::MissingTable,
                table: entry.table.to_owned(),
                column: None,
                domain: primary_domain,
                detail: "catalog_table_missing",
            });
            return Ok(audit);
        };

        if table_type != entry.expected_kind.sqlite_type() {
            audit.findings.push(SchemaFinding {
                kind: FindingKind::TableTypeMismatch,
                table: entry.table.to_owned(),
                column: None,
                domain: primary_domain,
                detail: match entry.expected_kind {
                    SourceTableKind::Table | SourceTableKind::CdcInternal => {
                        "expected_regular_table"
                    }
                    SourceTableKind::Virtual => "expected_virtual_table",
                    SourceTableKind::Shadow => "expected_shadow_table",
                },
            });
            return Ok(audit);
        }

        audit.checked_tables = 1;
        if matches!(
            entry.expected_kind,
            SourceTableKind::Virtual | SourceTableKind::Shadow
        ) {
            audit.virtual_or_shadow_tables = 1;
            return Ok(audit);
        }

        if entry.table == "schema_migrations" {
            match import::legacy_migration_version(db) {
                Ok(version) => audit.schema_version = Some(version),
                Err(_) => audit.findings.push(SchemaFinding {
                    kind: FindingKind::SchemaVersionMismatch,
                    table: "schema_migrations".to_owned(),
                    column: Some("version".to_owned()),
                    domain: primary_domain,
                    detail: "legacy_schema_version_unsupported",
                }),
            }
            return Ok(audit);
        }

        audit_table_columns_and_keys(
            db,
            entry.table,
            primary_domain,
            &entry.expected_columns,
            entry.keys,
            entry.requires_rowid,
            without_rowid,
            &mut audit.findings,
        )?;
        Ok(audit)
    }

    /// Blocking single-table verification wrapper over [`Self::audit_table`].
    pub fn verify_table(
        &self,
        db: &Connection,
        source: Source,
        table: &str,
    ) -> Result<SchemaAudit, CatalogError> {
        let audit = self.audit_table(db, source, table)?;
        if audit.is_ok() {
            Ok(audit)
        } else {
            Err(CatalogError::SchemaRejected(audit))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn audit_table_columns_and_keys(
    db: &Connection,
    table: &'static str,
    domain: Option<&'static str>,
    expected_columns: &[&'static str],
    expected_keys: &[&'static str],
    requires_rowid: bool,
    without_rowid: bool,
    findings: &mut Vec<SchemaFinding>,
) -> Result<(), CatalogError> {
    let mut stmt = db.prepare("SELECT name, pk FROM pragma_table_xinfo(?1) ORDER BY pk, cid")?;
    let columns = stmt
        .query_map([table], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut actual_cols = BTreeSet::new();
    let mut actual_keys = Vec::new();
    for (col_name, pk) in columns {
        if import::ident(&col_name).is_err() {
            findings.push(SchemaFinding {
                kind: FindingKind::InvalidIdentifier,
                table: table.to_owned(),
                column: Some("_".to_owned()),
                domain,
                detail: "invalid_column_identifier",
            });
        }
        if pk > 0 {
            actual_keys.push(col_name.clone());
        }
        actual_cols.insert(col_name);
    }

    if requires_rowid
        && (without_rowid || actual_cols.iter().any(|c| c.eq_ignore_ascii_case("rowid")))
    {
        findings.push(SchemaFinding {
            kind: FindingKind::RowidUnavailable,
            table: table.to_owned(),
            column: Some("rowid".to_owned()),
            domain,
            detail: if without_rowid {
                "table_is_without_rowid"
            } else {
                "physical_column_shadows_rowid"
            },
        });
    }

    for &expected in expected_columns {
        if !actual_cols.contains(expected) {
            findings.push(SchemaFinding {
                kind: FindingKind::MissingColumn,
                table: table.to_owned(),
                column: Some(expected.to_owned()),
                domain,
                detail: "expected_source_column_missing",
            });
        }
    }

    for actual in &actual_cols {
        if !expected_columns.iter().any(|&col| col == actual.as_str()) {
            findings.push(SchemaFinding {
                kind: FindingKind::ExtraColumn,
                table: table.to_owned(),
                column: Some(sanitize_ident(actual)),
                domain,
                detail: "unmapped_source_column_present",
            });
        }
    }

    let keys_match = if expected_keys == ["rowid"] {
        actual_keys.is_empty()
    } else {
        actual_keys.len() == expected_keys.len()
            && actual_keys
                .iter()
                .zip(expected_keys)
                .all(|(actual, expected)| actual == expected)
    };
    if !keys_match {
        findings.push(SchemaFinding {
            kind: FindingKind::PrimaryKeyMismatch,
            table: table.to_owned(),
            column: None,
            domain,
            detail: "source_primary_key_order_mismatch",
        });
    }

    Ok(())
}

fn sanitize_ident(name: &str) -> String {
    if import::ident(name).is_ok() {
        name.to_owned()
    } else {
        "_".to_owned()
    }
}

type BuiltSource = (
    Vec<TableEntry>,
    BTreeMap<&'static str, usize>,
    BTreeMap<&'static str, Vec<Mapping>>,
);

fn build_source_entries(source: Source, maps: Vec<Mapping>) -> Result<BuiltSource, CatalogError> {
    let mut grouped: BTreeMap<&'static str, Vec<Mapping>> = BTreeMap::new();
    for mapping in maps {
        if import::ident(mapping.source).is_err() {
            return Err(CatalogError::InvalidCatalog("invalid_source_table_ident"));
        }
        if mapping.source.starts_with("sqlite_")
            || is_cdc_internal_table(mapping.source)
            || has_cdc_prefix(mapping.source)
        {
            return Err(CatalogError::InvalidCatalog("reserved_source_table_name"));
        }
        grouped.entry(mapping.source).or_default().push(mapping);
    }

    let mut entries = Vec::with_capacity(grouped.len());
    let mut index = BTreeMap::new();
    for (&table, group) in &grouped {
        let entry = build_table_entry(source, table, group)?;
        index.insert(table, entries.len());
        entries.push(entry);
    }
    Ok((entries, index, grouped))
}

fn build_table_entry(
    source: Source,
    table: &'static str,
    group: &[Mapping],
) -> Result<TableEntry, CatalogError> {
    if group.is_empty() {
        return Err(CatalogError::InvalidCatalog("empty_mapping_group"));
    }

    let mut domains = Vec::new();
    let mut projections = Vec::with_capacity(group.len());
    let mut has_control = false;
    let mut has_app = false;
    let mut has_encrypted = false;
    let mut has_rebuildable = false;

    for m in group {
        let domain = m
            .domain
            .filter(|d| {
                import_mappings::REQUIRED_DOMAINS
                    .iter()
                    .any(|(code, _)| code == d)
            })
            .ok_or(CatalogError::InvalidCatalog("invalid_mapping_domain"))?;
        if !domains.contains(&domain) {
            domains.push(domain);
        }

        if group.len() > 1 && m.disposition != Disposition::Split {
            return Err(CatalogError::InvalidCatalog("multi_projection_not_split"));
        }

        let authority = if m.omitted() {
            if !m.target.is_empty() || !m.columns.is_empty() || !m.keys.is_empty() {
                return Err(CatalogError::InvalidCatalog("omitted_mapping_not_empty"));
            }
            Authority::None
        } else {
            m.table()
                .map_err(|_| CatalogError::InvalidCatalog("invalid_target_table"))?;
            if m.target.starts_with("control.") {
                has_control = true;
                Authority::Control
            } else {
                has_app = true;
                Authority::App
            }
        };

        let mut source_columns = Vec::new();
        let mut target_columns = Vec::new();
        let mut encrypted_columns = Vec::new();
        let mut seen_targets = BTreeSet::new();

        for c in m.columns {
            if import::ident(c.target).is_err() || !seen_targets.insert(c.target) {
                return Err(CatalogError::InvalidCatalog("invalid_target_column"));
            }
            target_columns.push(c.target);
            if c.derive.is_none() {
                if import::ident(c.source).is_err() {
                    return Err(CatalogError::InvalidCatalog("invalid_source_column"));
                }
                source_columns.push(c.source);
            }
            if c.kind.encrypted() {
                has_encrypted = true;
                encrypted_columns.push(if c.source.is_empty() {
                    c.target
                } else {
                    c.source
                });
            }
        }
        for &default_col in m.defaults {
            if import::ident(default_col).is_err() || !seen_targets.insert(default_col) {
                return Err(CatalogError::InvalidCatalog("invalid_default_column"));
            }
        }
        for &ignored_col in m.ignored {
            if import::ident(ignored_col).is_err() {
                return Err(CatalogError::InvalidCatalog("invalid_ignored_column"));
            }
        }
        if m.rebuildable.is_some() {
            has_rebuildable = true;
        }

        projections.push(TargetProjection {
            domain,
            target: m.target,
            authority,
            disposition: m.disposition,
            keys: m.keys,
            source_columns,
            target_columns,
            ignored_columns: m.ignored,
            default_columns: m.defaults,
            encrypted_columns,
            sequence_source: m.sequence_source(),
            custom_filter: m.custom_filter(),
            filter_reason: import_catalog::reason(m),
            rebuildable: m.rebuildable.is_some(),
            renumbered: m.renumbered,
        });
    }

    let all_omitted = group.iter().all(Mapping::omitted);
    if !all_omitted && group.iter().any(Mapping::omitted) {
        return Err(CatalogError::InvalidCatalog("mixed_omitted_and_mapped"));
    }

    let (expected_kind, cdc_captured, keys, expected_columns, requires_rowid, omitted_reason) =
        if all_omitted {
            if group.len() != 1 {
                return Err(CatalogError::InvalidCatalog("duplicate_omitted_mapping"));
            }
            match group[0].disposition {
                Disposition::Skip => {
                    if table != "schema_migrations" {
                        return Err(CatalogError::InvalidCatalog("unexpected_skip_table"));
                    }
                    (
                        SourceTableKind::Table,
                        true,
                        &["version"][..],
                        Vec::new(),
                        false,
                        Some("legacy_schema_migrations_ledger_verified_then_skipped"),
                    )
                }
                Disposition::Rebuild => {
                    if let Some(fixed) = fixed_rebuild_schema(table) {
                        (
                            SourceTableKind::Table,
                            true,
                            fixed.keys,
                            fixed.columns.to_vec(),
                            false,
                            Some(fixed.reason),
                        )
                    } else if let Some(kind) = fts5_table_kind(table) {
                        (
                            kind,
                            false,
                            &[][..],
                            Vec::new(),
                            false,
                            Some(match kind {
                                SourceTableKind::Virtual => {
                                    "fts5_virtual_search_index_rebuilt_on_target"
                                }
                                SourceTableKind::Shadow => {
                                    "fts5_shadow_search_index_rebuilt_on_target"
                                }
                                SourceTableKind::Table | SourceTableKind::CdcInternal => {
                                    "rebuildable_index"
                                }
                            }),
                        )
                    } else {
                        return Err(CatalogError::InvalidCatalog("unclassified_rebuild_table"));
                    }
                }
                _ => return Err(CatalogError::InvalidCatalog("invalid_omitted_disposition")),
            }
        } else {
            let keys = group[0].keys;
            if keys.is_empty() {
                return Err(CatalogError::InvalidCatalog("missing_mapping_keys"));
            }
            for &key in keys {
                if import::ident(key).is_err() {
                    return Err(CatalogError::InvalidCatalog("invalid_key_ident"));
                }
            }
            let mut canonical_cols: Option<BTreeSet<&'static str>> = None;
            let mut requires_rowid = false;

            for m in group {
                if m.keys != keys {
                    return Err(CatalogError::InvalidCatalog(
                        "split_projection_key_mismatch",
                    ));
                }
                let inputs = import::mapping_inputs(m);
                let mut seen_inputs = BTreeSet::new();
                for &col in &inputs {
                    if import::ident(col).is_err() || !seen_inputs.insert(col) {
                        return Err(CatalogError::InvalidCatalog("duplicate_input_column"));
                    }
                }
                for &key in m.keys {
                    if !seen_inputs.contains(key) {
                        return Err(CatalogError::InvalidCatalog("key_not_in_inputs"));
                    }
                }
                let uses_rowid =
                    m.keys == ["rowid"] || inputs.iter().any(|c| c.eq_ignore_ascii_case("rowid"));
                requires_rowid |= uses_rowid;

                let physical: BTreeSet<&'static str> = inputs
                    .into_iter()
                    .filter(|c| !(uses_rowid && c.eq_ignore_ascii_case("rowid")))
                    .collect();
                match &canonical_cols {
                    None => canonical_cols = Some(physical),
                    Some(prev) if prev == &physical => {}
                    Some(_) => {
                        return Err(CatalogError::InvalidCatalog(
                            "split_projection_columns_mismatch",
                        ));
                    }
                }
            }

            let expected_columns = canonical_cols
                .ok_or(CatalogError::InvalidCatalog("missing_expected_columns"))?
                .into_iter()
                .collect();
            (
                SourceTableKind::Table,
                true,
                keys,
                expected_columns,
                requires_rowid,
                None,
            )
        };

    let pi_session = is_pi_session_table(table);
    let device_state = is_device_table(table);
    let deletion_or_forget = is_deletion_or_forget_marker(table);
    let credential_or_auth = is_credential_or_auth_table(table);
    let evidence_only = is_evidence_only_table(table);
    let rebuildable_index = has_rebuildable || fts5_table_kind(table).is_some();
    let authority_split = has_control && has_app;

    let mut categories = Vec::new();
    if pi_session {
        categories.push(SpecialCategory::PiSession);
    }
    if device_state {
        categories.push(SpecialCategory::DeviceState);
    }
    if evidence_only {
        categories.push(SpecialCategory::TaskAndTeamReceipt);
    }
    if deletion_or_forget {
        categories.push(SpecialCategory::DeletionAndForgetMarker);
    }
    if rebuildable_index {
        categories.push(SpecialCategory::RebuildableIndex);
    }
    if credential_or_auth {
        categories.push(SpecialCategory::CredentialAndSecret);
    }
    if has_encrypted {
        categories.push(SpecialCategory::EncryptedPayload);
    }
    if authority_split {
        categories.push(SpecialCategory::AuthoritySplit);
    }

    let (strategy, reason) = if all_omitted && group[0].disposition == Disposition::Skip {
        (
            MigrationStrategy::ExplicitSkip,
            omitted_reason.unwrap_or("explicit_skip"),
        )
    } else if all_omitted || pi_session || has_rebuildable {
        (
            MigrationStrategy::DerivedRebuild,
            omitted_reason.unwrap_or(if pi_session {
                "pi_session_anchor_copy_and_rebuild_via_import_sessions"
            } else {
                "rebuildable_vector_or_chunk_index"
            }),
        )
    } else if evidence_only {
        (
            MigrationStrategy::EvidenceOnly,
            "passive_execution_receipt_or_audit_evidence_do_not_execute",
        )
    } else if deletion_or_forget
        || credential_or_auth
        || has_encrypted
        || table == "user_preferences"
    {
        (
            MigrationStrategy::ProtectedCredentialOrPrivacy,
            if deletion_or_forget {
                "deletion_forget_or_lifecycle_marker_preserve_privacy_invariants"
            } else if credential_or_auth {
                "protected_credential_auth_or_secret_material"
            } else if table == "user_preferences" {
                "user_preferences_contains_encrypted_memory_reminder_interests"
            } else {
                "encrypted_payload_requires_vault_key_verification"
            },
        )
    } else {
        (
            MigrationStrategy::DirectMap,
            if device_state {
                "device_inventory_direct_map_read_only_on_replica"
            } else if authority_split {
                "direct_split_projection_across_control_and_app"
            } else if group.len() > 1 {
                "direct_split_projection"
            } else {
                "direct_table_projection"
            },
        )
    };

    let derived_targets = if let Some(fixed) = fixed_rebuild_schema(table) {
        fixed.derived_targets
    } else {
        match table {
            "runtime_sessions" => SESSION_DERIVED_TARGETS,
            "approvals" => APPROVAL_DERIVED_TARGETS,
            "user_sessions" => CONTROL_STOCK_TARGETS,
            "stock_finance_sessions" => APP_STOCK_TARGETS,
            _ => &[],
        }
    };

    let requires_vault_key =
        has_encrypted || matches!(table, "memory_forget_rules" | "user_preferences");
    let do_not_execute = evidence_only
        || matches!(
            table,
            "runtime_sessions"
                | "bot_lifecycle_operations"
                | "bot_lifecycle_objects"
                | "message_deletion_jobs"
                | "group_projection_cleanup"
                | "pending_attachment_deletions"
                | "memory_forget_rules"
                | "memory_privacy_maintenance"
                | "user_sessions"
                | "client_sessions"
                | "client_invites"
                | "login_transactions"
        );
    let forget_journal_guarded = matches!(
        table,
        "memory_forget_rules"
            | "memory_forgotten_tasks"
            | "memory_privacy_maintenance"
            | "agent_messages"
            | "runtime_sessions"
            | "projections"
            | "projection_entries"
            | "context_checkpoints"
            | "conversation_handovers"
            | "message_deletion_jobs"
            | "group_projection_cleanup"
    );

    Ok(TableEntry {
        source,
        table,
        expected_kind,
        cdc_captured,
        keys,
        expected_columns,
        requires_rowid,
        domains,
        strategy,
        categories,
        reason,
        requires_vault_key,
        do_not_execute,
        forget_journal_guarded,
        derived_targets,
        projections,
    })
}

const PI_SESSION_TABLES: &[&str] = &[
    "runtime_sessions",
    "context_checkpoints",
    "conversation_handovers",
    "projections",
    "projection_entries",
];

const DEVICE_TABLES: &[&str] = &[
    "apns_devices",
    "devices",
    "device_credentials",
    "device_enrollments",
    "device_local_grants",
    "device_grants",
    "device_calls",
    "device_resource_leases",
];

const DELETION_AND_FORGET_TABLES: &[&str] = &[
    "deleted_subjects",
    "identity_revocations",
    "bot_lifecycle_operations",
    "bot_lifecycle_objects",
    "bot_lifecycle_revisions",
    "message_deletion_jobs",
    "group_projection_cleanup",
    "pending_attachment_deletions",
    "memory_forget_rules",
    "memory_forgotten_tasks",
    "memory_privacy_maintenance",
];

const CREDENTIAL_AND_AUTH_TABLES: &[&str] = &[
    "secrets",
    "user_sessions",
    "client_sessions",
    "client_invites",
    "login_transactions",
    "identity_provider",
    "external_identities",
    "apns_devices",
    "device_credentials",
    "device_enrollments",
    "device_grants",
    "device_local_grants",
    "model_connections",
    "vault_items",
    "personal_feishu_apps",
    "feishu_account_codes",
    "personal_wecom_apps",
    "external_bot_pairing_codes",
    "cli_agent_accounts",
];

const EVIDENCE_ONLY_TABLES: &[&str] = &[
    // D04 devices: calls and leases are passive execution evidence only.
    "device_calls",
    "device_resource_leases",
    // D07 conversations: cross-agent and forward receipts.
    "a2a_messages",
    "agent_input_receipts",
    "message_forward_receipts",
    // D08 runtime: tasks, tool calls, deliveries, outbox, command receipts, audits.
    "audit_records",
    "call_reconciliations",
    "command_receipts",
    "compaction_failures",
    "maintenance_runs",
    "model_invocations",
    "outbox_events",
    "retired_call_keys",
    "runtime_deliveries",
    "runtime_input_deliveries",
    "task_runs",
    "tasks",
    "tool_calls",
    // D09 approvals: approval cards/logs/usage (never auto-resume).
    "approvals",
    "auto_approval_log",
    "auto_approval_usage",
    // D10 todos: run dedup and tool receipts.
    "todo_runs",
    "todo_tool_receipts",
    // D11 routines: scheduled occurrences, attempts, and tool receipts.
    "routine_occurrences",
    "routine_occurrence_attempts",
    "routine_tool_receipts",
    // D12 jobs: tool receipts.
    "job_tool_receipts",
    // D13 groups: deliveries, operation receipts, and dispatch waits.
    "group_deliveries",
    "group_receipts",
    "group_dispatch_waits",
    // D14 attachments: in-flight uploads.
    "pending_attachment_uploads",
    // D15 models: usage ledger.
    "assistant_usage",
    // D16 vault: requests, events, and wakeups.
    "vault_requests",
    "vault_events",
    "vault_wakeups",
    // D17 connectors: deliveries.
    "personal_connector_deliveries",
    // D18 shared Feishu: router inbox.
    "feishu_router_inbox",
    // D19 personal Feishu: outbound, receipts, delivery parts, waits, actions, decisions.
    "personal_feishu_outbound",
    "feishu_subscription_receipts",
    "feishu_delivery_parts",
    "feishu_delivery_reconciliations",
    "feishu_reply_waiting",
    "feishu_task_actions",
    "feishu_jev_decisions",
    // D20 WeCom: outbound deliveries.
    "personal_wecom_outbound",
    // D22 external bots: active/closed delegations.
    "external_bot_delegations",
    // D23 teams: runs, workers, tasks, dispatches, mail, receipts, reviews.
    "cli_team_runs",
    "cli_team_workers",
    "cli_team_tasks",
    "cli_team_dispatches",
    "cli_team_mail",
    "cli_team_call_receipts",
    "cli_team_reviews",
    "bot_cli_dispatches",
    // D25 CLI sessions: ops, requests, supervision actions, outbox, queue, usage.
    "cli_agent_ops",
    "cli_agent_requests",
    "cli_agent_supervision_actions",
    "cli_agent_outbox",
    "cli_agent_queue_state",
    "cli_agent_send_requests",
    "cli_agent_abandoned_starts",
    "cli_agent_pastes",
    "cli_next_step_usage",
    // D27 memory: write/core receipts, migrations, imports, step/use ledgers.
    "core_memory_receipts",
    "memory_write_receipts",
    "assistant_memory_migrations",
    "assistant_memory_imports",
    "assistant_memory_steps",
    "assistant_memory_uses",
];

fn is_pi_session_table(table: &str) -> bool {
    PI_SESSION_TABLES.iter().any(|&name| name == table)
}

fn is_device_table(table: &str) -> bool {
    DEVICE_TABLES.iter().any(|&name| name == table)
}

fn is_deletion_or_forget_marker(table: &str) -> bool {
    DELETION_AND_FORGET_TABLES.iter().any(|&name| name == table)
}

fn is_credential_or_auth_table(table: &str) -> bool {
    CREDENTIAL_AND_AUTH_TABLES.iter().any(|&name| name == table)
}

fn is_evidence_only_table(table: &str) -> bool {
    EVIDENCE_ONLY_TABLES.iter().any(|&name| name == table)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_cdc_tables(db: &Connection) {
        db.execute_batch(
            "CREATE TABLE __nex_cdc_meta(
                id INTEGER PRIMARY KEY CHECK(id=1),
                version INTEGER NOT NULL,
                source TEXT NOT NULL,
                workspace_key TEXT NOT NULL,
                generation TEXT NOT NULL,
                schema_version INTEGER NOT NULL,
                head INTEGER NOT NULL,
                floor INTEGER NOT NULL,
                max_events INTEGER NOT NULL,
                state TEXT NOT NULL
            ) STRICT;
            CREATE TABLE __nex_cdc_events(
                seq INTEGER PRIMARY KEY,
                table_name TEXT NOT NULL,
                op TEXT NOT NULL,
                old_rowid INTEGER,
                new_rowid INTEGER,
                at_ms INTEGER NOT NULL
            ) STRICT;",
        )
        .unwrap();
    }

    fn create_runtime_tables(db: &Connection) {
        db.execute_batch(
            "CREATE TABLE projections(id TEXT PRIMARY KEY, entries TEXT NOT NULL) STRICT;
             CREATE TABLE projection_entries(
                runtime_id TEXT NOT NULL,
                seq INTEGER NOT NULL,
                entry_id TEXT NOT NULL,
                json TEXT NOT NULL,
                PRIMARY KEY(runtime_id, seq)
             ) STRICT;",
        )
        .unwrap();
    }

    #[test]
    fn production_catalog_covers_all_domains_and_semantic_lists_without_drift() {
        let catalog = Catalog::production().expect("production catalog must build");

        // All 27 domains registered; D05 (dictation) has no SQLite tables.
        assert_eq!(catalog.domains().len(), 27);
        for &(code, _) in catalog.domains() {
            let entries = catalog.entries_by_domain(code);
            if code == "D05" {
                assert!(entries.is_empty(), "D05 should have no SQLite tables");
            } else {
                assert!(
                    !entries.is_empty(),
                    "domain {code} must have catalog entries"
                );
            }
        }

        // Exact core/runtime split.
        assert_eq!(catalog.entries(Source::Runtime).len(), 2);
        assert!(catalog.get(Source::Runtime, "projections").is_some());
        assert!(catalog.get(Source::Runtime, "projection_entries").is_some());
        assert!(catalog.get(Source::Core, "projections").is_none());
        assert!(catalog.get(Source::Core, "schema_migrations").is_some());

        // SESSION_DERIVED_TARGETS and APPROVAL_DERIVED_TARGETS stay locked to import::commands::mappings.
        let expected_session_targets: Vec<String> = import_mappings::SESSION_TARGETS
            .iter()
            .map(|t| format!("app.{t}"))
            .collect();
        let actual_session_targets: Vec<String> = SESSION_DERIVED_TARGETS
            .iter()
            .map(|&t| t.to_owned())
            .collect();
        assert_eq!(actual_session_targets, expected_session_targets);
        let expected_approval_target = format!("app.{}", import_mappings::APPROVAL_PROOF_TABLE);
        assert_eq!(
            APPROVAL_DERIVED_TARGETS,
            [expected_approval_target.as_str()].as_slice()
        );

        // Every semantic classification entry must refer to an actual catalog table.
        let all_tables: BTreeSet<&'static str> =
            catalog.all_entries().map(|entry| entry.table).collect();
        for list in [
            PI_SESSION_TABLES,
            DEVICE_TABLES,
            DELETION_AND_FORGET_TABLES,
            CREDENTIAL_AND_AUTH_TABLES,
            EVIDENCE_ONLY_TABLES,
        ] {
            for &name in list {
                assert!(
                    all_tables.contains(name),
                    "semantic classification table {name} missing from production catalog"
                );
            }
        }

        // Key non-ordinary categories & real Mapping retrieval.
        let secrets = catalog.get(Source::Core, "secrets").expect("secrets entry");
        assert_eq!(
            secrets.strategy,
            MigrationStrategy::ProtectedCredentialOrPrivacy
        );
        assert!(
            secrets
                .categories
                .contains(&SpecialCategory::AuthoritySplit)
        );
        assert!(
            secrets
                .categories
                .contains(&SpecialCategory::CredentialAndSecret)
        );
        assert!(secrets.requires_vault_key);
        assert_eq!(catalog.mappings(Source::Core, "secrets").len(), 2);

        let device_calls = catalog
            .get(Source::Core, "device_calls")
            .expect("device_calls entry");
        assert_eq!(device_calls.strategy, MigrationStrategy::EvidenceOnly);
        assert!(device_calls.do_not_execute);
        assert!(
            device_calls
                .categories
                .contains(&SpecialCategory::DeviceState)
        );
        assert!(
            device_calls
                .categories
                .contains(&SpecialCategory::TaskAndTeamReceipt)
        );

        let forget = catalog
            .get(Source::Core, "memory_forget_rules")
            .expect("memory_forget_rules entry");
        assert_eq!(
            forget.strategy,
            MigrationStrategy::ProtectedCredentialOrPrivacy
        );
        assert!(forget.forget_journal_guarded);
        assert!(forget.do_not_execute);
        assert!(
            forget
                .categories
                .contains(&SpecialCategory::DeletionAndForgetMarker)
        );

        let memory_search = catalog
            .get(Source::Core, "memory_search")
            .expect("memory_search entry");
        assert_eq!(memory_search.strategy, MigrationStrategy::DerivedRebuild);
        assert_eq!(memory_search.expected_kind, SourceTableKind::Virtual);
        assert!(!memory_search.cdc_captured);

        let memory_vectors = catalog
            .get(Source::Core, "memory_vectors")
            .expect("memory_vectors entry");
        assert_eq!(memory_vectors.strategy, MigrationStrategy::DirectMap);
        assert!(memory_vectors.cdc_captured);

        let migrations = catalog
            .get(Source::Core, "schema_migrations")
            .expect("schema_migrations entry");
        assert_eq!(migrations.strategy, MigrationStrategy::ExplicitSkip);
        assert_eq!(migrations.keys, &["version"]);

        let handoffs = catalog
            .get(Source::Core, "group_handoffs")
            .expect("group_handoffs entry");
        assert_eq!(handoffs.keys, &["rowid"]);
        assert!(handoffs.requires_rowid);
    }

    #[test]
    fn cdc_internal_detection_matches_only_the_exact_two_tables() {
        assert!(is_cdc_internal_table("__nex_cdc_meta"));
        assert!(is_cdc_internal_table("__nex_cdc_events"));
        assert!(cdc_internal_spec("__nex_cdc_meta").is_some());
        assert!(cdc_internal_spec("__nex_cdc_events").is_some());

        for rogue in [
            "__nex_cdc_",
            "__nex_cdc_extra",
            "__nex_cdc_meta2",
            "__nex_cdc_events_archive",
            "__nex_cdc_i_bots",
            "sqlite_sequence",
            "bots",
        ] {
            assert!(!is_cdc_internal_table(rogue), "{rogue} must not pass");
            assert!(cdc_internal_spec(rogue).is_none());
        }
    }

    #[test]
    fn runtime_schema_audit_enforces_exact_cdc_pair_and_blocks_unknowns() {
        let catalog = Catalog::production().unwrap();
        let db = Connection::open_in_memory().unwrap();
        create_runtime_tables(&db);

        // Clean runtime.db passes Optional and Forbidden, fails Required.
        let ok = catalog
            .verify_connection(&db, Source::Runtime, CdcTablesPolicy::Optional)
            .expect("clean runtime.db passes optional CDC");
        assert_eq!(ok.checked_tables, 2);
        assert!(ok.cdc_tables_present.is_empty());

        catalog
            .verify_connection(&db, Source::Runtime, CdcTablesPolicy::Forbidden)
            .expect("clean runtime.db passes forbidden CDC");

        let err = catalog
            .verify_connection(&db, Source::Runtime, CdcTablesPolicy::Required)
            .expect_err("missing CDC tables must fail Required");
        let CatalogError::SchemaRejected(audit) = err else {
            panic!("expected SchemaRejected");
        };
        assert!(audit.has_finding(FindingKind::CdcTablePolicyViolation));

        // Half-installed CDC pair fails Optional too.
        db.execute_batch(
            "CREATE TABLE __nex_cdc_meta(
                id INTEGER PRIMARY KEY CHECK(id=1),
                version INTEGER NOT NULL,
                source TEXT NOT NULL,
                workspace_key TEXT NOT NULL,
                generation TEXT NOT NULL,
                schema_version INTEGER NOT NULL,
                head INTEGER NOT NULL,
                floor INTEGER NOT NULL,
                max_events INTEGER NOT NULL,
                state TEXT NOT NULL
            ) STRICT;",
        )
        .unwrap();
        let half = catalog
            .audit_connection(&db, Source::Runtime, CdcTablesPolicy::Optional)
            .unwrap();
        assert!(half.has_finding(FindingKind::CdcTablePolicyViolation));

        // Complete CDC pair passes Required and Optional.
        db.execute_batch(
            "CREATE TABLE __nex_cdc_events(
                seq INTEGER PRIMARY KEY,
                table_name TEXT NOT NULL,
                op TEXT NOT NULL,
                old_rowid INTEGER,
                new_rowid INTEGER,
                at_ms INTEGER NOT NULL
            ) STRICT;",
        )
        .unwrap();
        let ready = catalog
            .verify_connection(&db, Source::Runtime, CdcTablesPolicy::Required)
            .expect("valid runtime.db + exact CDC pair must pass");
        assert_eq!(ready.cdc_tables_present, CDC_INTERNAL_TABLES);

        // Any other __nex_cdc_* table MUST be rejected as RogueCdcTable.
        db.execute_batch("CREATE TABLE __nex_cdc_rogue(id INTEGER PRIMARY KEY)")
            .unwrap();
        let rogue = catalog
            .audit_connection(&db, Source::Runtime, CdcTablesPolicy::Required)
            .unwrap();
        assert!(rogue.has_finding(FindingKind::RogueCdcTable));
        db.execute_batch("DROP TABLE __nex_cdc_rogue").unwrap();

        // Any unknown ordinary table (including core.db tables) MUST be rejected.
        db.execute_batch("CREATE TABLE devices(id TEXT PRIMARY KEY)")
            .unwrap();
        let unknown = catalog
            .audit_connection(&db, Source::Runtime, CdcTablesPolicy::Required)
            .unwrap();
        assert!(unknown.has_finding(FindingKind::UnknownTable));
        db.execute_batch("DROP TABLE devices").unwrap();

        // Primary key order drift on projection_entries MUST be rejected.
        db.execute_batch(
            "DROP TABLE projection_entries;
             CREATE TABLE projection_entries(
                runtime_id TEXT NOT NULL,
                seq INTEGER NOT NULL,
                entry_id TEXT NOT NULL,
                json TEXT NOT NULL,
                PRIMARY KEY(seq, runtime_id)
             ) STRICT;",
        )
        .unwrap();
        let pk_drift = catalog
            .audit_connection(&db, Source::Runtime, CdcTablesPolicy::Required)
            .unwrap();
        assert!(pk_drift.has_finding(FindingKind::PrimaryKeyMismatch));
    }

    #[test]
    fn single_table_audit_checks_columns_pk_rowid_fts5_and_schema_version() {
        let catalog = Catalog::production().unwrap();
        let db = Connection::open_in_memory().unwrap();
        create_cdc_tables(&db);

        // Valid CDC internal table passes; altered CDC table fails.
        catalog
            .verify_table(&db, Source::Core, CDC_EVENTS_TABLE)
            .expect("valid __nex_cdc_events");
        db.execute_batch("ALTER TABLE __nex_cdc_events ADD COLUMN extra TEXT")
            .unwrap();
        let altered = catalog
            .audit_table(&db, Source::Core, CDC_EVENTS_TABLE)
            .unwrap();
        assert!(altered.has_finding(FindingKind::ExtraColumn));

        // Keyless table (`group_handoffs`, keys = ["rowid"]) checks rowid availability.
        let handoff_cols = catalog
            .get(Source::Core, "group_handoffs")
            .unwrap()
            .expected_columns
            .join(" TEXT, ");
        db.execute_batch(&format!("CREATE TABLE group_handoffs({handoff_cols} TEXT)"))
            .unwrap();
        catalog
            .verify_table(&db, Source::Core, "group_handoffs")
            .expect("valid keyless group_handoffs");

        db.execute_batch("DROP TABLE group_handoffs").unwrap();
        let first_col = catalog
            .get(Source::Core, "group_handoffs")
            .unwrap()
            .expected_columns[0];
        db.execute_batch(&format!(
            "CREATE TABLE group_handoffs({handoff_cols} TEXT, PRIMARY KEY({first_col})) WITHOUT ROWID"
        ))
        .unwrap();
        let no_rowid = catalog
            .audit_table(&db, Source::Core, "group_handoffs")
            .unwrap();
        assert!(no_rowid.has_finding(FindingKind::RowidUnavailable));
        assert!(no_rowid.has_finding(FindingKind::PrimaryKeyMismatch));

        // Missing & extra column checks on `agent_bootstrap` (id, completed_at).
        db.execute_batch("CREATE TABLE agent_bootstrap(id INTEGER PRIMARY KEY)")
            .unwrap();
        let missing_col = catalog
            .audit_table(&db, Source::Core, "agent_bootstrap")
            .unwrap();
        assert!(missing_col.has_finding(FindingKind::MissingColumn));

        db.execute_batch(
            "DROP TABLE agent_bootstrap;
             CREATE TABLE agent_bootstrap(id INTEGER PRIMARY KEY, completed_at INTEGER, extra TEXT)",
        )
        .unwrap();
        let extra_col = catalog
            .audit_table(&db, Source::Core, "agent_bootstrap")
            .unwrap();
        assert!(extra_col.has_finding(FindingKind::ExtraColumn));

        // schema_migrations version check.
        db.execute_batch(&format!(
            "CREATE TABLE schema_migrations(version INTEGER PRIMARY KEY);
             INSERT INTO schema_migrations VALUES({MAX_LEGACY_SCHEMA_VERSION});"
        ))
        .unwrap();
        let ver_ok = catalog
            .verify_table(&db, Source::Core, "schema_migrations")
            .expect("supported legacy schema version");
        assert_eq!(ver_ok.schema_version, Some(MAX_LEGACY_SCHEMA_VERSION));

        db.execute_batch(&format!(
            "INSERT INTO schema_migrations VALUES({});",
            MAX_LEGACY_SCHEMA_VERSION + 1
        ))
        .unwrap();
        let ver_bad = catalog
            .audit_table(&db, Source::Core, "schema_migrations")
            .unwrap();
        assert!(ver_bad.has_finding(FindingKind::SchemaVersionMismatch));

        // FTS5 virtual + shadow classification distinguishes real virtual/shadow from regular tables.
        db.execute_batch("CREATE VIRTUAL TABLE memory_search USING fts5(content)")
            .unwrap();
        let virt = catalog
            .verify_table(&db, Source::Core, "memory_search")
            .expect("fts5 virtual table passes");
        assert_eq!(virt.virtual_or_shadow_tables, 1);
        let shadow = catalog
            .verify_table(&db, Source::Core, "memory_search_data")
            .expect("fts5 shadow table passes");
        assert_eq!(shadow.virtual_or_shadow_tables, 1);

        db.execute_batch("CREATE TABLE workspace_memory_search(content TEXT)")
            .unwrap();
        let wrong_type = catalog
            .audit_table(&db, Source::Core, "workspace_memory_search")
            .unwrap();
        assert!(wrong_type.has_finding(FindingKind::TableTypeMismatch));

        // Errors and findings never leak raw invalid identifiers, paths, or secrets.
        let err = catalog
            .verify_table(&db, Source::Core, "secret_path/C:/private/token")
            .expect_err("unknown invalid identifier must fail");
        let rendered = err.to_string();
        assert!(!rendered.contains("secret_path"));
        assert!(!rendered.contains("private"));
        assert!(!rendered.contains("token"));
        let CatalogError::SchemaRejected(audit) = err else {
            panic!("expected SchemaRejected");
        };
        assert!(audit.has_finding(FindingKind::InvalidIdentifier));
        assert!(audit.has_finding(FindingKind::UnknownTable));
        for finding in &audit.findings {
            assert_eq!(finding.table, "_");
        }
    }
}
