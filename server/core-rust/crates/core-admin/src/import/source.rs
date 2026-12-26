use super::*;
use ring::digest::{Context, SHA256};
use rusqlite::{Connection, OpenFlags, params_from_iter};
use std::{
    collections::BTreeSet,
    fs,
    io::Read,
    path::{Component, Path},
};

pub(super) fn regular_file(path: &Path) -> Result<fs::File> {
    let absolute = std::path::absolute(path)?;
    let mut current = std::path::PathBuf::new();
    for component in absolute.components() {
        if matches!(component, Component::ParentDir) {
            return Err(Error::Source);
        }
        current.push(component);
        if let Component::Normal(_) = component {
            let meta = current.symlink_metadata()?;
            if meta.is_symlink() {
                return Err(Error::Source);
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if meta.file_attributes() & 0x400 != 0 {
                    return Err(Error::Source);
                }
            }
        }
    }
    if !current.is_file() {
        return Err(Error::Source);
    }
    Ok(fs::File::open(current)?)
}

pub(super) fn fingerprint(path: &Path) -> Result<Vec<u8>> {
    // Input is a closed Backup API copy, never an active source or a raw
    // main file with unapplied frames. Do not open, truncate or remove its WAL.
    for suffix in ["-wal", "-journal"] {
        let mut side = path.as_os_str().to_owned();
        side.push(suffix);
        match fs::symlink_metadata(side) {
            Ok(meta) if meta.is_file() && meta.len() == 0 => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(Error::Source),
        }
    }
    let mut file = regular_file(path)?;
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

pub(super) struct Source(Connection);
pub(super) struct Page {
    pub rows: Vec<Vec<Value>>,
    pub last: Vec<Value>,
    pub hash: Vec<u8>,
}
impl Source {
    pub fn open(path: &Path, tables: &[Mapping]) -> Result<Self> {
        let db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; BEGIN")?;
        if db.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))? != "ok"
            || db.prepare("PRAGMA foreign_key_check")?.exists([])?
        {
            return Err(Error::Integrity);
        }
        let names = db
            .prepare(
                "SELECT name FROM sqlite_schema WHERE type='table' AND name NOT GLOB 'sqlite_*'",
            )?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<BTreeSet<_>>>()?;
        let declared: BTreeSet<_> = tables.iter().map(|m| m.source.to_owned()).collect();
        if names != declared || declared.len() != tables.len() || tables.is_empty() {
            return Err(Error::Unmapped);
        }
        let mut targets = BTreeSet::new();
        for m in tables {
            ident(m.source)?;
            ident(m.target)?;
            if !targets.insert(m.target) {
                return Err(Error::Mapping);
            }
            let mut fields = BTreeSet::new();
            for c in m.columns {
                ident(c.source)?;
                ident(c.target)?;
                if (c.kind == Kind::Ciphertext && c.convert.is_some())
                    || !fields.insert(c.target)
                    || matches!(c.target, "wid" | "__pos")
                {
                    return Err(Error::Mapping);
                }
            }
            let schema = db
                .prepare("SELECT name,pk FROM pragma_table_xinfo(?) ORDER BY pk")?
                .query_map([m.source], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if m.keys.is_empty()
                || schema.len() != m.columns.len()
                || schema
                    .iter()
                    .any(|(name, _)| !m.columns.iter().any(|c| c.source == name))
                || !schema
                    .iter()
                    .filter(|(_, pk)| *pk > 0)
                    .map(|(n, _)| n.as_str())
                    .eq(m.keys.iter().copied())
                || m.sequence.is_some_and(|seq| {
                    !m.columns
                        .iter()
                        .any(|c| c.source == seq && c.kind == Kind::Integer)
                })
            {
                return Err(Error::Mapping);
            }
        }
        Ok(Self(db))
    }

    pub fn page(
        &self,
        m: &Mapping,
        after: &[Value],
        limit: i64,
        secrets: Option<&Secrets>,
    ) -> Result<Page> {
        let columns = m
            .columns
            .iter()
            .map(|c| quote(c.source))
            .collect::<Vec<_>>()
            .join(",");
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
        let mut stmt = self.0.prepare(&format!(
            "SELECT {columns} FROM {} {predicate} ORDER BY {keys} LIMIT {limit}",
            quote(m.source)
        ))?;
        let mut query = stmt.query(params_from_iter(after))?;
        let mut rows = Vec::new();
        let mut last = Vec::new();
        let mut hash = Context::new(&SHA256);
        while let Some(row) = query.next()? {
            // rusqlite's ValueRef -> Value assumes valid UTF-8. Damaged
            // snapshots must fail verification without panicking.
            let raw = (0..m.columns.len())
                .map(|i| {
                    use rusqlite::types::ValueRef;
                    match row.get_ref(i)? {
                        ValueRef::Text(raw) => std::str::from_utf8(raw)
                            .map(|s| Value::Text(s.to_owned()))
                            .map_err(|_| Error::Invalid),
                        value => Ok(Value::from(value)),
                    }
                })
                .collect::<Result<Vec<_>>>()?;
            for cell in &raw {
                check_value(cell)?;
            }
            hash_row(&mut hash, &raw);
            last = m
                .keys
                .iter()
                .map(|name| {
                    let value = raw[m.index(name)?].clone();
                    if value == Value::Null {
                        return Err(Error::Integrity);
                    }
                    Ok(value)
                })
                .collect::<Result<_>>()?;
            let converted = raw
                .into_iter()
                .zip(m.columns)
                .map(|(cell, col)| {
                    let value = if let Some(convert) = col.convert {
                        convert(cell)?
                    } else {
                        cell
                    };
                    check_value(&value)?;
                    match (&value, col.kind) {
                        (Value::Null, _) if col.nullable => {}
                        (Value::Integer(_), Kind::Integer)
                        | (Value::Real(_), Kind::Real)
                        | (Value::Integer(0 | 1), Kind::Boolean)
                        | (Value::Text(_), Kind::Text)
                        | (Value::Blob(_), Kind::Bytes) => {}
                        (Value::Text(value), Kind::Ciphertext)
                            if secrets.is_some_and(|s| s.verify(value)) => {}
                        _ => return Err(Error::Invalid),
                    }
                    Ok(value)
                })
                .collect::<Result<Vec<_>>>()?;
            (m.validate)(&converted)?;
            rows.push(converted);
        }
        Ok(Page {
            rows,
            last,
            hash: hash.finish().as_ref().to_vec(),
        })
    }
    pub fn stats(&self, m: &Mapping) -> Result<(i64, i64, i64)> {
        let max = m
            .sequence
            .map(|name| format!("coalesce(max({}),0)", quote(name)))
            .unwrap_or("0".into());
        let (rows, high): (i64, i64) = self.0.query_row(
            &format!("SELECT count(*),{max} FROM {}", quote(m.source)),
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let mut seq = high;
        if m.sequence.is_some()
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
        Ok((rows, high, seq))
    }
}

fn check_value(value: &Value) -> Result<()> {
    if matches!(value,Value::Text(s) if s.contains('\0'))
        || matches!(value,Value::Real(n) if !n.is_finite())
    {
        return Err(Error::Invalid);
    }
    Ok(())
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
