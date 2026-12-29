//! Read-only offline SQLite snapshot verification for `forward::audit`.
//!
//! Re-verifies manifest/file integrity, owner identity & generation binding,
//! catalog schema & mapping scope, SQLite integrity & foreign keys,
//! autoincrement sequences, local attachment reference metadata, ciphertext
//! metadata (via `Secrets::verify`), and privacy/forget-journal state without
//! modifying files or performing external network/OSS I/O.

use super::super::{
    Source,
    catalog::{self, Catalog, CdcTablesPolicy},
    progress,
    snapshot::{MANIFEST_FILENAME, MANIFEST_VERSION, SnapshotManifest},
    wire::{self, Failure},
};
use crate::import::{Column, Kind, ObjectLookup, Secrets};
use ring::digest::{Context, SHA256};
use rusqlite::{Connection, OpenFlags, types::ValueRef};
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs,
    io::Read,
    path::{Path, PathBuf},
};

const MANIFEST_KIND: &str = "forward_sqlite_snapshot";
const FORGET_JOURNAL_FILENAME: &str = "forget-journal.json";
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
const HASH_CHUNK_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SourceAuditReport {
    pub(super) legacy_schema_version: i64,
    pub(super) checked_tables: usize,
    pub(super) sequences_checked: usize,
    pub(super) attachment_refs_checked: u64,
    pub(super) ciphertexts_checked: u64,
}

struct PinnedFile {
    path: PathBuf,
    handle: same_file::Handle,
    length: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    changed: (i64, i64),
}

impl PinnedFile {
    fn open(path: &Path) -> wire::Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        let path = normalize_existing_path(path)?;
        let file = open_regular_nofollow(&path)?;
        let meta = file.metadata().map_err(|_| Failure::Source)?;
        let handle = same_file::Handle::from_file(file).map_err(|_| Failure::Source)?;
        Ok(Self {
            path,
            handle,
            length: meta.len(),
            modified: meta.modified().map_err(|_| Failure::Source)?,
            #[cfg(unix)]
            changed: (meta.ctime(), meta.ctime_nsec()),
        })
    }

    fn verify_unchanged(&self) -> wire::Result<()> {
        let current = Self::open(&self.path)?;
        if current.handle != self.handle
            || current.length != self.length
            || current.modified != self.modified
        {
            return Err(Failure::Integrity);
        }
        #[cfg(unix)]
        if current.changed != self.changed {
            return Err(Failure::Integrity);
        }
        Ok(())
    }

    fn sha256_and_len(&self) -> wire::Result<(u64, String)> {
        let mut file = open_regular_nofollow(&self.path)?;
        let mut ctx = Context::new(&SHA256);
        let mut buf = [0u8; HASH_CHUNK_BYTES];
        let mut total = 0u64;
        loop {
            let n = file.read(&mut buf).map_err(|_| Failure::Source)?;
            if n == 0 {
                break;
            }
            ctx.update(&buf[..n]);
            total = total.checked_add(n as u64).ok_or(Failure::Capacity)?;
        }
        self.verify_unchanged()?;
        Ok((total, hex_digest(ctx.finish().as_ref())?))
    }
}

fn hex_digest(bytes: &[u8]) -> wire::Result<String> {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        write!(out, "{b:02x}").map_err(|_| Failure::Integrity)?;
    }
    Ok(out)
}

fn normalize_existing_path(path: &Path) -> wire::Result<PathBuf> {
    let absolute = std::path::absolute(path).map_err(|_| Failure::Source)?;
    let name = absolute.file_name().ok_or(Failure::Source)?;
    let parent = absolute
        .parent()
        .ok_or(Failure::Source)?
        .canonicalize()
        .map_err(|_| Failure::Source)?;
    Ok(parent.join(name))
}

fn validate_snapshot_dir(dir: &Path) -> wire::Result<PathBuf> {
    let path = normalize_existing_path(dir)?;
    let meta = fs::symlink_metadata(&path).map_err(|_| Failure::Source)?;
    if !meta.is_dir() {
        return Err(Failure::Source);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(Failure::Source);
        }
    }
    Ok(path)
}

