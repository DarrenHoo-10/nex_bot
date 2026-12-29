//! A companion to the two immutable public import inputs. Never require this
//! forward-only handoff for a return to ordinary Node.
use crate::mapping::identity::directory::Frozen;
use crate::switch::*;
use core_domain::domains::wecom::{Inventory, Registration, WINDOW};
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Read, Write},
    path::{Path, PathBuf},
};
use uuid::Uuid;

mod owner;
pub(in crate::switch) use owner::Owners;

const MAX: u64 = 16 * 1024 * 1024;
const SOURCE: &str = "wecom.json";
const PROOF: &str = "wecom-proof.json";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    cut_id: String,
    cut_epoch: u64,
    #[serde(deserialize_with = "accounts")]
    accounts: BTreeMap<Uuid, Vec<Registration>>,
}

#[derive(Deserialize)]
struct NamedRow(#[serde(deserialize_with = "files::named")] Row);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    bot: String,
    connector: String,
    created_at: i64,
    verified: bool,
}

fn accounts<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<BTreeMap<Uuid, Vec<Registration>>, D::Error> {
    struct Map;
    impl<'de> serde::de::Visitor<'de> for Map {
        type Value = BTreeMap<Uuid, Vec<Registration>>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("one inventory per stopped workspace")
        }
        fn visit_map<M: serde::de::MapAccess<'de>>(
            self,
            mut input: M,
        ) -> std::result::Result<Self::Value, M::Error> {
            use serde::de::Error;
            let mut out = BTreeMap::new();
            while let Some(key) = input.next_key::<String>()? {
                let id = Uuid::parse_str(&key).map_err(|_| M::Error::custom("workspace id"))?;
                if id.to_string() != key || out.contains_key(&id) {
                    return Err(M::Error::custom("invalid workspace key"));
                }
                let rows = input.next_value::<Vec<NamedRow>>()?;
                out.insert(
                    id,
                    rows.into_iter()
                        .map(|NamedRow(r)| Registration {
                            bot: r.bot,
                            connector: r.connector,
                            created_at: r.created_at,
                            verified: r.verified,
                        })
                        .collect(),
                );
            }
            Ok(out)
        }
    }
    d.deserialize_map(Map)
}

fn expected(s: &State) -> Result<BTreeSet<Uuid>> {
    s.check_roster()?;
    if s.prepared_accounts.is_none()
        || s.rollback_id.is_some()
        || s.cut_id.is_nil()
        || s.cut_epoch == 0
        || s.edge.is_nil()
        || s.wid == s.edge
        || s.wid.is_nil()
    {
        return Err(Failure::Stale);
    }
    Ok(s.accounts.keys().copied().chain([s.wid]).collect())
}

fn validate(s: &State, raw: &[u8]) -> Result<()> {
    if raw.len() as u64 > MAX {
        return Err(Failure::Import);
    }
    let at = s.directory_at()?;
    let mut parser = serde_json::Deserializer::from_slice(raw);
    let batch: Snapshot = files::named(&mut parser).map_err(|_| Failure::Import)?;
    parser.end().map_err(|_| Failure::Import)?;
    if batch.cut_id != s.cut_id.to_string() || batch.cut_epoch != s.cut_epoch {
        return Err(Failure::Stale);
    }
    let inventory = Inventory {
        cut_id: s.cut_id,
        cut_epoch: s.cut_epoch,
        accounts: batch.accounts,
    };
    inventory
        .validate(&expected(s)?)
        .map_err(|_| Failure::Isolation)?;
    let mut occupied = BTreeSet::new();
    for r in inventory.accounts.values().flatten() {
        if (!r.verified && r.created_at > at)
            || ((r.verified || r.created_at + WINDOW > at) && !occupied.insert(&r.bot))
        {
            return Err(Failure::Isolation);
        }
    }
    Ok(())
}

// Do not extend inputs.json: that file is the importer's closed, two-file
// contract. Bind its original bytes and the checked SQLite pair here.
fn proof(dir: &Path, s: &State, raw: &[u8]) -> Result<Vec<u8>> {
    validate(s, raw)?;

    serde_json::to_vec(&json!({
        "version":1,"cut_id":s.cut_id,"cut_epoch":s.cut_epoch,"edge":s.edge,"primary":s.wid,
        "snapshot":s.primary,"directory_frozen_ms":s.directory_at()?,
        "roster_sha256":s.accounts_sha256,"inputs_sha256":files::hash(&dir.join("inputs.json"))?,
        "wecom_sha256":digest(raw)
    }))
    .map_err(|_| Failure::Import)
}

fn write(path: &Path, raw: &[u8]) -> Result<()> {
    let mut file = files::create(path)?;
    file.write_all(raw)
        .and_then(|_| files::full_sync(&file))
        .map_err(|_| Failure::Disk)
}

