//! Read only the closed backup and its encrypted journal. Never report values.
use super::*;
use source::Source;
use std::{fs, io::Read, path::PathBuf};

mod columns;
#[cfg(test)]
mod tests;

#[derive(Default)]
struct Findings {
    counts: BTreeMap<(&'static str, String, String, &'static str), u64>,
    schema_version: Option<i64>,
}

impl Findings {
    fn add(&mut self, db: &'static str, table: &str, column: &str, code: &'static str) {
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
            .or_default() += 1;
    }

    fn output(&self) -> serde_json::Value {
        let checks: Vec<_> = self.counts.iter().map(|((db, table, column, code), count)| {
            serde_json::json!({"db":db, "table":table, "column":column, "check":code, "count":count})
        }).collect();
        serde_json::json!({"schema_version":self.schema_version, "blockers":checks})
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
        for arg in tail.chunks(2) {
            let [flag, value] = arg else { return None };
            match flag.to_str()? {
                "--workspace" if opts.workspace.is_none() => {
                    opts.workspace = Some(value.to_str()?.to_owned())
                }
                "--runtime" if opts.runtime.is_none() => opts.runtime = Some(value.into()),
                "--journal" if opts.journal.is_none() => opts.journal = Some(value.into()),
                _ => return None,
            }
        }
        Some(opts)
    }
}

pub(super) fn command(args: &[OsString]) -> ExitCode {
    let Some(opts) = Options::parse(args) else {
        eprintln!(
            "core-admin preflight <core.db> <vault-dir> [--workspace <directory-name>] [--runtime <runtime.db>] [--journal <forget-journal.json>]"
        );
        return ExitCode::FAILURE;
    };
    let keys = Secrets::load(&opts.keys, opts.workspace.as_deref()).ok();
    let findings = inspect(&opts, keys.as_ref());
    println!("{}", findings.output());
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
    if scan("core", &opts.core, opts, keys, &mut out).is_err() {
        out.add("core", "_", "_", "invalid_snapshot");
    }
    let runtime = opts
        .runtime
        .clone()
        .unwrap_or_else(|| opts.core.with_file_name("runtime.db"));
    if (opts.runtime.is_some() || runtime.try_exists().unwrap_or(true))
        && scan("runtime", &runtime, opts, keys, &mut out).is_err()
    {
        out.add("runtime", "_", "_", "invalid_snapshot");
    }
    out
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
    if db == "core" && journal(&src, opts, keys, out).is_err() {
        out.add(db, "forget_journal", "_", "invalid_journal");
    }
    if fingerprint != source::fingerprint(path)? {
        out.add(db, "_", "_", "snapshot_changed");
    }
    Ok(())
}

fn journal(src: &Source, opts: &Options, keys: Option<&Secrets>, out: &mut Findings) -> Result<()> {
    let path = opts
        .journal
        .clone()
        .unwrap_or_else(|| opts.core.with_file_name("forget-journal.json"));
    if opts.journal.is_none()
        && let Err(e) = fs::symlink_metadata(&path)
        && e.kind() == std::io::ErrorKind::NotFound
    {
        return Ok(());
    }
    let mut encrypted = String::new();
    source::regular_file(&path)?.read_to_string(&mut encrypted)?;
    // memory-privacy.ts keeps completed tombstones permanently. Only unfinished
    // or missing rules require action. Never deserialize or emit the plan body.
    let ids = keys.ok_or(Error::Key)?.journal_ids(&encrypted)?;
    let exists=src.0.prepare("SELECT 1 FROM pragma_table_list WHERE schema='main' AND type='table' AND name='memory_forget_rules'")?.exists([])?;
    for id in ids {
        if !exists
            || !src
                .0
                .prepare_cached(
                    "SELECT 1 FROM memory_forget_rules WHERE id=? AND status='completed'",
                )?
                .exists([id])?
        {
            out.add("core", "forget_journal", "id", "unfinished_forget");
        }
    }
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
        match source::migration_version(&src.0) {
            Ok(version) if db == "core" => out.schema_version = Some(version),
            Ok(_) => (),
            Err(_) => out.add(db, name, "version", "unsupported_schema_version"),
        }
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
    // json_tree examines duplicate object keys too, including escaped characters.
    let mut unicode=src.0.prepare_cached("SELECT CASE WHEN json_valid(?1) THEN EXISTS(
        SELECT 1 FROM json_tree(?1) WHERE typeof(key)='text' AND length(CAST(key AS BLOB))>length(key)
        ) ELSE 0 END")?;
    let mut unknown_kinds = BTreeSet::new();
    while let Some(row) = rows.next()? {
        for (index, c) in columns.iter().enumerate() {
            let cell = row.get_ref(index)?;
            let text = cell.as_str().ok();
            if let Some(code) =
                columns::blocker(name, c, text, cell == rusqlite::types::ValueRef::Null)
            {
                out.add(db, name, c, code);
            }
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
            } else if let Some(s) = text
                && s.trim_start().starts_with(['{', '['])
            {
                if unicode.query_row([s], |r| r.get::<_, bool>(0))? {
                    out.add(db, name, c, "non_ascii_json_key");
                }
                if name == "user_preferences"
                    && c == "value_json"
                    && row.get_ref("key")?.as_str().ok() == Some("memory.reminders")
                    && let Ok(v) = serde_json::from_str::<serde_json::Value>(s)
                    && let Some(enc) = v.get("encryptedInterests").filter(|v| !v.is_null())
                    && !enc
                        .as_str()
                        .is_some_and(|v| keys.is_some_and(|k| k.verify(v)))
                {
                    out.add(db, name, c, "invalid_ciphertext");
                }
            }
        }
    }
    Ok(())
}