fn open_regular_nofollow(path: &Path) -> wire::Result<fs::File> {
    let meta = fs::symlink_metadata(path).map_err(|_| Failure::Source)?;
    if !meta.is_file() {
        return Err(Failure::Source);
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        if meta.file_attributes() & 0x400 != 0 {
            return Err(Failure::Source);
        }
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options.open(path).map_err(|_| Failure::Source)?;
    let opened_meta = file.metadata().map_err(|_| Failure::Source)?;
    if !opened_meta.is_file() {
        return Err(Failure::Source);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if opened_meta.file_attributes() & 0x400 != 0 {
            return Err(Failure::Source);
        }
    }
    Ok(file)
}

fn ensure_no_sidecars(db_path: &Path) -> wire::Result<()> {
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut side = db_path.as_os_str().to_owned();
        side.push(suffix);
        match fs::symlink_metadata(side) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(Failure::Integrity),
        }
    }
    Ok(())
}

fn immutable_sqlite_uri(path: &Path) -> wire::Result<String> {
    let mut uri = String::from("file:");
    #[cfg(windows)]
    let raw = {
        let s = path.to_str().ok_or(Failure::Source)?;
        let s = s.strip_prefix(r"\\?\").unwrap_or(s);
        if s.as_bytes().get(1) != Some(&b':') {
            return Err(Failure::Source);
        }
        uri.push('/');
        s.replace('\\', "/")
    };
    #[cfg(not(windows))]
    let raw = path.to_str().ok_or(Failure::Source)?;

    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || b"/:.-_~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            write!(uri, "%{byte:02X}").map_err(|_| Failure::Source)?;
        }
    }
    uri.push_str("?immutable=1");
    Ok(uri)
}

fn open_immutable_ro(path: &Path) -> wire::Result<Connection> {
    let uri = immutable_sqlite_uri(path)?;
    let conn = Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| Failure::Source)?;
    conn.execute_batch("PRAGMA query_only = ON; PRAGMA trusted_schema = OFF;")
        .map_err(|_| Failure::Source)?;
    Ok(conn)
}

fn read_manifest(dir: &Path) -> wire::Result<(PinnedFile, SnapshotManifest)> {
    let path = dir.join(MANIFEST_FILENAME);
    let pinned = PinnedFile::open(&path)?;
    if pinned.length == 0 || pinned.length > MAX_MANIFEST_BYTES {
        return Err(Failure::Integrity);
    }
    let mut bytes = Vec::with_capacity(pinned.length as usize);
    open_regular_nofollow(&pinned.path)?
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Failure::Source)?;
    if bytes.len() as u64 != pinned.length {
        return Err(Failure::Integrity);
    }
    pinned.verify_unchanged()?;
    let manifest: SnapshotManifest =
        serde_json::from_slice(&bytes).map_err(|_| Failure::Integrity)?;
    Ok((pinned, manifest))
}