pub(crate) fn seal(dir: &Path, s: &State, raw: &[u8]) -> Result<()> {
    files::private(dir, true)?;
    let record = proof(dir, s, raw)?;
    write(&dir.join(SOURCE), raw)?;
    write(&dir.join(PROOF), &record)
}

/// Run the mapping-owned extractor over the exact files already admitted
/// for public import. The extractor gets no opportunity to pick the roster.
pub fn stage(
    dir: &Path,
    s: &State,
    main: &Frozen<'_>,
    others: &[Frozen<'_>],
    extract: impl FnOnce(
        Uuid,
        u64,
        Uuid,
        &BTreeSet<Uuid>,
        &[(Uuid, PathBuf)],
        i64,
    ) -> crate::import::Result<Vec<u8>>,
) -> Result<()> {
    if s.next != Step::ImportPublic
        || !s.pending
        || s.switched
        || s.phase != Phase::Stopped
        || main.target != s.wid
        || others.len() != s.accounts.len()
        || others
            .iter()
            .any(|f| s.accounts.get(&f.target).map(String::as_str) != Some(f.account))
    {
        return Err(Failure::Isolation);
    }
    let expected = expected(s)?;
    let sources: Vec<_> = std::iter::once((main.target, main.path.to_owned()))
        .chain(others.iter().map(|f| (f.target, f.path.to_owned())))
        .collect();
    if sources.iter().map(|f| f.0).collect::<BTreeSet<_>>() != expected {
        return Err(Failure::Isolation);
    }
    let primary = backup::stopped_owner_source(dir.parent().ok_or(Failure::Permission)?, s)?;
    if main.path != primary {
        return Err(Failure::Isolation);
    }
    let raw = extract(
        s.cut_id,
        s.cut_epoch,
        s.wid,
        &expected,
        &sources,
        s.directory_at()?,
    )
    .map_err(|_| Failure::Import)?;
    seal(dir, s, &raw)
}

pub fn verified(dir: &Path, s: &State) -> Result<Vec<u8>> {
    files::private(dir, true)?;
    let path = dir.join(SOURCE);
    files::private(&path, false)?;
    let mut raw = Vec::new();
    fs::File::open(path)
        .map_err(|_| Failure::Permission)?
        .take(MAX + 1)
        .read_to_end(&mut raw)
        .map_err(|_| Failure::Import)?;
    if digest(&proof(dir, s, &raw)?) != files::hash(&dir.join(PROOF))? {
        return Err(Failure::Stale);
    }
    Ok(raw)
}

/// The owner and fixed destination are independent of the supplied bytes.
/// Existing copies are never repaired, including after a restart.
pub(in crate::switch) fn bind(
    root: &Path,
    s: &State,
    value: &mut Value,
    publish: bool,
    owners: Owners,
) -> Result<()> {
    if !s.switched
        || (publish && (s.next != Step::StartPublic || !s.pending))
        || value.get("wecom_inventory").is_some()
        || value.get("wecom_inventory_sha256").is_some()
        || value["wid"] != json!(s.edge)
        || value["primaryWid"] != json!(s.wid)
        || value["release"] != s.release
        || value["frozen"] != json!(s.accounts)
        || value["cutId"] != json!(s.cut_id)
        || value["cutEpoch"] != json!(s.cut_epoch)
    {
        return Err(Failure::Stale);
    }
    let batch = root.join(s.cut_id.to_string());
    let config = root.parent().ok_or(Failure::Permission)?.join("config");
    let owner = config.join("edge-root.bin");
    if value["rootKey"] != json!(owner) {
        return Err(Failure::InvalidConfig);
    }
    owners.check(root, &batch, &config, &owner)?;
    let raw = verified(&batch.join("public"), s)?;
    let receipt = s.import_for(true)?;
    if publish && receipt.source_hash != backup::source_hash(&batch, s, true)? {
        return Err(Failure::Import);
    }
    let path = config.join(format!("wecom-{}.json", s.cut_id));
    if !files::armed(&path)? {
        if !publish {
            return Err(Failure::Stale);
        }
        // An existing config is evidence of a previous publication. A
        // missing inventory may not be silently repaired under a live G.
        if files::armed(&config.join(format!("edge-{}.json", s.cut_id)))? {
            return Err(Failure::Stale);
        }
        target::write_as(&path, &owner, &raw)?;
    }
    // Check the actual destination after chown/rename too. The digest
    // always comes from the original, root-pinned bytes, never the copy.
    let hash = digest(&raw);
    owners.inventory(&path, raw.len() as u64, &hash)?;
    value["wecom_inventory"] = json!(path);
    value["wecom_inventory_sha256"] = json!(hash);
    Ok(())
}

#[cfg(test)]
mod tests;
