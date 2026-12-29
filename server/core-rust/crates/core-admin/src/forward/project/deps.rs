//! Dependency resolution for incremental vs full shadow projection.
//!
//! Expands 1-to-N split mappings, live SQLite foreign-key cascades (handling
//! REPLACE + ON DELETE/UPDATE CASCADE), `Rebuildable` parent rules,
//! `OffloadableCiphertext` lookup links, `GroupPrivacy` lineage dependencies,
//! and derived evidence projections. Falls back conservatively to a full
//! projection whenever cross-table blast radius is workspace-wide or unclear.
use super::super::{
    Source,
    catalog::{Catalog, SourceTableKind},
    wire::{self, Failure},
};
use super::map_import_error;
use crate::import::{Kind, Mapping, Rebuildable, forward as bridge};
use rusqlite::Connection;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Workspace-wide authority, schema, or privacy root tables: any change here
/// triggers a conservative full projection across all tables and evidence.
const FULL_FALLBACK_ROOTS: &[&str] = &[
    "schema_migrations",
    "users",
    "workspaces",
    "memberships",
    "identity_provider",
    "external_identities",
    "deleted_subjects",
    "memory_forget_rules",
    "memory_privacy_maintenance",
];

/// Tables read by `GroupPrivacy::read` in `mapping/conversations/sessions/legacy.rs`.
const GROUP_PRIVACY_TRIGGERS: &[&str] = &[
    "group_conversations",
    "tasks",
    "group_task_origins",
    "group_deliveries",
    "a2a_messages",
    "agent_jobs",
    "group_messages",
    "native_groups",
    "conversation_inputs",
    "runtime_input_deliveries",
];

/// Tables filtered or redacted by `GroupPrivacy`.
const GROUP_PRIVACY_AFFECTED: &[&str] = &[
    "conversation_note_items",
    "conversation_note_item_history",
    "conversation_inputs",
    "runtime_input_deliveries",
];

/// Tables participating in Pi session reconstruction or privacy cleanup.
const PI_EVIDENCE_TRIGGERS: &[&str] = &[
    "projections",
    "projection_entries",
    "runtime_sessions",
    "context_checkpoints",
    "conversation_handovers",
    "group_projection_cleanup",
    "message_deletion_jobs",
    "memory_forget_rules",
    "memory_forgotten_tasks",
    "agent_messages",
];

const APPROVAL_EVIDENCE_TRIGGERS: &[&str] = &["approvals", "tool_calls"];

const STOCK_EVIDENCE_TRIGGERS: &[&str] = &[
    "stock_finance_sessions",
    "stock_finance_bindings",
    "user_sessions",
    "users",
    "workspaces",
    "memberships",
    "identity_provider",
    "external_identities",
    "personal_connectors",
    "deleted_subjects",
    "identity_revocations",
];

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ProjectionPlan {
    pub mappings: BTreeSet<String>,
    pub pi_evidence: bool,
    pub sequences: bool,
    pub forget_journal: bool,
    pub approval_proofs: bool,
    pub stock_delegations: bool,
}

impl ProjectionPlan {
    fn full(core_maps: &[Mapping]) -> wire::Result<Self> {
        let mut mappings = BTreeSet::new();
        for m in core_maps {
            if !m.omitted() {
                mappings.insert(bridge::canonical_target(m).map_err(map_import_error)?);
            }
        }
        Ok(Self {
            mappings,
            pi_evidence: true,
            sequences: true,
            forget_journal: true,
            approval_proofs: true,
            stock_delegations: true,
        })
    }
}