fn verify_manifest_and_files(
    dir: &Path,
    batch: &wire::Batch,
) -> wire::Result<(PinnedFile, PinnedFile, PinnedFile, Option<PinnedFile>)> {
    let (manifest_pin, manifest) = read_manifest(dir)?;
    if manifest.version != MANIFEST_VERSION || manifest.kind != MANIFEST_KIND {
        return Err(Failure::Integrity);
    }
    if manifest.workspace_key != batch.binding.workspace_key
        || manifest.generation != batch.binding.generation
        || manifest.checkpoint != batch.checkpoint
    {
        return Err(Failure::Binding);
    }
    if manifest.core_file.filename != Source::Core.filename()
        || manifest.runtime_file.filename != Source::Runtime.filename()
        || !progress::valid_hex(&manifest.core_file.sha256, 64)
        || !progress::valid_hex(&manifest.runtime_file.sha256, 64)
    {
        return Err(Failure::Integrity);
    }

    let core_path = dir.join(Source::Core.filename());
    let runtime_path = dir.join(Source::Runtime.filename());
    ensure_no_sidecars(&core_path)?;
    ensure_no_sidecars(&runtime_path)?;

    let core_pin = PinnedFile::open(&core_path)?;
    let runtime_pin = PinnedFile::open(&runtime_path)?;

    let (core_len, core_sha) = core_pin.sha256_and_len()?;
    if core_len != manifest.core_file.bytes || core_sha != manifest.core_file.sha256 {
        return Err(Failure::Integrity);
    }
    let (runtime_len, runtime_sha) = runtime_pin.sha256_and_len()?;
    if runtime_len != manifest.runtime_file.bytes || runtime_sha != manifest.runtime_file.sha256 {
        return Err(Failure::Integrity);
    }

    let journal_path = dir.join(FORGET_JOURNAL_FILENAME);
    let journal_pin = if manifest.forget_journal.present {
        let expected_sha = manifest
            .forget_journal
            .sha256
            .as_deref()
            .filter(|s| progress::valid_hex(s, 64))
            .ok_or(Failure::Privacy)?;
        let pin = PinnedFile::open(&journal_path).map_err(|_| Failure::Privacy)?;
        let (_, actual_sha) = pin.sha256_and_len().map_err(|_| Failure::Privacy)?;
        if actual_sha != expected_sha {
            return Err(Failure::Privacy);
        }
        Some(pin)
    } else {
        if manifest.forget_journal.sha256.is_some() {
            return Err(Failure::Privacy);
        }
        match fs::symlink_metadata(&journal_path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            _ => return Err(Failure::Privacy),
        }
    };

    Ok((manifest_pin, core_pin, runtime_pin, journal_pin))
}

fn verify_sqlite_integrity_and_fks(conn: &Connection) -> wire::Result<()> {
    let mut stmt = conn
        .prepare("PRAGMA main.integrity_check")
        .map_err(|_| Failure::Source)?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|_| Failure::Source)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|_| Failure::Source)?;
    if rows.len() != 1 || rows[0] != "ok" {
        return Err(Failure::Integrity);
    }

    let mut fk = conn
        .prepare("PRAGMA main.foreign_key_check")
        .map_err(|_| Failure::Source)?;
    let mut orphans = fk.query([]).map_err(|_| Failure::Source)?;
    if orphans.next().map_err(|_| Failure::Source)?.is_some() {
        return Err(Failure::Integrity);
    }
    Ok(())
}

fn verify_no_residual_cdc_triggers(conn: &Connection) -> wire::Result<()> {
    let residual: i64 = conn
        .query_row(
            "SELECT count(*) FROM main.sqlite_master
             WHERE type = 'trigger' AND name GLOB '__nex_cdc_*'",
            [],
            |row| row.get(0),
        )
        .map_err(|_| Failure::Source)?;
    if residual != 0 {
        return Err(Failure::Schema);
    }
    Ok(())
}

fn verify_owner_identity(core: &Connection, expected_workspace_key: &str) -> wire::Result<()> {
    let mut stmt = core
        .prepare(
            "SELECT e.issuer, e.subject
             FROM main.identity_provider p
             JOIN main.external_identities e
               ON p.external_identity_id = e.id AND e.issuer = p.base_url
             JOIN main.workspaces w ON w.owner_user_id = e.user_id
             JOIN main.users u ON u.id = w.owner_user_id
             JOIN main.memberships m ON m.user_id = u.id AND m.workspace_id = w.id
             WHERE p.id = 1 AND p.connected = 1
               AND e.status = 'active' AND e.revoked_at IS NULL
               AND w.id = 'personal' AND w.status = 'active'
               AND u.status = 'active' AND u.id = 'local-owner'
               AND m.status = 'active'",
        )
        .map_err(|_| Failure::Binding)?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|_| Failure::Binding)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|_| Failure::Binding)?;
    if rows.len() != 1 {
        return Err(Failure::Binding);
    }
    let (issuer, subject) = &rows[0];
    let derived = progress::derive_workspace_key(issuer, subject).map_err(|_| Failure::Binding)?;
    if issuer != core_domain::site::config::ISSUER || derived != expected_workspace_key {
        return Err(Failure::Binding);
    }

    let has_deleted_subjects: bool = core
        .query_row(
            "SELECT EXISTS(
                SELECT 1 FROM pragma_table_list
                WHERE schema = 'main' AND type = 'table' AND name = 'deleted_subjects'
            )",
            [],
            |row| row.get(0),
        )
        .map_err(|_| Failure::Source)?;
    if has_deleted_subjects {
        let deleted: bool = core
            .query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM main.deleted_subjects
                    WHERE issuer = ?1 AND subject = ?2
                )",
                rusqlite::params![issuer, subject],
                |row| row.get(0),
            )
            .map_err(|_| Failure::Source)?;
        if deleted {
            return Err(Failure::Privacy);
        }
    }
    Ok(())
}

