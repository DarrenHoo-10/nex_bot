use super::*;
use crate::mapping::identity::directory;
use std::path::PathBuf;

/// The public SQLite extraction is a *copy* of core.db with expired login
/// transactions removed. The unselected half must still be catalogued.
pub(crate) struct Layout {
    pub core: Vec<Mapping>,
    pub companion: Vec<Mapping>,
}

// Written and independently read back by import_sessions, outside the
// ordinary mapping-page writer. Do not count these as source mappings.
pub(crate) const SESSION_TARGETS: &[&str] = &[
    "session_event",
    "session_branch",
    "session_checkpoint",
    "chat_provenance",
    "pending_tool",
    "runtime_handover_proof",
    "conversation_handovers",
    "context_checkpoints",
    "runtime_proposal",
];

#[cfg(test)]
pub(crate) const APPROVAL_PROOF_TABLE: &str = approvals::TABLE;

impl Layout {
    pub(super) fn files<'a>(&'a self, paths: &'a [PathBuf; 2]) -> [Snapshot<'a>; 2] {
        [
            Snapshot {
                path: &paths[0],
                tables: &self.core,
            },
            Snapshot {
                path: &paths[1],
                tables: &self.companion,
            },
        ]
    }
    pub(super) fn targets(&self) -> Result<BTreeSet<String>> {
        self.core
            .iter()
            .chain(&self.companion)
            .filter(|m| !m.omitted())
            .map(Mapping::table)
            .collect()
    }
    pub(super) fn all_targets(&self) -> Result<BTreeSet<String>> {
        let mut names = self.targets()?;
        if self.sessions() {
            names.extend(
                SESSION_TARGETS
                    .iter()
                    .map(|name| format!("app.{}", quote(name))),
            );
        }
        if let Some(table) = self.stock_table() {
            names.insert(table.to_owned());
        }
        if self.approvals() && !names.insert(format!("app.{}", quote(approvals::TABLE))) {
            return Err(Error::Mapping);
        }
        Ok(names)
    }
    pub(crate) fn stock_table(&self) -> Option<&'static str> {
        if self
            .core
            .iter()
            .any(|m| m.target == "control.user_sessions")
        {
            Some("control.stock_import_origin")
        } else if self
            .core
            .iter()
            .any(|m| m.target == "app.stock_finance_sessions")
        {
            Some("app.stock_import_origin")
        } else {
            None
        }
    }
    pub(crate) fn approvals(&self) -> bool {
        self.core.iter().any(|m| m.target == "app.approvals")
    }
    pub(crate) fn sessions(&self) -> bool {
        self.core.iter().any(|m| m.target == "app.runtime_sessions")
    }
}

pub(crate) struct Registry {
    pub public: Layout,
    pub primary: Layout,
    pub preflight_core: Vec<Mapping>,
}

/// A release can contain fewer domains than the first-cut contract.
/// A nonempty placeholder or a reused domain number is not sufficient.
pub(crate) const REQUIRED_DOMAINS: &[(&str, &str)] = &[
    ("D01", "public_assets"),
    ("D02", "identity"),
    ("D03", "sync_push"),
    ("D04", "devices"),
    ("D05", "dictation"),
    ("D06", "bots"),
    ("D07", "conversations"),
    ("D08", "runtime"),
    ("D09", "approvals"),
    ("D10", "todos"),
    ("D11", "routines"),
    ("D12", "jobs"),
    ("D13", "groups"),
    ("D14", "attachments"),
    ("D15", "models"),
    ("D16", "vault"),
    ("D17", "connectors"),
    ("D18", "shared_feishu"),
    ("D19", "feishu"),
    ("D20", "wecom"),
    ("D21", "finance"),
    ("D22", "external_bots"),
    ("D23", "teams"),
    ("D24", "cli_environment"),
    ("D25", "cli_sessions"),
    ("D26", "library"),
    ("D27", "memory"),
];

// D01 serves static assets. Its only SQLite entry is the skipped legacy
// schema_migrations ledger, which Source::open checks separately.
// D05 is a live dictation stream. Its delivery index on the shared outbox
// introduces no SQLite table or independent rows to import.
const WITHOUT_SOURCE: &[&str] = &["D01", "D05"];

