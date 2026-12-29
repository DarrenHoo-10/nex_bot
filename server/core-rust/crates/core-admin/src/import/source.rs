use super::*;
use crate::mapping::conversations::sessions::GroupPrivacy;
use ring::digest::{Context, SHA256};
use rusqlite::{Connection, OpenFlags, params_from_iter};
use std::{
    collections::BTreeSet,
    fs,
    io::Read,
    path::{Path, PathBuf},
};

fn normalized(path: &Path) -> Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    let name = absolute.file_name().ok_or(Error::Source)?;
    Ok(absolute
        .parent()
        .ok_or(Error::Source)?
        .canonicalize()?
        .join(name))
}

pub(super) fn regular_file(path: &Path) -> Result<fs::File> {
    let path = normalized(path)?;
    let meta = fs::symlink_metadata(&path)?;
    if !meta.is_file() {
        return Err(Error::Source);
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
            return Err(Error::Source);
        }
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(Error::Source);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if file.metadata()?.file_attributes() & 0x400 != 0 {
            return Err(Error::Source);
        }
    }
    Ok(file)
}

fn closed_snapshot(path: &Path) -> Result<PathBuf> {
    // Input is a closed Backup API copy, never an active source or a raw
    // main file with unapplied frames. Do not open, truncate or remove its WAL.
    let path = normalized(path)?;
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut side = path.as_os_str().to_owned();
        side.push(suffix);
        match fs::symlink_metadata(side) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Ok(_) if suffix == "-wal" => return Err(Error::WalPresent),
            _ => return Err(Error::Source),
        }
    }
    Ok(path)
}

// Do not let URI delimiters in file names change SQLite's open options.
// A clean WAL-mode main file still has header bytes 2/2. Without immutable
// even a read-only open can create a fresh -shm and -wal on disk.
fn immutable_uri(path: &Path) -> Result<String> {
    let mut uri = String::from("file:");
    #[cfg(windows)]
    let path = {
        let s = path.to_str().ok_or(Error::Source)?;
        let s = s.strip_prefix(r"\\?\").unwrap_or(s);
        if s.as_bytes().get(1) != Some(&b':') {
            return Err(Error::Source);
        }
        uri.push('/');
        s.replace('\\', "/")
    };
    #[cfg(not(windows))]
    let path = path.to_str().ok_or(Error::Source)?;
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"/:.-_~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            use std::fmt::Write;
            write!(uri, "%{byte:02X}").map_err(|_| Error::Source)?;
        }
    }
    uri.push_str("?immutable=1");
    Ok(uri)
}

/// Hold the file used for hashing until SQLite has opened the name. Handle
/// identity compares device/inode on Unix and volume/file index on Windows.
pub(super) struct Pinned {
    handle: same_file::Handle,
    length: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    changed: (i64, i64),
}
impl Pinned {
    pub(super) fn open(path: &Path) -> Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        let file = regular_file(path)?;
        let meta = file.metadata()?;
        Ok(Self {
            handle: same_file::Handle::from_file(file)?,
            length: meta.len(),
            modified: meta.modified()?,
            #[cfg(unix)]
            changed: (meta.ctime(), meta.ctime_nsec()),
        })
    }
    pub(super) fn file(&self) -> &fs::File {
        self.handle.as_file()
    }
    pub(super) fn check(&self, path: &Path) -> Result<()> {
        let current = Self::open(path)?;
        if current.handle != self.handle
            || current.length != self.length
            || current.modified != self.modified
        {
            return Err(Error::Integrity);
        }
        #[cfg(unix)]
        if current.changed != self.changed {
            return Err(Error::Integrity);
        }
        Ok(())
    }
}

pub(super) fn fingerprint(path: &Path) -> Result<Vec<u8>> {
    let path = closed_snapshot(path)?;
    let file = Pinned::open(&path)?;
    let hash = hash_file(file.file())?;
    file.check(&path)?;
    Ok(hash)
}