fn quote_ident(name: &str) -> wire::Result<String> {
    if name.is_empty() || name.contains('\0') {
        return Err(Failure::Schema);
    }
    Ok(format!("\"{}\"", name.replace('"', "\"\"")))
}

fn verify_sequences(conn: &Connection, catalog: &Catalog, source: Source) -> wire::Result<usize> {
    let has_seq: bool = conn
        .query_row(
            "SELECT EXISTS(
                SELECT 1 FROM main.sqlite_master
                WHERE type = 'table' AND name = 'sqlite_sequence'
            )",
            [],
            |row| row.get(0),
        )
        .map_err(|_| Failure::Source)?;
    if !has_seq {
        return Ok(0);
    }

    let mut stmt = conn
        .prepare("SELECT name, seq FROM main.sqlite_sequence ORDER BY name")
        .map_err(|_| Failure::Source)?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })
        .map_err(|_| Failure::Source)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|_| Failure::Source)?;

    let mut checked = 0usize;
    for (table_name, seq) in rows {
        if seq < 0 {
            return Err(Failure::Integrity);
        }
        let Some(entry) = catalog.get(source, &table_name) else {
            return Err(Failure::Schema);
        };
        if entry.expected_kind != catalog::SourceTableKind::Table {
            return Err(Failure::Integrity);
        }
        let max_rowid: i64 = conn
            .query_row(
                &format!(
                    "SELECT coalesce(max(rowid), 0) FROM main.{}",
                    quote_ident(&table_name)?
                ),
                [],
                |row| row.get(0),
            )
            .map_err(|_| Failure::Integrity)?;
        if seq < max_rowid {
            return Err(Failure::Integrity);
        }
        checked = checked.checked_add(1).ok_or(Failure::Capacity)?;
    }
    Ok(checked)
}

fn valid_object_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 1024
        && key.trim() == key
        && !key.chars().any(char::is_control)
        && !key.split('/').any(|seg| seg == "..")
}

fn valid_object_digest(digest: &str, envelope: bool) -> bool {
    if envelope {
        !digest.is_empty()
            && digest.len() <= 256
            && digest.trim() == digest
            && !digest.chars().any(char::is_control)
    } else {
        digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())
    }
}

fn verify_attachment_objects_metadata(core: &Connection) -> wire::Result<u64> {
    let mut stmt = core
        .prepare("SELECT attachment_id, object_key, ciphertext_hash FROM main.attachment_objects")
        .map_err(|_| Failure::Source)?;
    let mut rows = stmt.query([]).map_err(|_| Failure::Source)?;
    let mut checked = 0u64;
    while let Some(row) = rows.next().map_err(|_| Failure::Source)? {
        let attachment_id = row
            .get_ref(0)
            .map_err(|_| Failure::Integrity)?
            .as_str()
            .map_err(|_| Failure::Integrity)?;
        let object_key = row
            .get_ref(1)
            .map_err(|_| Failure::Integrity)?
            .as_str()
            .map_err(|_| Failure::Integrity)?;
        let ciphertext_hash = row
            .get_ref(2)
            .map_err(|_| Failure::Integrity)?
            .as_str()
            .map_err(|_| Failure::Integrity)?;

        if attachment_id.trim().is_empty()
            || !valid_object_key(object_key)
            || !valid_object_digest(ciphertext_hash, false)
        {
            return Err(Failure::Integrity);
        }
        checked = checked.checked_add(1).ok_or(Failure::Capacity)?;
    }
    Ok(checked)
}

