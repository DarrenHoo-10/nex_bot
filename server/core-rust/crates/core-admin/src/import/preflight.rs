//! Read only the closed backup and its encrypted journal. Never report values.
use super::*;
use source::Source;
use std::{fs, io::Read, path::PathBuf};

pub(super) mod channels;
mod columns;
mod linked;
#[cfg(test)]
thread_local! {
    pub(super) static RECEIPT_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
pub(super) use linked::receipt_summary;
pub(super) mod states;
#[cfg(test)]
mod tests;

#[derive(Default)]
struct Findings {
    counts: BTreeMap<(&'static str, String, String, &'static str), u64>,
    schema_version: Option<i64>,
    inputs: BTreeMap<&'static str, &'static str>,
    review: Vec<serde_json::Value>,
    carry: Vec<serde_json::Value>,
    carried_unknown: BTreeMap<(&'static str, String), UnknownRange>,
    reviews: BTreeMap<(&'static str, String, bool), u64>,
    devices: BTreeMap<&'static str, Vec<serde_json::Value>>,
    stale: Vec<serde_json::Value>,
}

impl Findings {
    fn add(&mut self, db: &'static str, table: &str, column: &str, code: &'static str) {
        self.add_count(db, table, column, code, 1);
    }

    fn add_count(
        &mut self,
        db: &'static str,
        table: &str,
        column: &str,
        code: &'static str,
        n: u64,
    ) {
        if n == 0 {
            return;
        }
        // Only ordinary schema identifiers may leave the snapshot. In particular,
        // JSON keys, secret id prefixes, exception strings and file names never do.
        let label = |s: &str| {
            if s.len() <= 63 && ident(s).is_ok() {
                s.to_owned()
            } else {
                "_".to_owned()
            }
        };
        *self
            .counts
            .entry((db, label(table), label(column), code))
            .or_default() += n;
    }

    fn classify(&mut self) {
        self.counts.retain(|(db,table,column,code),count|{
            let list=match *code {
                "non_ascii_json_key"|"unverifiable_json"=> &mut self.review,
                "device_resync"|"resume_team"|"unstopped_revoked"|"unstopped_deleted"=> &mut self.carry,
                "usage_unknown"=> &mut self.stale,
                _=>return true
            };
            list.push(serde_json::json!({"db":db,"table":table,"column":column,"check":code,"count":count}));
            false
        });
        for ((db, phase, pending), count) in &self.reviews {
            self.carry.push(serde_json::json!({"db":db, "table":"cli_team_reviews",
                "column":"phase", "check":"resume_team", "phase":phase, "has_pending_phase":pending, "count":count}));
        }
    }
    fn output(&self) -> serde_json::Value {
        let checks: Vec<_> = self.counts.iter().map(|((db, table, column, code), count)| {
            let mut item = serde_json::json!({"db":db, "table":table, "column":column, "check":code, "count":count});
            let next = match *code {
                "running_task" if table=="task_runs" => "重新启动旧版，等它收尾后正常停止",
                "pending_review_action" => "在旧版核对并完成待派发的审查动作，正常停机后重新取快照。",
                "channel_pending" | "channel_unknown" | "channel_active" => channels::DRAIN,
                "pending_handoff" => "让旧版完成或取消工作台交接，正常停机后重新取快照。",
                "unstopped_device" => {
                    item["devices"] = serde_json::json!(self.devices.get(db));
                    "重新启动旧版，让所列设备上线，旧版会自动停止废弃会话。等它收尾后正常停止。"
                }
                "read_mail_pending" => "在旧版核对已读邮件的待发条目及同批未读邮件。等 D23、D25 确认不会重复投递后重新预检。",
                "invalid_json" => "在旧版修复提醒设置，确认是合法 JSON 对象后重新取快照。",
                "unknown_domain_gap" => {
                    item["domain"] = history::owner(table).into();
                    "等待对应 Rust 域接入映射并验证恢复和调度不会重发，再重新预检。保留原状态和回执。"
                }
                "unfinished_forget" | "projection_cleanup" | "unfinished_lifecycle" | "privacy_maintenance" =>
                    "重新启动旧 Core，等删除、遗忘或清理完成后正常停机，重新取快照。",
                "unsettled_operation" | "running_task" | "running_worker" | "resource_lease" | "running_migration" | "running_maintenance" =>
                    "重新启动旧 Core，按原操作核对设备和回执，等在途工作收尾、释放占用后正常停机，重新取快照。",
                "running_usage" => "请旧 Core 结清用量记录并核对时间，再正常停机取快照。",
                "missing_recovery_key" => "回到旧 Core 核对设备、会话或派发标识，完成收尾再取快照。",
                "unmapped_table" | "unmapped_column" | "missing_column" | "ambiguous_mapping" =>
                    "核对快照版本和 Rust 域映射，补齐映射后重新预检。",
                _ => "核对离线副本、密钥和对应检查项，修正后重新预检。",
            };
            item["next_step"] = next.into();
            item
        }).collect();
        let carried_unknown: Vec<_> = self.carried_unknown.iter().map(|((db, table), range)| {
            serde_json::json!({"db":db,"table":table,"count":range.count,
                "earliest_at":range.earliest_at,"latest_at":range.latest_at,"untimed":range.untimed})
        }).collect();
        serde_json::json!({"schema_version":self.schema_version, "inputs":self.inputs,"blockers":checks,
        "review":self.review,"carry":self.carry,"carried_unknown":carried_unknown,"stale":self.stale})
    }
}

struct Options {
    core: PathBuf,
    keys: PathBuf,
    workspace: Option<String>,
    runtime: Option<PathBuf>,
    journal: Option<PathBuf>,
}
impl Options {
    fn parse(args: &[OsString]) -> Option<Self> {
        let [core, keys, tail @ ..] = args else {
            return None;
        };
        let mut opts = Self {
            core: core.into(),
            keys: keys.into(),
            workspace: None,
            runtime: None,
            journal: None,
        };
        let mut args = tail.iter();
        let mut supplied = BTreeSet::new();
        while let Some(arg) = args.next() {
            let flag = arg.to_str()?;
            if !supplied.insert(flag.replace("--no-", "--")) {
                return None;
            }
            let mut value = || {
                args.next()
                    .filter(|v| !v.to_string_lossy().starts_with("--"))
            };
            match flag {
                "--workspace" => opts.workspace = Some(value()?.to_str()?.to_owned()),
                "--runtime" => opts.runtime = Some(value()?.into()),
                "--journal" => opts.journal = Some(value()?.into()),
                "--no-runtime" | "--no-journal" => (),
                _ => return None,
            }
        }
        if !supplied.contains("--runtime") {
            opts.runtime = Some(opts.core.with_file_name("runtime.db"));
        }
        if !supplied.contains("--journal") {
            opts.journal = Some(opts.core.with_file_name("forget-journal.json"));
        }
        Some(opts)
    }
}

pub(super) fn command(args: &[OsString]) -> ExitCode {
    let Some(opts) = Options::parse(args) else {
        eprintln!(
            "core-admin preflight <core.db> <vault-dir> [--workspace <directory-name>] [--runtime <runtime.db> | --no-runtime] [--journal <forget-journal.json> | --no-journal]"
        );
        return ExitCode::FAILURE;
    };
    let keys = Secrets::load(&opts.keys, opts.workspace.as_deref()).ok();
    let findings = inspect(&opts, keys.as_ref());
    println!("{}", findings.output());
    if findings
        .counts
        .keys()
        .any(|(_, _, _, code)| *code == "wal_present")
    {
        eprintln!("{}", Error::WalPresent);
    }
    if findings.counts.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn inspect(opts: &Options, keys: Option<&Secrets>) -> Findings {
    let mut out = Findings::default();
    if keys.is_none() {
        out.add("core", "_", "_", "vault_key_unavailable");
    }
    if catalog::validate(catalog::DOMAINS).is_err() {
        out.add("core", "_", "_", "ambiguous_mapping");
    }
    out.inputs.insert("journal", "unchecked");
    for (db, path) in [
        ("core", Some(&opts.core)),
        ("runtime", opts.runtime.as_ref()),
    ] {
        let Some(path) = path else {
            skip_absent(&mut out, db, &opts.core.with_file_name("runtime.db"));
            continue;
        };
        let status = match scan(db, path, opts, keys, &mut out) {
            Ok(()) => "checked",
            Err(e) => {
                out.add(
                    db,
                    "_",
                    "_",
                    if e == Error::WalPresent {
                        "wal_present"
                    } else {
                        "invalid_snapshot"
                    },
                );
                "invalid"
            }
        };
        out.inputs.insert(db, status);
    }
    out.classify();
    out
}

// --no-* asserts absence. A dangling symlink is not an absent input.
fn skip_absent(out: &mut Findings, db: &'static str, path: &Path) {
    if matches!(fs::symlink_metadata(path),Err(e) if e.kind()==std::io::ErrorKind::NotFound) {
        out.inputs.insert(db, "skipped_absent");
    } else {
        out.add(db, "_", "_", "unexpected_input");
        out.inputs.insert(db, "invalid");
    }
}

fn scan(
    db: &'static str,
    path: &Path,
    opts: &Options,
    keys: Option<&Secrets>,
    out: &mut Findings,
) -> Result<()> {
    let fingerprint = source::fingerprint(path)?;
    let src = Source::reader(path)?;
    let mut fk = src.0.prepare("PRAGMA foreign_key_check")?;
    let mut orphans = fk.query([])?;
    while let Some(row) = orphans.next()? {
        out.add(db, &row.get::<_, String>(0)?, "_", "orphan_reference");
    }
    let mut stmt = src.0.prepare(
        "SELECT name,type FROM pragma_table_list
        WHERE schema='main' AND type<>'view' AND name NOT GLOB 'sqlite_*' ORDER BY name",
    )?;
    let mut tables = stmt.query([])?;
    let mut found = false;
    while let Some(row) = tables.next()? {
        found = true;
        let name = row.get::<_, String>(0)?;
        let kind = row.get::<_, String>(1)?;
        if ident(&name).is_err() {
            out.add(db, "_", "_", "unsupported_identifier");
            continue;
        }
        if scan_table(&src, db, &name, &kind, keys, out).is_err() {
            out.add(db, &name, "_", "unreadable_table");
        }
    }
    if !found {
        out.add(db, "_", "_", "empty_schema");
    }
    if db == "core" {
        for (table, column, code, count) in channels::inspect(&src.0)? {
            // The ordinary state scan already lists processing WeCom rows.
            if table != "personal_wecom_messages" {
                out.add_count(db, table, column, code, count);
            }
        }
        match source::migration_version(&src.0) {
            Ok(version) => out.schema_version = Some(version),
            Err(_) => out.add(
                db,
                "schema_migrations",
                "version",
                "unsupported_schema_version",
            ),
        }
        if let Some(path) = &opts.journal {
            if journal(&src, path, keys, out).is_err() {
                out.add(db, "forget_journal", "_", "invalid_journal");
                out.inputs.insert("journal", "invalid");
            } else {
                out.inputs.insert("journal", "checked");
            }
        } else {
            skip_absent(
                out,
                "journal",
                &opts.core.with_file_name("forget-journal.json"),
            );
            let missing = privacy::unjournaled_rules(&src.0)?;
            if missing != 0 {
                out.add_count("core", "forget_journal", "id", "missing_journal", missing);
                out.inputs.insert("journal", "invalid");
            }
        }
    }
    if fingerprint != source::fingerprint(path)? {
        out.add(db, "_", "_", "snapshot_changed");
    }
    Ok(())
}

fn journal(src: &Source, path: &Path, keys: Option<&Secrets>, out: &mut Findings) -> Result<()> {
    let mut encrypted = zeroize::Zeroizing::new(String::new());
    source::regular_file(path)?.read_to_string(&mut encrypted)?;
    let (_, unfinished) = privacy::audit_journal(&src.0, keys, &encrypted)?;
    out.add_count(
        "core",
        "forget_journal",
        "id",
        "unfinished_forget",
        unfinished,
    );
    Ok(())
}

fn scan_table(
    src: &Source,
    db: &'static str,
    name: &str,
    kind: &str,
    keys: Option<&Secrets>,
    out: &mut Findings,
) -> Result<()> {
    let maps: Vec<_> = catalog::DOMAINS
        .iter()
        .flat_map(|(_, tables)| tables.iter())
        .filter(|m| m.source == name)
        .collect();
    if maps.is_empty() {
        out.add(db, name, "_", "unmapped_table");
    }
    if kind != "table" {
        if !maps.is_empty() && !maps.iter().all(|m| m.disposition == Disposition::Rebuild) {
            out.add(db, name, "_", "unsupported_table");
        }
        return Ok(());
    }
    if name == "schema_migrations" {
        return Ok(());
    }
    let columns = src
        .0
        .prepare("SELECT name FROM pragma_table_xinfo(?) ORDER BY cid")?
        .query_map([name], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for c in &columns {
        ident(c)?;
        if !maps.is_empty()
            && maps
                .iter()
                .any(|m| !m.omitted() && !m.inputs().contains(&c.as_str()))
        {
            out.add(db, name, c, "unmapped_column");
        }
    }
    let required: BTreeSet<_> = maps
        .iter()
        .flat_map(|m| m.inputs())
        .filter(|c| *c != "rowid")
        .collect();
    for c in required {
        if !columns.iter().any(|col| col == c) {
            out.add(db, name, c, "missing_column");
        }
    }
    let cipher = columns::ciphers(name, &maps);
    linked::inspect(src, db, name, &columns, out)?;
    let sql = format!(
        "SELECT {} FROM {}",
        columns
            .iter()
            .map(|s| quote(s))
            .collect::<Vec<_>>()
            .join(","),
        quote(name)
    );
    let mut stmt = src.0.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    let digest_input = !maps.iter().any(|m| m.omitted());
    let carries_history = maps.iter().any(|m| history::projection(m));
    let mut unknown_kinds = BTreeSet::new();
    while let Some(row) = rows.next()? {
        if let Some((column, code)) = states::check(name, row)? {
            if name == "cli_team_reviews" && code == "resume_team" {
                // states::check only admits the fixed list of passive phases.
                let pending = !matches!(
                    row.get_ref("pending_phase"),
                    Ok(rusqlite::types::ValueRef::Null)
                );
                *out.reviews
                    .entry((db, row.get("phase")?, pending))
                    .or_default() += 1;
            } else if code == "carried_unknown" && !carries_history {
                out.add(db, name, column, "unknown_domain_gap");
            } else if code == "carried_unknown" {
                out.carried_unknown
                    .entry((db, name.to_owned()))
                    .or_default()
                    .record(history::timestamp(&src.0, name, row)?);
            } else {
                out.add(db, name, column, code);
            }
        }
        for (index, c) in columns.iter().enumerate() {
            let cell = row.get_ref(index)?;
            let text = cell.as_str().ok();
            if name == "secrets" && c == "id" && !columns::owned(text) {
                out.add(db, name, c, "unowned_secret");
                let prefix = text
                    .unwrap_or_default()
                    .split(':')
                    .next()
                    .unwrap_or_default();
                // Count kinds, including an invalid id, without disclosing identifiers.
                if unknown_kinds.insert(
                    ring::digest::digest(&SHA256, prefix.as_bytes())
                        .as_ref()
                        .to_vec(),
                ) {
                    out.add(db, name, c, "unowned_secret_kind");
                }
            }
            if let Some(column) = cipher.get(c.as_str()) {
                if columns::verify(src, row, &columns, column, keys).is_err() {
                    out.add(db, name, c, "invalid_ciphertext");
                }
            } else if digest_input
                && matches!(
                    (name, c.as_str()),
                    ("tool_calls", "arguments_json" | "canonical_envelope")
                        | ("agent_topics", "source_context")
                )
                && !matches!(
                    cell,
                    rusqlite::types::ValueRef::Null | rusqlite::types::ValueRef::Text([])
                )
            {
                // Both agents.ts and wecom/module.ts write canonical JSON.
                match text.and_then(|s| serde_json::from_str(s).ok()) {
                    None => out.add(db, name, c, "unverifiable_json"),
                    Some(v) if core_domain::legacy_digest::has_non_ascii_sort_keys(&v) => {
                        out.add(db, name, c, "non_ascii_json_key")
                    }
                    Some(_) => {}
                }
            } else if name == "user_preferences"
                && c == "value_json"
                && row.get_ref("key").ok().and_then(|v| v.as_str().ok()) == Some("memory.reminders")
            {
                let Some(serde_json::Value::Object(v)) =
                    text.and_then(|s| serde_json::from_str(s).ok())
                else {
                    out.add(db, name, c, "invalid_json");
                    continue;
                };
                if let Some(enc) = v.get("encryptedInterests").filter(|v| !v.is_null())
                    && !enc
                        .as_str()
                        .is_some_and(|v| v.is_empty() || keys.is_some_and(|k| k.verify(v)))
                {
                    out.add(db, name, c, "invalid_ciphertext");
                }
            }
        }
    }
    Ok(())
}

/// Runs the full offline preflight blocker scan against a closed dual-DB
/// snapshot using already-loaded `Secrets`. Rejects if any blocking finding exists.
pub(in crate::import) fn verify_offline_blockers(
    core: &Path,
    runtime: &Path,
    journal: Option<&Path>,
    keys: &Secrets,
) -> Result<()> {
    let opts = Options {
        core: core.to_path_buf(),
        keys: PathBuf::new(),
        workspace: None,
        runtime: Some(runtime.to_path_buf()),
        journal: journal.map(Path::to_path_buf),
    };
    let findings = inspect(&opts, Some(keys));
    if findings.counts.is_empty() {
        return Ok(());
    }
    if findings
        .counts
        .keys()
        .any(|(_, _, _, code)| *code == "wal_present")
    {
        return Err(Error::WalPresent);
    }
    if findings
        .counts
        .keys()
        .any(|(_, _, _, code)| matches!(*code, "vault_key_unavailable" | "invalid_ciphertext"))
    {
        return Err(Error::Key);
    }
    if findings.counts.keys().any(|(_, _, _, code)| {
        matches!(
            *code,
            "unmapped_table"
                | "unmapped_column"
                | "missing_column"
                | "ambiguous_mapping"
                | "unsupported_table"
                | "unsupported_schema_version"
                | "unknown_domain_gap"
        )
    }) {
        return Err(Error::Unmapped);
    }
    Err(Error::Integrity)
}