const REQUIRED_TARGETS: &[(&str, &str)] = &[
    ("D02", "control.users"),
    ("D02", "control.user_sessions"),
    ("D02", "control.identity_secrets"),
    ("D02", "app.users"),
    ("D07", "app.message"),
    ("D08", "app.runtime_sessions"),
    ("D16", "app.secrets"),
    ("D18", "control.shared_feishu_apps"),
    ("D18", "control.feishu_account_bindings"),
    ("D18", "control.feishu_account_codes"),
    ("D18", "control.feishu_group_claims"),
    ("D18", "control.feishu_group_members"),
    ("D18", "control.feishu_router_inbox"),
    ("D19", "app.personal_feishu_apps"),
    ("D19", "app.feishu_shared_apps"),
    ("D19", "app.personal_feishu_outbound"),
    ("D19", "app.personal_feishu_messages"),
    ("D19", "app.feishu_topic_aliases"),
    ("D19", "app.feishu_destinations"),
    ("D19", "app.feishu_subscription_receipts"),
    ("D19", "app.feishu_subscriptions"),
    ("D19", "app.feishu_delivery_parts"),
    ("D19", "app.feishu_delivery_reconciliations"),
    ("D19", "app.feishu_reply_cursors"),
    ("D19", "app.feishu_reply_waiting"),
    ("D19", "app.feishu_group_settings"),
    ("D19", "app.feishu_jev_settings"),
    ("D19", "app.feishu_users"),
    ("D19", "app.feishu_chat_history"),
    ("D19", "app.feishu_task_actions"),
    ("D19", "app.feishu_stickers"),
    ("D19", "app.feishu_images"),
    ("D19", "app.feishu_sticker_keys"),
    ("D19", "app.feishu_jev_decisions"),
    ("D22", "app.external_bots"),
    ("D27", "app.memory_forget_rules"),
    ("D27", "app.memory_forgotten_tasks"),
    ("D27", "app.memory_documents"),
    ("D27", "app.memory_content"),
    ("D27", "app.workspace_memories"),
    ("D27", "app.assistant_memories"),
    ("D27", "app.assistant_memory_versions"),
    ("D27", "app.conversation_episodes"),
    ("D27", "app.memory_vectors"),
];

pub(crate) fn missing_domains(domains: &[(&str, &[Mapping])]) -> Vec<String> {
    let mut gaps = Vec::new();
    for &(code, name) in REQUIRED_DOMAINS {
        if WITHOUT_SOURCE.contains(&code) {
            continue;
        }
        let maps: Vec<_> = domains
            .iter()
            .filter(|(d, _)| *d == code)
            .flat_map(|(_, tables)| tables.iter())
            .collect();
        if maps.iter().all(|m| m.omitted()) {
            gaps.push(format!("{code}/{name}"));
            continue;
        }
        let missing: Vec<_> = REQUIRED_TARGETS
            .iter()
            .filter_map(|&(domain, target)| {
                (domain == code && !maps.iter().any(|m| m.target == target)).then_some(target)
            })
            .collect();
        if !missing.is_empty() {
            gaps.push(format!("{code}/{name} ({})", missing.join(", ")));
        }
    }
    gaps
}

impl Registry {
    pub(crate) fn production() -> Result<Self> {
        let domains = catalog::DOMAINS;
        let gaps = missing_domains(domains);
        if !gaps.is_empty() {
            eprintln!("missing import mappings [{}]", gaps.join(", "));
            return Err(Error::Unmapped);
        }
        Self::registered()
    }

    // The doctor needs every registered target even while another domain
    // is awaiting integration. Only production() admits a cut.
    pub(crate) fn registered() -> Result<Self> {
        let domains = catalog::DOMAINS;
        catalog::validate(domains)?;
        let maps: Vec<_> = domains
            .iter()
            .flat_map(|&(domain, tables)| {
                tables.iter().map(move |m| Mapping {
                    domain: Some(domain),
                    ..*m
                })
            })
            .collect();
        Self::build(&maps)
    }