fn collect_encrypted_columns(catalog: &Catalog, table: &str) -> BTreeMap<&'static str, Column> {
    let mut cols: BTreeMap<&'static str, Column> = catalog
        .mappings(Source::Core, table)
        .iter()
        .flat_map(|m| m.columns)
        .filter(|c| c.kind.encrypted())
        .map(|c| (c.source, *c))
        .collect();

    // Mirror preflight ciphertext metadata rules for omitted/non-direct tables.
    let (required, optional): (&[&'static str], &[&'static str]) = match table {
        "bot_custom_avatars" | "image_models" => (&["ciphertext"], &[]),
        "cli_agent_conversation" | "cli_agent_items" | "cli_agent_outbox" | "cli_team_mail" => {
            (&["body"], &[])
        }
        "cli_agent_notes" => (&["content"], &[]),
        "cli_agent_pastes" => (&["layout"], &[]),
        "cli_agent_requests" => (&["summary_json"], &["options_json", "decision_json"]),
        "cli_agent_summaries" => (&[], &["summary_json"]),
        "cli_agent_turns" => (&["digest_json"], &[]),
        "cli_agent_workbench" => (&[], &["pending_handoff_json"]),
        "cli_team_tasks" => (&["spec"], &["result"]),
        "cli_team_reviews" => (&[], &["decision_reason"]),
        "cli_team_workers" => (&[], &["progress_note"]),
        "cli_team_dispatches" => (&[], &["followup_spec", "review_result"]),
        "cli_team_runs" => (&[], &["summary"]),
        "matter_lookups" => (&["query"], &[]),
        "personal_connector_monitors" => (&[], &["secret_enc"]),
        "personal_feishu_apps" => (&["app_secret"], &["user_token"]),
        "personal_wecom_apps" => (&["bot_secret"], &["bind_code"]),
        "stock_finance_bindings" => (&["lease"], &["renewal"]),
        "stock_finance_sessions" => (&["lease"], &[]),
        "external_bots" => (&[], &["wake_secret_enc", "pending_secret_enc"]),
        "library_drafts" | "cli_agent_translations" => (&[], &["ciphertext"]),
        "personal_connectors" => (&[], &["credential"]),
        _ => (&[], &[]),
    };
    for &col_name in required {
        cols.entry(col_name)
            .or_insert_with(|| Column::new(col_name, Kind::Ciphertext));
    }
    for &col_name in optional {
        cols.entry(col_name).or_insert_with(|| Column {
            nullable: true,
            ..Column::new(col_name, Kind::Ciphertext)
        });
    }
    if matches!(table, "chat_attachments" | "cli_agent_images") {
        let chat = table == "chat_attachments";
        cols.insert(
            "ciphertext",
            Column {
                envelope_prefix: (!chat).then_some("oss-gcm-v1:"),
                ..Column::new(
                    "ciphertext",
                    Kind::OffloadableCiphertext {
                        object_key: "object_key",
                        ciphertext_hash: "ciphertext_hash",
                        lookup: chat.then_some(ObjectLookup {
                            table: "attachment_objects",
                            local_key: "id",
                            foreign_key: "attachment_id",
                        }),
                    },
                )
            },
        );
    }
    cols
}

