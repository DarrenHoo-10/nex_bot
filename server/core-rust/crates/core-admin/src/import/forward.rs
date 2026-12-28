//! Minimal internal bridge exposing verified offline `import::source` and
//! `import::privacy` primitives to `crate::forward::project`.
use super::{
    Error, Kind, Mapping, Result, Secrets, Value, commands::mappings, ident, privacy, source,
};
use ring::digest::{Context, SHA256};
use rusqlite::Connection;
use std::{
    fmt::Write as _,
    io::Read,
    path::{Path, PathBuf},
};

pub(crate) struct PageSlice {
    pub rows: Vec<Vec<Value>>,
    pub last: Vec<Value>,
    pub scanned: u64,
}

pub(crate) struct OpenedSource(source::Source);

impl OpenedSource {
    pub(crate) fn open(path: &Path, tables: &[Mapping]) -> Result<Self> {
        source::Source::open(path, tables).map(Self)
    }

    pub(crate) fn conn(&self) -> &Connection {
        &self.0.0
    }

    pub(crate) fn page(
        &self,
        mapping: &Mapping,
        after: &[Value],
        limit: i64,
        secrets: &Secrets,
    ) -> Result<PageSlice> {
        let page = self.0.page(mapping, after, limit, Some(secrets))?;
        Ok(PageSlice {
            rows: page.rows,
            last: page.last,
            scanned: page.scanned,
        })
    }

    pub(crate) fn stats(&self, mapping: &Mapping) -> Result<(i64, i64, i64)> {
        self.0.stats(mapping)
    }
}

pub(crate) struct PinnedFile {
    pin: source::Pinned,
    path: PathBuf,
}

impl PinnedFile {
    pub(crate) fn open(path: &Path) -> Result<Self> {
        let pin = source::Pinned::open(path)?;
        Ok(Self {
            pin,
            path: path.to_path_buf(),
        })
    }

    pub(crate) fn sha256_and_len(&self) -> Result<(String, u64)> {
        let mut file = source::regular_file(&self.path)?;
        let mut hash = Context::new(&SHA256);
        let mut buf = [0u8; 65_536];
        let mut total = 0u64;
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            total = total.checked_add(n as u64).ok_or(Error::Invalid)?;
            hash.update(&buf[..n]);
        }
        self.check()?;
        let mut hex = String::with_capacity(64);
        for b in hash.finish().as_ref() {
            write!(hex, "{b:02x}").map_err(|_| Error::Integrity)?;
        }
        Ok((hex, total))
    }

    pub(crate) fn read_bounded(&self, max_bytes: usize) -> Result<Vec<u8>> {
        let file = source::regular_file(&self.path)?;
        let limit = u64::try_from(max_bytes)
            .ok()
            .and_then(|v| v.checked_add(1))
            .ok_or(Error::Invalid)?;
        let mut out = Vec::new();
        file.take(limit).read_to_end(&mut out)?;
        if out.len() > max_bytes {
            return Err(Error::Invalid);
        }
        self.check()?;
        Ok(out)
    }

    pub(crate) fn check(&self) -> Result<()> {
        self.pin.check(&self.path)
    }
}

pub(crate) fn production_tables() -> Result<(Vec<Mapping>, Vec<Mapping>)> {
    let registry = mappings::Registry::production()?;
    Ok((registry.preflight_core, registry.primary.companion))
}

pub(crate) fn canonical_target(mapping: &Mapping) -> Result<String> {
    if mapping.omitted() {
        return Err(Error::Mapping);
    }
    let (schema, name) = mapping
        .target
        .split_once('.')
        .unwrap_or(("app", mapping.target));
    if !matches!(schema, "app" | "control") {
        return Err(Error::Mapping);
    }
    ident(name)?;
    Ok(format!("{schema}.{name}"))
}

pub(crate) fn kind_encrypted(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::Ciphertext | Kind::OptionalCiphertext | Kind::OffloadableCiphertext { .. }
    )
}

pub(crate) fn kind_tag(kind: Kind) -> &'static str {
    match kind {
        Kind::Text => "text",
        Kind::Ciphertext => "ciphertext",
        Kind::OptionalCiphertext => "optional_ciphertext",
        Kind::OffloadableCiphertext { .. } => "offloadable_ciphertext",
        Kind::Bytes => "bytes",
        Kind::Integer => "integer",
        Kind::InternalI64 => "internal_i64",
        Kind::Int4 => "int4",
        Kind::Real => "real",
        Kind::Boolean => "boolean",
        Kind::Jsonb => "jsonb",
        Kind::Timestamptz => "timestamptz",
        Kind::Uuid => "uuid",
        Kind::TextArray => "text_array",
    }
}

pub(crate) fn verified_forget_entries(
    db: &Connection,
    dir: &Path,
    secrets: &Secrets,
) -> Result<Vec<(String, String, String, String)>> {
    let path = dir.join("forget-journal.json");
    let encoded = match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return Err(Error::Source),
        Ok(_) => {
            let mut text = zeroize::Zeroizing::new(String::new());
            source::regular_file(&path)?.read_to_string(&mut text)?;
            Some(text)
        }
    };
    let mut entries =
        privacy::verified_entries(db, Some(secrets), encoded.as_ref().map(|s| s.as_str()))?;
    entries.sort_by(|a, b| a.id.cmp(&b.id));
    entries
        .into_iter()
        .map(|entry| {
            let plan_json = serde_json::to_string(&entry.plan).map_err(|_| Error::Invalid)?;
            Ok((
                entry.id,
                entry.plan.selector_hash,
                entry.plan.revision,
                plan_json,
            ))
        })
        .collect()
}
