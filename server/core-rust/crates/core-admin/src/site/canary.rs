//! Read-only account selection. Neither this observation nor the selector is a launch permit.
use super::*;
use core_domain::site::{account::first_cut_id, config::ISSUER};

#[derive(Deserialize)]
#[serde(transparent)]
struct Selection(#[serde(deserialize_with = "files::named")] Target);

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Target {
    version: u8,
    purpose: String,
    enabled: bool,
    origin: String,
    identity_key_type: String,
    workspace_key: String,
    exclude_primary: bool,
    use_local_issuer: bool,
    transfer_data: bool,
    selected_at: i64,
}

impl Target {
    fn validate(&self, root: &str, at: i64) -> Result<()> {
        if self.version != 1
            || self.purpose != "offline-selection-only"
            || self.enabled
            || self.origin != "https://bot.nexorai.com.cn"
            || self.identity_key_type != "sha256-json-issuer-subject"
            || !valid_hash(&self.workspace_key)
            || self.workspace_key == root
            || !self.exclude_primary
            || self.use_local_issuer
            || self.transfer_data
            || !(1..=at).contains(&self.selected_at)
        {
            return Err(Failure::InvalidConfig);
        }
        Ok(())
    }
}

fn inspect(data: &Path, selection: &Path, candidate: Option<&Path>) -> Result<Value> {
    let uid = setup::GUI;
    accounts::directory(selection.parent().ok_or(Failure::Permission)?, uid)?;
    files::private(selection, false)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = selection
            .symlink_metadata()
            .map_err(|_| Failure::Permission)?;
        if m.uid() != uid || m.mode() & 0o7777 != 0o600 {
            return Err(Failure::Permission);
        }
    }
    let Selection(target) = files::json(selection)?;
    accounts::readable(data, uid, true)?;
    let (root, public): (String, String) = node_db::query(
        &data.join("core.db"),
        node_db::Query::Owner(ISSUER.into()),
        false,
    )?;
    target.validate(&root, now())?;
    let key = &target.workspace_key;
    let (mut roster, skipped) = accounts::scan_mode(data, ISSUER, &root, uid, false)?;
    let old = accounts::legacy_id(key);
    if roster.remove(&old).as_ref() != Some(key) || !skipped.is_empty() {
        return Err(Failure::Isolation);
    }
    let work = first_cut_id("primary", key);
    let edge = first_cut_id("edge", key);
    let node_root = accounts::legacy_id(&root);
    if BTreeSet::from([node_root, old, work, edge]).len() != 4
        || [node_root, work, edge]
            .iter()
            .any(|id| roster.contains_key(id))
    {
        return Err(Failure::Isolation);
    }
    roster.insert(node_root, root.clone());
    if let Some(file) = candidate {
        // Only compare routing here. Launch still verifies release, permits and writer isolation.
        let cfg: core_domain::site::config::Edge = files::json(file)?;
        if cfg.wid != edge
            || cfg.primary_wid != work
            || cfg.public_origin != target.origin
            || cfg.issuer != ISSUER
            || cfg.public_core_id != public
            || cfg.frozen != roster
        {
            return Err(Failure::Isolation);
        }
    }
    let dir = data.join("account-workspaces").join(key);
    accounts::readable(&dir, uid, true)?;
    let (activity, counts): (node_db::Activity, node_db::CanaryCounts) =
        node_db::query(&dir.join("core.db"), node_db::Query::Canary, false)?;
    if activity.key != *key
        || activity.public == public
        || install::holds(data, ISSUER)?.contains(key)
        || install::tombstones_mode(data, ISSUER, false)?.contains(key)
    {
        return Err(Failure::Isolation);
    }
    Ok(json!({
        "scope":"offline-selection-only", "nonPrimary":true, "nodeAccounts":roster.len(),
        "candidateRoutesChecked":candidate.is_some(),
        "sessions":{"native":counts.native,"local":counts.local,"other":counts.other},
        "tasks":activity.tasks, "outbox":activity.outbox,
        "unknown":activity.unknown, "resources":counts.resources,
        "loginTransactions":counts.logins, "writerIsolationProven":false
    }))
}

pub(super) fn entry(args: &[OsString]) -> ExitCode {
    let (data, selection, candidate) = match args {
        [data, selection] => (data, selection, None),
        [data, selection, flag, file] if flag == "--edge" => {
            (data, selection, Some(Path::new(file)))
        }
        _ => {
            eprintln!(
                "usage: core-admin site canary-check <data-dir> <selection.json> [--edge <candidate.json>]"
            );
            return ExitCode::from(2);
        }
    };
    match inspect(Path::new(data), Path::new(selection), candidate) {
        Ok(result) => {
            println!("{result}");
            ExitCode::SUCCESS
        }
        Err(_) => {
            eprintln!("canary account selection rejected");
            ExitCode::from(20)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_never_grants_activation_or_a_root_workspace() {
        let root = "a".repeat(64);
        let value = json!({"version":1,"purpose":"offline-selection-only","enabled":false,
            "origin":"https://bot.nexorai.com.cn","identityKeyType":"sha256-json-issuer-subject",
            "workspaceKey":"b".repeat(64),"excludePrimary":true,"useLocalIssuer":false,
            "transferData":false,"selectedAt":1});
        let accepts = |v| {
            serde_json::from_value::<Selection>(v).is_ok_and(|s| s.0.validate(&root, 2).is_ok())
        };
        assert!(accepts(value.clone()));
        for (field, invalid) in [
            ("workspaceKey", json!(root)),
            ("workspaceKey", json!("../")),
            ("enabled", json!(true)),
            ("excludePrimary", json!(false)),
            ("useLocalIssuer", json!(true)),
            ("transferData", json!(true)),
            ("origin", json!("http://localhost")),
            ("selectedAt", json!(3)),
            ("email", json!("test@example.invalid")),
        ] {
            let mut bad = value.clone();
            bad[field] = invalid;
            assert!(!accepts(bad), "{field}");
        }
    }
}