fn verify_offloaded_ref(
    core: &Connection,
    row: &rusqlite::Row<'_>,
    base_idx: usize,
    kind: Kind,
    envelope: bool,
) -> wire::Result<()> {
    let Kind::OffloadableCiphertext {
        object_key,
        ciphertext_hash,
        lookup,
    } = kind
    else {
        return Err(Failure::Integrity);
    };
    match lookup {
        Some(link) => {
            let local_val = row
                .get_ref(base_idx)
                .map_err(|_| Failure::Integrity)?
                .as_str()
                .map_err(|_| Failure::Integrity)?;
            let found: Option<(String, String)> = core
                .query_row(
                    &format!(
                        "SELECT {}, {} FROM main.{} WHERE {} = ?1",
                        quote_ident(object_key)?,
                        quote_ident(ciphertext_hash)?,
                        quote_ident(link.table)?,
                        quote_ident(link.foreign_key)?,
                    ),
                    [local_val],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .map(Some)
                .or_else(|e| match e {
                    rusqlite::Error::QueryReturnedNoRows => Ok(None),
                    _ => Err(Failure::Source),
                })?;
            let (key, digest) = found.ok_or(Failure::Integrity)?;
            if !valid_object_key(&key) || !valid_object_digest(&digest, envelope) {
                return Err(Failure::Integrity);
            }
            Ok(())
        }
        None => {
            let key = row
                .get_ref(base_idx)
                .map_err(|_| Failure::Integrity)?
                .as_str()
                .map_err(|_| Failure::Integrity)?;
            let digest = row
                .get_ref(base_idx + 1)
                .map_err(|_| Failure::Integrity)?
                .as_str()
                .map_err(|_| Failure::Integrity)?;
            if !valid_object_key(key) || !valid_object_digest(digest, envelope) {
                return Err(Failure::Integrity);
            }
            Ok(())
        }
    }
}

fn verify_ciphertexts_and_attachment_refs(
    core: &Connection,
    catalog: &Catalog,
    secrets: &Secrets,
) -> wire::Result<(u64, u64)> {
    let mut attachment_refs_checked = verify_attachment_objects_metadata(core)?;
    let mut ciphertexts_checked = 0u64;

    for entry in catalog.entries(Source::Core) {
        if entry.expected_kind != catalog::SourceTableKind::Table {
            continue;
        }
        let encrypted = collect_encrypted_columns(catalog, entry.table);
        if encrypted.is_empty() {
            continue;
        }
        for column in encrypted.values() {
            let mut select_cols = vec![quote_ident(column.source)?];
            if let Kind::OffloadableCiphertext {
                object_key,
                ciphertext_hash,
                lookup,
            } = column.kind
            {
                match lookup {
                    Some(link) => select_cols.push(quote_ident(link.local_key)?),
                    None => {
                        select_cols.push(quote_ident(object_key)?);
                        select_cols.push(quote_ident(ciphertext_hash)?);
                    }
                }
            }
            let sql = format!(
                "SELECT {} FROM main.{}",
                select_cols.join(", "),
                quote_ident(entry.table)?
            );
            let mut stmt = core.prepare(&sql).map_err(|_| Failure::Source)?;
            let mut rows = stmt.query([]).map_err(|_| Failure::Source)?;
            while let Some(row) = rows.next().map_err(|_| Failure::Source)? {
                match row.get_ref(0).map_err(|_| Failure::Integrity)? {
                    ValueRef::Null if column.nullable => {}
                    ValueRef::Text(bytes) => {
                        let s = std::str::from_utf8(bytes).map_err(|_| Failure::Integrity)?;
                        if s.is_empty() {
                            match column.kind {
                                Kind::OptionalCiphertext => {}
                                Kind::OffloadableCiphertext { .. } => {
                                    verify_offloaded_ref(core, row, 1, column.kind, false)?;
                                    attachment_refs_checked = attachment_refs_checked
                                        .checked_add(1)
                                        .ok_or(Failure::Capacity)?;
                                }
                                _ => return Err(Failure::Integrity),
                            }
                        } else {
                            let wrapped = column
                                .envelope_prefix
                                .and_then(|prefix| s.strip_prefix(prefix));
                            if !secrets.verify(wrapped.unwrap_or(s)) {
                                return Err(Failure::Integrity);
                            }
                            if wrapped.is_some() {
                                verify_offloaded_ref(core, row, 1, column.kind, true)?;
                                attachment_refs_checked = attachment_refs_checked
                                    .checked_add(1)
                                    .ok_or(Failure::Capacity)?;
                            }
                            ciphertexts_checked = ciphertexts_checked
                                .checked_add(1)
                                .ok_or(Failure::Capacity)?;
                        }
                    }
                    _ => return Err(Failure::Integrity),
                }
            }
        }
    }

    Ok((attachment_refs_checked, ciphertexts_checked))
}

fn verify_privacy_and_forget(core: &Connection, dir: &Path, secrets: &Secrets) -> wire::Result<()> {
    crate::import::verify_forget_state(core, dir, Some(secrets)).map_err(|_| Failure::Privacy)?;

    let has_rules: bool = core
        .query_row(
            "SELECT EXISTS(
                SELECT 1 FROM pragma_table_list
                WHERE schema = 'main' AND type = 'table' AND name = 'memory_forget_rules'
            )",
            [],
            |row| row.get(0),
        )
        .map_err(|_| Failure::Source)?;
    if has_rules {
        let incomplete: i64 = core
            .query_row(
                "SELECT count(*) FROM main.memory_forget_rules
                 WHERE status <> 'completed' OR completed_at IS NULL",
                [],
                |row| row.get(0),
            )
            .map_err(|_| Failure::Privacy)?;
        if incomplete != 0 {
            return Err(Failure::Privacy);
        }
    }
    Ok(())
}