fn hash_file(mut file: &fs::File) -> Result<Vec<u8>> {
    let mut hash = Context::new(&SHA256);
    let mut buf = [0; 65536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(hash.finish().as_ref().to_vec())
}

pub(super) struct Source(pub(super) Connection, parents::Predicates, GroupPrivacy);

pub(super) fn cell(value: rusqlite::types::ValueRef<'_>) -> Result<Value> {
    match value {
        rusqlite::types::ValueRef::Text(raw) => std::str::from_utf8(raw)
            .map(|s| Value::Text(s.to_owned()))
            .map_err(|_| Error::Invalid),
        value => Ok(Value::from(value)),
    }
}

// SQLite migration 143 changes team limits and adds a mail index. Neither
// changes the projection. Reassess mappings before raising this ceiling.
pub(super) const MAX_LEGACY_VERSION: i64 = 143;

pub(super) fn migration_version(db: &Connection) -> Result<i64> {
    db.query_row(
        "SELECT max(version) FROM main.schema_migrations
         HAVING max(version)=?1 AND count(*) FILTER (
             WHERE typeof(version)<>'integer' OR version NOT BETWEEN 1 AND ?1
         )=0",
        [MAX_LEGACY_VERSION],
        |row| row.get(0),
    )
    .map_err(|_| Error::InvalidSource {
        table: "schema_migrations",
        column: "version",
    })
}
#[derive(Clone, Copy, Default)]
pub(super) struct Route {
    pub accepted: bool,
    pub absent: bool,
    pub missing_parent: bool,
}
pub(super) struct Page {
    pub routes: Vec<Route>,
    pub carried_unknown: Vec<Option<i64>>,
    pub rows: Vec<Vec<Value>>,
    pub last: Vec<Value>,
    pub hash: Vec<u8>,
    pub scanned: u64,
    pub absent_ciphertext_rows: u64,
}

impl Mapping {
    pub(super) fn inputs(&self) -> Vec<&'static str> {
        self.columns
            .iter()
            .filter(|c| c.derive.is_none())
            .map(|c| c.source)
            .chain(self.ignored.iter().copied())
            .collect()
    }
}