    pub(crate) fn build(maps: &[Mapping]) -> Result<Self> {
        let mut core = BTreeMap::<_, Vec<Mapping>>::new();
        let mut runtime = Vec::new();
        for &m in maps {
            // A shared app has a separate, credential-free workspace reference.
            // Sticker metadata and image bytes both belong to the workspace.
            if !m.omitted()
                && match m.domain {
                    Some("D18") => !m.target.starts_with("control."),
                    Some("D19") => !m.target.starts_with("app."),
                    _ => false,
                }
            {
                return Err(Error::Mapping);
            }
            match m.source {
                "projections" | "projection_entries" => runtime.push(m),
                _ => core.entry(m.source).or_default().push(m),
            }
        }
        if runtime.len() != 2
            || !runtime
                .iter()
                .all(|m| m.disposition == Disposition::Rebuild)
        {
            eprintln!("missing import mappings [D08/runtime.db]");
            return Err(Error::Unmapped);
        }
        let select = |public: bool| {
            let mut selected = Vec::new();
            for (&name, group) in &core {
                let before = selected.len();
                for &m in group {
                    if m.omitted() || m.target.starts_with("control.") == public {
                        selected.push(m);
                    }
                }
                if before == selected.len() {
                    // Only a named table mapped to the other authority may be
                    // excluded here. Source::open rejects any extra table.
                    selected.push(Mapping {
                        domain: group[0].domain,
                        filter_reason: Some("other_authority"),
                        ..Mapping::omit(name, Disposition::Skip)
                    });
                }
            }
            selected
        };
        // Reunite the two authority projections before opening core.db.
        // Only genuine split projections can share a physical source.
        let mut preflight_core = Vec::new();
        for group in core.values() {
            let split = group.iter().any(|m| m.target.starts_with("control."))
                && group
                    .iter()
                    .any(|m| !m.omitted() && !m.target.starts_with("control."));
            for &m in group {
                let mut m = m;
                if split && m.disposition == Disposition::Copy {
                    m.disposition = Disposition::Split;
                }
                preflight_core.push(m)
            }
        }
        Ok(Self {
            preflight_core,
            public: Layout {
                core: select(true),
                companion: directory::DIRECTORY
                    .iter()
                    .map(|m| Mapping {
                        domain: Some("D02"),
                        ..*m
                    })
                    .collect(),
            },
            primary: Layout {
                core: select(false),
                companion: runtime,
            },
        })
    }

    pub(super) fn scope(&self, action: Action) -> Result<&Layout> {
        match action {
            Action::Public => Ok(&self.public),
            Action::Primary => Ok(&self.primary),
            Action::Preflight => Err(Error::Invalid),
        }
    }

    /// Check before reserving either batch. Never log names supplied by
    /// an unknown SQLite file, only names from the trusted mapping catalog.
    pub(super) fn check_names(&self, path: &Path) -> Result<()> {
        self.check_catalog(&source::Source::reader(path)?.0)
    }

    pub(super) fn check_catalog(&self, db: &rusqlite::Connection) -> Result<()> {
        let names = db
            .prepare(
                "SELECT name FROM pragma_table_list WHERE schema='main'
            AND type<>'view' AND name NOT GLOB 'sqlite_*'",
            )?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<BTreeSet<_>>>()?;
        let mut expected = BTreeSet::new();
        let mut missing = false;
        for m in &self.primary.core {
            if expected.insert(m.source) && !names.contains(m.source) {
                eprintln!(
                    "missing source table [{} / {}]",
                    m.domain.unwrap_or("unassigned"),
                    m.source
                );
                missing = true;
            }
        }
        for name in names.iter().filter(|n| !expected.contains(n.as_str())) {
            eprintln!(
                "unmapped source table, domain [{}]",
                history::owner(name).unwrap_or("unassigned")
            );
            missing = true;
        }
        if missing {
            return Err(Error::Unmapped);
        }
        Ok(())
    }
}

pub(super) fn check_directory(inputs: &Inputs, primary: Uuid) -> Result<[u8; 32]> {
    let src = source::Source::open(&inputs.paths[1], directory::DIRECTORY)?;
    let mut seen = BTreeMap::new();
    let mut stmt = src
        .0
        .prepare("SELECT issuer,subject,target_wid FROM accounts")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let issuer: String = row.get(0)?;
        let subject: String = row.get(1)?;
        let raw: String = row.get(2)?;
        let target = raw.parse::<Uuid>().map_err(|_| Error::Invalid)?;
        if target.is_nil() || raw != target.to_string() {
            return Err(Error::Integrity);
        }
        let account = core_domain::domains::identity::hash(
            &serde_json::to_string(&(&issuer, &subject)).map_err(|_| Error::Invalid)?,
        );
        if issuer != inputs.issuer || subject.is_empty() || seen.insert(target, account).is_some() {
            return Err(Error::Integrity);
        }
    }
    if seen.contains_key(&inputs.edge)
        || seen != inputs.accounts
        || src
            .0
            .prepare(
                "SELECT 1 FROM routes r WHERE NOT EXISTS (
        SELECT 1 FROM accounts a WHERE a.target_wid=r.target_wid) LIMIT 1",
            )?
            .exists([])?
    {
        return Err(Error::Integrity);
    }
    directory::verify_image_routes(&src.0, primary)?;
    directory::verify_session_routes(&src.0, primary, inputs.edge)
}