/// Performs complete read-only offline snapshot verification before any PG I/O.
/// All SQLite connections are closed and pinned files re-checked before return.
pub(super) fn verify_offline_snapshot(
    dir: &Path,
    batch: &wire::Batch,
    secrets: &Secrets,
) -> wire::Result<SourceAuditReport> {
    let dir = validate_snapshot_dir(dir)?;
    let (manifest_pin, core_pin, runtime_pin, journal_pin) =
        verify_manifest_and_files(&dir, batch)?;

    let catalog = Catalog::production().map_err(|_| Failure::Schema)?;

    let core = open_immutable_ro(&core_pin.path)?;
    let runtime = open_immutable_ro(&runtime_pin.path)?;

    // 1. Identity & generation binding.
    verify_owner_identity(&core, &batch.binding.workspace_key)?;

    // 2. Catalog schema & mapping scope (offline snapshots must have CDC stripped).
    let core_schema = catalog
        .audit_connection(&core, Source::Core, CdcTablesPolicy::Forbidden)
        .map_err(|_| Failure::Schema)?;
    if !core_schema.is_ok() {
        return Err(Failure::Schema);
    }
    let runtime_schema = catalog
        .audit_connection(&runtime, Source::Runtime, CdcTablesPolicy::Forbidden)
        .map_err(|_| Failure::Schema)?;
    if !runtime_schema.is_ok() {
        return Err(Failure::Schema);
    }
    verify_no_residual_cdc_triggers(&core)?;
    verify_no_residual_cdc_triggers(&runtime)?;
    let legacy_schema_version = core_schema.schema_version.ok_or(Failure::Schema)?;

    // 3. SQLite structural integrity and foreign keys.
    verify_sqlite_integrity_and_fks(&core)?;
    verify_sqlite_integrity_and_fks(&runtime)?;

    // 4. Autoincrement sequences.
    let core_seqs = verify_sequences(&core, &catalog, Source::Core)?;
    let runtime_seqs = verify_sequences(&runtime, &catalog, Source::Runtime)?;
    let sequences_checked = core_seqs
        .checked_add(runtime_seqs)
        .ok_or(Failure::Capacity)?;

    // 5. Local attachment reference metadata & AEAD ciphertext verification (no external I/O).
    let (attachment_refs_checked, ciphertexts_checked) =
        verify_ciphertexts_and_attachment_refs(&core, &catalog, secrets)?;

    // 6. Privacy & forget-journal consistency.
    verify_privacy_and_forget(&core, &dir, secrets)?;

    // Close both read-only SQLite handles strictly before any PG network I/O.
    core.close().map_err(|_| Failure::Source)?;
    runtime.close().map_err(|_| Failure::Source)?;

    // Anti-TOCTOU: confirm snapshot files were not swapped or altered during inspection.
    manifest_pin.verify_unchanged()?;
    core_pin.verify_unchanged()?;
    runtime_pin.verify_unchanged()?;
    if let Some(pin) = journal_pin {
        pin.verify_unchanged().map_err(|_| Failure::Privacy)?;
    }

    let checked_tables = core_schema
        .checked_tables
        .checked_add(runtime_schema.checked_tables)
        .ok_or(Failure::Capacity)?;

    Ok(SourceAuditReport {
        legacy_schema_version,
        checked_tables,
        sequences_checked,
        attachment_refs_checked,
        ciphertexts_checked,
    })
}