impl Source {
    pub(super) fn reader(path: &Path) -> Result<Self> {
        let path = closed_snapshot(path)?;
        let pin = Pinned::open(&path)?;
        let db = Connection::open_with_flags(
            immutable_uri(&path)?,
            OpenFlags::SQLITE_OPEN_URI
                | OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        pin.check(&path)?;
        db.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; BEGIN")?;
        if db.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))? != "ok" {
            return Err(Error::Integrity);
        }
        Ok(Self(db, BTreeMap::new(), GroupPrivacy::default()))
    }

    pub(super) fn inspected(path: &Path, tables: &[Mapping]) -> Result<(Self, Vec<u8>)> {
        let path = closed_snapshot(path)?;
        let pin = Pinned::open(&path)?;
        let digest = hash_file(pin.file())?;
        let db = Self::open(&path, tables)?;
        pin.check(&path)?;
        Ok((db, digest))
    }

    pub fn open(path: &Path, tables: &[Mapping]) -> Result<Self> {
        let Self(db, ..) = Self::reader(path)?;
        if db.prepare("PRAGMA foreign_key_check")?.exists([])? {
            return Err(Error::Integrity);
        }
        let names=db.prepare("SELECT name,type FROM pragma_table_list WHERE schema='main' AND type<>'view' AND name NOT GLOB 'sqlite_*'")?
            .query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?
            .collect::<rusqlite::Result<std::collections::BTreeMap<_,_>>>()?;
        let declared: BTreeSet<_> = tables.iter().map(|m| m.source).collect();
        if tables.is_empty() || !names.keys().map(String::as_str).eq(declared) {
            return Err(Error::Unmapped);
        }
        // Check before Skip. Partial snapshots and runtime.db have no ledger.
        if names.contains_key("schema_migrations") {
            migration_version(&db)?;
        }
        for m in tables {
            ident(m.source)?;
            if names[m.source] != "table" && m.disposition != Disposition::Rebuild {
                return Err(Error::Mapping);
            }
            if tables.iter().filter(|n| n.source == m.source).count() > 1
                && m.disposition != Disposition::Split
            {
                return Err(Error::Mapping);
            }
            if m.omitted() {
                if !m.target.is_empty() || !m.columns.is_empty() || !m.keys.is_empty() {
                    return Err(Error::Mapping);
                }
                continue;
            }
            m.table()?;
            let mut fields = BTreeSet::new();
            for c in m.columns {
                ident(c.target)?;
                if let Some(prefix) = c.envelope_prefix
                    && (!matches!(c.kind, Kind::OffloadableCiphertext { .. })
                        || prefix != "oss-gcm-v1:")
                {
                    return Err(Error::Mapping);
                }
                if let Kind::OffloadableCiphertext {
                    object_key,
                    ciphertext_hash,
                    lookup,
                } = c.kind
                {
                    ident(object_key)?;
                    ident(ciphertext_hash)?;
                    if object_key == ciphertext_hash {
                        return Err(Error::Mapping);
                    }
                    let owner = if let Some(link) = lookup {
                        ident(link.table)?;
                        ident(link.local_key)?;
                        ident(link.foreign_key)?;
                        if names.get(link.table).is_none_or(|kind| kind != "table")
                            || m.index(link.local_key).is_err()
                        {
                            return Err(Error::Mapping);
                        }
                        tables
                            .iter()
                            .find(|candidate| {
                                candidate.source == link.table
                                    && !candidate.omitted()
                                    && candidate.index(link.foreign_key).is_ok()
                                    && candidate.index(object_key).is_ok()
                                    && candidate.index(ciphertext_hash).is_ok()
                            })
                            .ok_or(Error::Mapping)?
                    } else {
                        m
                    };
                    owner.index(object_key)?;
                    owner.index(ciphertext_hash)?;
                }
                if !fields.insert(c.target)
                    || matches!(c.target, "wid" | "__pos")
                    || (c.kind.encrypted() && (c.convert.is_some() || c.derive.is_some()))
                    || (c.derive.is_some() && (!c.source.is_empty() || c.convert.is_some()))
                {
                    return Err(Error::Mapping);
                }
            }
            for &name in m.defaults {
                ident(name)?;
                if !fields.insert(name) || name == "wid" {
                    return Err(Error::Mapping);
                }
            }
            let schema = db
                .prepare("SELECT name,pk FROM pragma_table_xinfo(?) ORDER BY pk")?
                .query_map([m.source], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut keys: Vec<_> = schema
                .iter()
                .filter(|(_, n)| *n > 0)
                .map(|(name, _)| name.as_str())
                .collect();
            let mut expected: BTreeSet<_> = schema.iter().map(|(name, _)| name.as_str()).collect();
            let inputs = m.inputs();
            // A quoted unknown SQLite identifier can become a string literal.
            // Check physical availability before building the SELECT or MAX.
            if keys.is_empty() || inputs.iter().any(|s| s.eq_ignore_ascii_case("rowid")) {
                let without_rowid: bool = db.query_row(
                    "SELECT wr FROM pragma_table_list WHERE schema='main' AND name=?",
                    [m.source],
                    |r| r.get(0),
                )?;
                if without_rowid || expected.iter().any(|k| k.eq_ignore_ascii_case("rowid")) {
                    return Err(Error::Mapping);
                }
                expected.insert("rowid");
                if keys.is_empty() {
                    keys.push("rowid");
                }
            }
            for name in &inputs {
                ident(name)?;
            }
            if expected.len() != inputs.len()
                || expected != inputs.into_iter().collect()
                || keys != m.keys
                || m.columns
                    .iter()
                    .any(|c| c.target == "legacy_seq" && Some(c.source) != m.sequence_source())
                || m.sequence_source().is_some_and(|name| {
                    !m.columns.iter().any(|c| {
                        c.source == name
                            && matches!(c.kind, Kind::Integer | Kind::InternalI64)
                            && !c.nullable
                            && c.convert.is_none()
                            && c.derive.is_none()
                    })
                })
            {
                return Err(Error::Mapping);
            }
        }
        let predicates = parents::prepare(&db, tables)?;
        let privacy = GroupPrivacy::read(&db, tables)?;
        Ok(Self(db, predicates, privacy))
    }

    pub fn pages(&mut self, m: &Mapping, plan: &Plan<'_>) -> impl Iterator<Item = Result<Page>> {
        let mut after = Vec::new();
        std::iter::from_fn(move || {
            match self.page(m, &after, plan.chunk_size.into(), plan.secrets) {
                Ok(page) if page.scanned == 0 => None,
                Ok(mut page) => {
                    after = std::mem::take(&mut page.last);
                    Some(Ok(page))
                }
                Err(error) => Some(Err(error)),
            }
        })
    }

    pub fn page(
        &self,
        m: &Mapping,
        after: &[Value],
        limit: i64,
        secrets: Option<&Secrets>,
    ) -> Result<Page> {
        if secrets.is_none() && m.columns.iter().any(|c| c.kind.encrypted()) {
            return Err(Error::Key);
        }
        let names = m.inputs();
        let outputs: Vec<_> = m.columns.iter().map(|c| c.target).collect();
        let columns = names.iter().map(|c| quote(c)).collect::<Vec<_>>().join(",");
        let keys = m
            .keys
            .iter()
            .map(|k| quote(k))
            .collect::<Vec<_>>()
            .join(",");
        let predicate = if after.is_empty() {
            String::new()
        } else {
            let slots = vec!["?"; after.len()].join(",");
            format!("WHERE ({keys})>({slots})")
        };
        let parent = self.1.get(&(m.source, m.target));
        if parent.is_some() != m.rebuildable.is_some() {
            return Err(Error::Mapping);
        }
        // Filtering in WHERE would hide rejected physical rows from cursors,
        // hashes and audit totals. Evaluate all parents in the page query.
        let flag = parent.map(|expr| format!(",({expr})")).unwrap_or_default();
        let mut stmt = self.0.prepare(&format!(
            "SELECT {columns}{flag} FROM {} AS src0 {predicate} ORDER BY {keys} LIMIT {limit}",
            quote(m.source)
        ))?;
        let mut query = stmt.query(params_from_iter(after))?;
        let mut rows = Vec::new();
        let mut last = Vec::new();
        let mut hash = Context::new(&SHA256);
        let mut scanned = 0;
        let mut absent_ciphertext_rows = 0;
        let mut routes = Vec::new();
        let mut carried_unknown = Vec::new();
        let carries_history = history::projection(m);
        while let Some(row) = query.next()? {
            let raw = (0..names.len())
                .map(|i| cell(row.get_ref(i)?))
                .collect::<Result<Vec<_>>>()?;
            for (name, cell) in names.iter().zip(&raw) {
                let internal = m
                    .columns
                    .iter()
                    .any(|c| c.source == *name && c.kind == Kind::InternalI64);
                check_value(cell, internal)?;
            }
            scanned += 1;
            hash_row(&mut hash, &raw);
            let view = RowView {
                names: &names,
                values: &raw,
            };
            last = m
                .keys
                .iter()
                .map(|name| {
                    let v = view.get(name)?;
                    check_key(v)?;
                    Ok(v.clone())
                })
                .collect::<Result<_>>()?;
            // Filters must not hide a bad key or a damaged nonempty ciphertext.
            let mut absent = false;
            for c in m.columns.iter().filter(|c| c.kind.encrypted()) {
                absent |= self.check_cipher(view, c, secrets)?;
            }
            absent_ciphertext_rows += u64::from(absent);
            let selected = (m.filter)(view)? && self.2.keep(m, view)?;
            let parents_present = parent.is_none() || row.get::<_, bool>(names.len())?;
            if parent.is_some() {
                hash.update(&[u8::from(parents_present)]);
            }
            let accepted = selected && parents_present;
            routes.push(Route {
                accepted,
                absent,
                missing_parent: selected && !parents_present,
            });
            let preserve = carries_history
                && matches!(view.get("status")?, Value::Text(s) if history::supported(m.source, s));
            if preserve && !accepted {
                return Err(Error::Mapping);
            }
            if !accepted {
                continue;
            }
            let mut converted = m
                .columns
                .iter()
                .map(|c| {
                    let value = if let Some(f) = c.derive {
                        f(view)?
                    } else {
                        let source = view.get(c.source)?;
                        if c.source == "status" && preflight::states::usage(m.source)
                            && matches!(source, Value::Text(t) if t == "running")
                        {
                            if !matches!(view.get("created_at")?, Value::Integer(t) if preflight::states::stale(*t)) {
                                return Err(m.invalid_source(c));
                            }
                            Value::Text("unknown".into())
                        } else if m.source == "feishu_delivery_parts" && c.source == "state"
                            && matches!(source, Value::Text(s) if s == "pending")
                            && history::posted_part(row)?
                        {
                            Value::Text("needs_reconciliation".into())
                        } else {
                            source.clone()
                        }
                    };
                    let value = if let Some(f) = c.convert {
                        f(value)?
                    } else {
                        value
                    };
                    normalize(value, c).map_err(|err| {
                        if c.kind == Kind::Jsonb && err == Error::Invalid {
                            m.invalid_source(c)
                        } else {
                            err
                        }
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            let output = RowView {
                names: &outputs,
                values: &converted,
            };
            (m.validate)(output)?;
            if preserve {
                if output.get("status")? != view.get("status")?
                    || (m.source == "device_calls"
                        && output.get("legacy_unknown")? != &Value::Integer(1))
                {
                    return Err(Error::Mapping);
                }
                carried_unknown.push(history::timestamp(&self.0, m.source, row)?);
            }
            self.2.discard_input(m, view, &mut converted)?;
            rows.push(converted);
        }
        Ok(Page {
            routes,
            carried_unknown,
            rows,
            last,
            hash: hash.finish().as_ref().to_vec(),
            scanned,
            absent_ciphertext_rows,
        })
    }
    pub(super) fn check_cipher(
        &self,
        view: RowView<'_>,
        c: &Column,
        secrets: Option<&Secrets>,
    ) -> Result<bool> {
        match view.get(c.source)? {
            Value::Null if c.nullable => (),
            Value::Text(s) if s.is_empty() && c.kind == Kind::OptionalCiphertext => {
                return Ok(true);
            }
            Value::Text(s) if s.is_empty() => self.check_object(view, c.kind, false)?,
            Value::Text(s) => {
                let wrapped = c.envelope_prefix.and_then(|prefix| s.strip_prefix(prefix));
                if !secrets.ok_or(Error::Key)?.verify(wrapped.unwrap_or(s)) {
                    return Err(Error::Invalid);
                }
                if wrapped.is_some() {
                    self.check_object(view, c.kind, true)?;
                }
            }
            _ => return Err(Error::Invalid),
        }
        Ok(false)
    }

    fn check_object(&self, row: RowView<'_>, kind: Kind, envelope: bool) -> Result<()> {
        let Kind::OffloadableCiphertext {
            object_key,
            ciphertext_hash,
            lookup,
        } = kind
        else {
            return Err(Error::Invalid);
        };
        let valid = |key: &str, hash: &str| {
            let valid_digest = if envelope {
                !hash.is_empty() && hash.trim() == hash && !hash.chars().any(char::is_control)
            } else {
                hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
            };
            if key.is_empty()
                || key.trim() != key
                || key.chars().any(char::is_control)
                || !valid_digest
            {
                return Err(Error::Invalid);
            }
            Ok(())
        };
        let Some(link) = lookup else {
            return match (row.get(object_key)?, row.get(ciphertext_hash)?) {
                (Value::Text(key), Value::Text(hash)) => valid(key, hash),
                _ => Err(Error::Invalid),
            };
        };
        let mut stmt = self.0.prepare_cached(&format!(
            "SELECT {},{} FROM {} WHERE {}=? LIMIT 2",
            quote(object_key),
            quote(ciphertext_hash),
            quote(link.table),
            quote(link.foreign_key)
        ))?;
        let mut matches = stmt.query([row.get(link.local_key)?])?;
        let object = matches.next()?.ok_or(Error::Invalid)?;
        valid(
            object.get_ref(0)?.as_str().map_err(|_| Error::Invalid)?,
            object.get_ref(1)?.as_str().map_err(|_| Error::Invalid)?,
        )?;
        if matches.next()?.is_some() {
            return Err(Error::Invalid);
        }
        Ok(())
    }

    pub fn stats(&self, m: &Mapping) -> Result<(i64, i64, i64)> {
        let max = m
            .sequence_source()
            .map(|name| format!("coalesce(max({}),0)", quote(name)))
            .unwrap_or("0".into());
        let (rows, high): (i64, i64) = self.0.query_row(
            &format!("SELECT count(*),{max} FROM {}", quote(m.source)),
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let mut seq = high;
        if m.sequence_source().is_some()
            && self
                .0
                .prepare("SELECT 1 FROM sqlite_schema WHERE name='sqlite_sequence'")?
                .exists([])?
        {
            let saved: i64 = self.0.query_row(
                "SELECT coalesce(max(seq),0) FROM sqlite_sequence WHERE name=?",
                [m.source],
                |r| r.get(0),
            )?;
            seq = seq.max(saved);
        }
        // Reject an untrusted snapshot before starting a batch. Advancing
        // a shared sequence would otherwise affect every workspace.
        if seq >= 1_000_000_000_000 {
            return Err(Error::Invalid);
        }
        Ok((rows, high, seq))
    }
}

pub(super) fn check_key(value: &Value) -> Result<()> {
    if matches!(value, Value::Null) {
        return Err(Error::Integrity);
    }
    Ok(())
}
fn check_value(value: &Value, internal: bool) -> Result<()> {
    if matches!(value,Value::Text(s) if s.contains('\0'))
        || matches!(value,Value::Real(n) if !n.is_finite())
        || matches!(value,Value::Integer(n) if !internal && n.unsigned_abs()>9_007_199_254_740_991)
    {
        return Err(Error::Invalid);
    }
    Ok(())
}
pub(super) fn array_text(values: &[String]) -> Result<String> {
    if values.iter().any(|s| s.contains('\0')) {
        return Err(Error::Invalid);
    }
    let escaped = values
        .iter()
        .map(|s| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")))
        .collect::<Vec<_>>();
    Ok(format!("{{{}}}", escaped.join(",")))
}
pub(super) fn timestamp(value: time::OffsetDateTime) -> Result<String> {
    if !value.nanosecond().is_multiple_of(1000) {
        return Err(Error::Invalid);
    }
    value
        .checked_to_offset(time::UtcOffset::UTC)
        .ok_or(Error::Invalid)?
        .format(&time::format_description::well_known::Rfc3339)
        .map_err(|_| Error::Invalid)
}
fn safe_json(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Array(items) => items.iter().all(safe_json),
        serde_json::Value::Object(map) => {
            map.iter().all(|(k, v)| !k.contains('\0') && safe_json(v))
        }
        serde_json::Value::String(s) => !s.contains('\0'),
        serde_json::Value::Number(n) => n
            .as_f64()
            .is_some_and(|x| x.fract() != 0.0 || x.abs() <= 9_007_199_254_740_991.0),
        _ => true,
    }
}
fn normalize(value: Value, c: &Column) -> Result<Value> {
    check_value(&value, c.kind == Kind::InternalI64)?;
    match (&value, c.kind) {
        (Value::Null, _) if c.nullable => {}
        (Value::Integer(_), Kind::Integer | Kind::InternalI64)
        | (Value::Real(_), Kind::Real)
        | (Value::Integer(0 | 1), Kind::Boolean)
        | (Value::Text(_), Kind::Text)
        | (Value::Blob(_), Kind::Bytes) => {}
        (Value::Integer(n), Kind::Int4) if i32::try_from(*n).is_ok() => {}
        (Value::Text(s), Kind::OptionalCiphertext) if s.is_empty() => {
            return if c.nullable {
                Ok(Value::Null)
            } else {
                Err(Error::Invalid)
            };
        }
        (Value::Text(_), kind) if kind.encrypted() => {}
        (Value::Text(s), Kind::Jsonb) => {
            let json = serde_json::from_str::<serde_json::Value>(s).map_err(|_| Error::Invalid)?;
            if !safe_json(&json) {
                return Err(Error::Invalid);
            }
            // Keep the original decimal digits until PostgreSQL parses the value.
        }
        (Value::Text(s), Kind::Uuid) => {
            return Ok(Value::Text(
                Uuid::parse_str(s).map_err(|_| Error::Invalid)?.to_string(),
            ));
        }
        (Value::Text(s), Kind::TextArray) => {
            return Ok(Value::Text(array_text(
                &serde_json::from_str::<Vec<String>>(s).map_err(|_| Error::Invalid)?,
            )?));
        }
        (Value::Text(s), Kind::Timestamptz) => {
            return Ok(Value::Text(timestamp(
                time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339)
                    .map_err(|_| Error::Invalid)?,
            )?));
        }
        (Value::Integer(ms), Kind::Timestamptz) => {
            return Ok(Value::Text(timestamp(
                time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(*ms) * 1_000_000)
                    .map_err(|_| Error::Invalid)?,
            )?));
        }
        _ => return Err(Error::Invalid),
    }
    Ok(value)
}
pub(super) fn hash_row(hash: &mut Context, values: &[Value]) {
    for v in values {
        let (tag, data): (u8, &[u8]) = match v {
            Value::Null => (0, &[]),
            Value::Integer(n) => (1, &n.to_be_bytes()),
            Value::Real(n) => (2, &n.to_bits().to_be_bytes()),
            Value::Text(t) => (3, t.as_bytes()),
            Value::Blob(b) => (4, b),
        };
        hash.update(&[tag]);
        hash.update(&(data.len() as u64).to_be_bytes());
        hash.update(data);
    }
}