pub(super) fn resolve_plan(
    catalog: &Catalog,
    core_db: &Connection,
    core_maps: &[Mapping],
    dirty: Option<&BTreeSet<String>>,
) -> wire::Result<ProjectionPlan> {
    let Some(dirty) = dirty else {
        return ProjectionPlan::full(core_maps);
    };

    if dirty.is_empty() {
        return Err(Failure::Invalid);
    }

    // Validate every dirty table belongs to the production catalog (core or runtime).
    for table in dirty {
        let entry = catalog
            .get(Source::Core, table)
            .or_else(|| catalog.get(Source::Runtime, table))
            .ok_or(Failure::Schema)?;
        // Virtual/shadow tables are not CDC-captured; if ever flagged dirty, fail closed to full.
        if !matches!(entry.expected_kind, SourceTableKind::Table) {
            return ProjectionPlan::full(core_maps);
        }
        if FULL_FALLBACK_ROOTS.contains(&table.as_str()) {
            return ProjectionPlan::full(core_maps);
        }
    }

    // Build directed dependency graph parent -> {dependent children}.
    let mut deps: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    // 1. Static cross-table dependencies declared in production mappings.
    for m in core_maps {
        if m.omitted() {
            continue;
        }
        if let Some(Rebuildable::Vector(rules) | Rebuildable::Index(rules)) = m.rebuildable {
            for rule in rules {
                deps.entry(rule.table.to_owned())
                    .or_default()
                    .insert(m.source.to_owned());
            }
        }
        for c in m.columns {
            if let Kind::OffloadableCiphertext {
                lookup: Some(link), ..
            } = c.kind
            {
                deps.entry(link.table.to_owned())
                    .or_default()
                    .insert(m.source.to_owned());
            }
        }
    }

    // 2. GroupPrivacy & history timestamp cross-table dependencies.
    for &trigger in GROUP_PRIVACY_TRIGGERS {
        for &affected in GROUP_PRIVACY_AFFECTED {
            deps.entry(trigger.to_owned())
                .or_default()
                .insert(affected.to_owned());
        }
    }
    deps.entry("group_messages".to_owned())
        .or_default()
        .insert("group_deliveries".to_owned());

    // 3. Dynamic SQLite foreign-key graph from core.db (covers REPLACE + CASCADE/SET NULL).
    // If FK inspection encounters any uncataloged target or SQL error, degrade to full projection.
    if add_sqlite_fk_edges(catalog, core_db, &mut deps).is_err() {
        return ProjectionPlan::full(core_maps);
    }

    // Compute transitive closure over dirty tables.
    let mut closure: BTreeSet<String> = dirty.clone();
    let mut queue: VecDeque<String> = dirty.iter().cloned().collect();
    while let Some(current) = queue.pop_front() {
        if FULL_FALLBACK_ROOTS.contains(&current.as_str()) {
            return ProjectionPlan::full(core_maps);
        }
        if let Some(children) = deps.get(&current) {
            for child in children {
                if closure.insert(child.clone()) {
                    queue.push_back(child.clone());
                }
            }
        }
    }

    // Map expanded dirty source tables to all matching non-omitted projections (including 1-to-N Splits).
    let mut mappings = BTreeSet::new();
    let mut sequences = false;
    for m in core_maps {
        if !m.omitted() && closure.contains(m.source) {
            mappings.insert(bridge::canonical_target(m).map_err(map_import_error)?);
            if m.sequence_source().is_some() {
                sequences = true;
            }
        }
    }

    let pi_evidence = closure.iter().any(|t| {
        PI_EVIDENCE_TRIGGERS.contains(&t.as_str()) || GROUP_PRIVACY_TRIGGERS.contains(&t.as_str())
    });
    if pi_evidence {
        for m in core_maps {
            if !m.omitted() && m.source == "runtime_sessions" {
                mappings.insert(bridge::canonical_target(m).map_err(map_import_error)?);
                if m.sequence_source().is_some() {
                    sequences = true;
                }
            }
        }
    }

    let forget_journal = closure
        .iter()
        .any(|t| matches!(t.as_str(), "memory_forget_rules" | "memory_forgotten_tasks"));
    let approval_proofs = closure
        .iter()
        .any(|t| APPROVAL_EVIDENCE_TRIGGERS.contains(&t.as_str()));
    let stock_delegations = closure
        .iter()
        .any(|t| STOCK_EVIDENCE_TRIGGERS.contains(&t.as_str()));

    // Never return an empty plan for a non-empty dirty set; fall back conservatively to full.
    if mappings.is_empty()
        && !pi_evidence
        && !sequences
        && !forget_journal
        && !approval_proofs
        && !stock_delegations
    {
        return ProjectionPlan::full(core_maps);
    }

    Ok(ProjectionPlan {
        mappings,
        pi_evidence,
        sequences,
        forget_journal,
        approval_proofs,
        stock_delegations,
    })
}

fn add_sqlite_fk_edges(
    catalog: &Catalog,
    core_db: &Connection,
    deps: &mut BTreeMap<String, BTreeSet<String>>,
) -> Result<(), ()> {
    for entry in catalog.entries(Source::Core) {
        if !matches!(entry.expected_kind, SourceTableKind::Table) {
            continue;
        }
        let sql = format!("PRAGMA main.foreign_key_list(\"{}\")", entry.table);
        let mut stmt = core_db.prepare(&sql).map_err(|_| ())?;
        let mut rows = stmt.query([]).map_err(|_| ())?;
        while let Some(row) = rows.next().map_err(|_| ())? {
            let parent: String = row.get(2).map_err(|_| ())?;
            if catalog.get(Source::Core, &parent).is_none() {
                return Err(());
            }
            deps.entry(parent)
                .or_default()
                .insert(entry.table.to_owned());
        }
    }
    Ok(())
}
