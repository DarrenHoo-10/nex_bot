//! Recheck the installed, role-specific inputs before stopping the old
//! service. A retry never adopts changed key material or a different UI.
use super::*;

fn pair(left: &[u8], right: &[u8], used: &mut BTreeSet<String>) -> Result<()> {
    if left.len() != 32
        || left != right
        || left.iter().all(|&b| b == 0)
        || !used.insert(digest(left))
    {
        return Err(Failure::Permission);
    }
    Ok(())
}

fn key(path: &Path, _uid: u32) -> Result<Zeroizing<Vec<u8>>> {
    #[cfg(unix)]
    if !legacy_env::private(path, false, Some(_uid)) {
        return Err(Failure::Permission);
    }
    install::key(path)
}

fn installed_keys(root: &Path, _owner: u32, sums: &BTreeMap<&str, String>) -> Result<()> {
    let path = root.join("inventory/service-keys.json");
    #[cfg(unix)]
    if !legacy_env::private(&path, false, Some(_owner)) {
        return Err(Failure::Permission);
    }
    // Setup pins a canonical record under root ownership. Compare its exact
    // bytes, so replacing both copies together cannot create a new baseline.
    let record = serde_json::to_vec_pretty(&json!({"version":1,"sha256":sums}))
        .map_err(|_| Failure::InvalidConfig)?;
    if files::hash(&path)? != digest(&record) {
        return Err(Failure::Stale);
    }
    Ok(())
}

fn selection(
    edge: &Value,
    work: &Value,
    legacy: &Value,
    ops: &Operations,
    core: &str,
    release: &str,
) -> Result<()> {
    let app = json!(ops._shared_feishu_app_id);
    if core.is_empty()
        || core == "personal"
        || work["wid"] == core
        || core.trim() != core
        || core.chars().any(char::is_control)
        || work["origin"].as_str().is_none_or(str::is_empty)
        || core == ops.primary_account
        || [edge, work, legacy]
            .iter()
            .any(|t| t["publicCoreId"] != core || t.get("shared_feishu").is_some())
        || work["workspaceCoreId"] != core
        || edge["publicOrigin"] != work["origin"]
        || legacy["publicOrigin"] != work["origin"]
        || edge["issuer"] != ops.issuer
        || legacy["issuer"] != ops.issuer
        || edge["release"] != release
        || work["release"] != release
        || [edge, work]
            .iter()
            .any(|t| t.get("shared_feishu_app_id") != Some(&app))
        || legacy["sharedFeishuAppId"] != app
    {
        return Err(Failure::Isolation);
    }
    Ok(())
}

fn material(
    root: &Path,
    site: &Site,
    ops: &Operations,
    s: &State,
    core: &str,
    owners: legacy_env::Owners,
) -> Result<String> {
    let base = root.parent().ok_or(Failure::Permission)?;
    let config = base.join("config");
    let edge_uid = owners.edge.ok_or(Failure::Permission)?;
    let work_uid = owners.work.ok_or(Failure::Permission)?;
    if owners.root != Some(0) || owners.legacy != ops.uid || ops.uid != setup::GUI {
        return Err(Failure::Permission);
    }
    // Reconstruct the templates from installation evidence before trusting
    // any service-writable copy, even on the very first preflight.
    setup::supply::verify(base, site, &ops.data, edge_uid, work_uid)
        .map_err(|_| Failure::InvalidConfig)?;
    // The controller also enforces the three entry points and bounded tree
    // walk while the installed release verifier binds the Node copies.
    ui_release::verify(base, &site.release)?;
    if setup::release::verify(base).map_err(|_| Failure::InvalidConfig)? != site.release {
        return Err(Failure::Stale);
    }
    let ui = base.join("current/ui");
    let edge = target::template(root, "edge", &config.join("edge.json"))?;
    let work = target::template(root, "workspace", &config.join("workspace.json"))?;
    let legacy = target::template(root, "legacy", &base.join("legacy/config.json"))?;
    selection(&edge, &work, &legacy, ops, core, &s.release)?;
    // Match the exact JSON spellings emitted by setup::supply::templates.
    // Joining config and the leaf separately changes separators on Windows.
    if edge["uiRoot"] != json!(ui)
        || edge["legacyKey"] != json!(base.join("config/legacy.bin"))
        || edge["routingKey"] != json!(base.join("config/routes.bin"))
        || ops.edge_root != base.join("config/edge-root.bin")
        || ops.routing_key != base.join("config/routes.bin")
        || ops.export_key != root.join("independent-export.bin")
        || ops.vault != ops.data.join("vault-key.bin")
        || legacy["primaryWid"] != json!(s.wid)
        || legacy["primaryKey"] != ops.primary_account
        || legacy["directory"] != json!(ops.data.join("account-workspaces"))
        || legacy["keyFile"] != json!(base.join("legacy/signing.bin"))
        || [0, ops.uid, edge_uid, work_uid]
            .into_iter()
            .collect::<BTreeSet<_>>()
            .len()
            != 4
    {
        return Err(Failure::InvalidConfig);
    }
    #[cfg(unix)]
    for (file, uid) in [
        (config.join("edge.json"), edge_uid),
        (config.join("workspace.json"), work_uid),
        (base.join("legacy/config.json"), ops.uid),
    ] {
        if !legacy_env::private(&file, false, Some(uid)) {
            return Err(Failure::Permission);
        }
    }
    let mut used = BTreeSet::new();
    let mut pins = BTreeMap::new();
    let vault = key(&ops.vault, ops.uid)?;
    for (purpose, path, uid) in [
        ("root", &ops.vault, ops.uid),
        ("export", &ops.export_key, 0),
        ("routes", &ops.routing_key, edge_uid),
    ] {
        let k = key(path, uid)?;
        pair(&k, &k, &mut used)?;
        pins.insert(purpose, digest(&k));
    }
    let g = key(&base.join("config/legacy.bin"), edge_uid)?;
    let n = key(&base.join("legacy/signing.bin"), ops.uid)?;
    pair(&g, &n, &mut used)?;
    pins.insert("legacy", digest(&g));
    for (role, uid, t) in [("edge", edge_uid, &edge), ("workspace", work_uid, &work)] {
        let path = base.join(format!("config/{role}-root.bin"));
        if t["rootKey"] != json!(path) || key(&path, uid)?.as_slice() != vault.as_slice() {
            return Err(Failure::Permission);
        }
    }
    for (field, purpose) in [
        ("gToWKey", "g-to-w"),
        ("wToGKey", "w-to-g"),
        ("bridgeKey", "bridge"),
    ] {
        let a = base.join(format!("config/edge-{purpose}.bin"));
        let b = base.join(format!("config/workspace-{purpose}.bin"));
        if edge[field] != json!(a) || work[field] != json!(b) {
            return Err(Failure::InvalidConfig);
        }
        let g = key(&a, edge_uid)?;
        let w = key(&b, work_uid)?;
        pair(&g, &w, &mut used)?;
        pins.insert(purpose, digest(&g));
    }
    installed_keys(root, 0, &pins)?;
    Ok(digest(
        &serde_json::to_vec(&(s.cut_id, s.cut_epoch, &s.release, core, pins))
            .map_err(|_| Failure::InvalidConfig)?,
    ))
}

pub(super) fn check(root: &Path, site: &Site, ops: &Operations, s: &State) -> Result<()> {
    if root != Path::new(site.mode.targets().base).join("control") {
        return Err(Failure::Permission);
    }
    check_as(root, site, ops, s, legacy_env::Owners::system(ops.uid))
}

fn check_as(
    root: &Path,
    site: &Site,
    ops: &Operations,
    s: &State,
    owners: legacy_env::Owners,
) -> Result<()> {
    site.bind(s)?;
    if !s.pending || s.rollback_id.is_some() {
        return Err(Failure::Stale);
    }
    let preflight = match (s.next, s.switched) {
        (Step::Preflight, false) => true,
        (Step::StartPublic, true) => false,
        _ => return Err(Failure::Stale),
    };
    let dir = root.join(s.cut_id.to_string());
    let core = if preflight {
        accounts::identity(&ops.data, &ops.issuer, &ops.primary_account, ops.uid, false)?
            .ok_or(Failure::Isolation)?
    } else {
        s.directory_at()?;
        let file = backup::stopped_owner_source(&dir, s)?;
        let (key, id) = node_db::query::<Option<(String, String)>>(
            &file,
            node_db::Query::Owner(ops.issuer.clone()),
            true,
        )?
        .ok_or(Failure::Isolation)?;
        if key != ops.primary_account {
            return Err(Failure::Isolation);
        }
        id
    };
    let fields = material(root, site, ops, s, &core, owners)?;
    #[cfg(unix)]
    {
        // Preflight and StopNode already verify the running launcher via
        // verify_return_capability. After stop, check its actual files again
        // before publishing anything, independently of the staged copies.
        if !preflight {
            return_gate::verify_selected_image(site.mode, ops, s)?;
        }
        health::runners::pin_inputs(root, s, preflight)?;
    }
    let pin = dir.join("runtime-inputs.json");
    if preflight && !files::armed(&pin)? {
        files::save(&pin, &fields)?;
    }
    if files::json::<String>(&pin)? != fields {
        return Err(Failure::Stale);
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn service_keys_have_one_purpose_and_the_same_role_pair() {
        let mut known = BTreeSet::new();
        assert!(pair(&[0; 32], &[0; 32], &mut known).is_err());
        assert!(pair(&[1; 32], &[2; 32], &mut known).is_err());
        assert!(pair(&[1; 31], &[1; 31], &mut known).is_err());
        pair(&[1; 32], &[1; 32], &mut known).unwrap();
        assert!(pair(&[1; 32], &[1; 32], &mut known).is_err());
    }
    #[test]
    fn two_matching_role_copies_cannot_override_installed_key_pins() {
        let root = files::Temporary::dir(&std::env::temp_dir()).unwrap();
        let dir = root.path().join("inventory");
        files::directory(&dir).unwrap();
        let path = dir.join("service-keys.json");
        let mut sums: BTreeMap<_, _> = [
            "root", "export", "routes", "legacy", "g-to-w", "w-to-g", "bridge",
        ]
        .into_iter()
        .map(|p| (p, digest(p.as_bytes())))
        .collect();
        let raw = serde_json::to_vec_pretty(&json!({"version":1,"sha256":sums})).unwrap();
        files::create(&path).unwrap().write_all(&raw).unwrap();
        #[cfg(unix)]
        let owner = std::os::unix::fs::MetadataExt::uid(&path.metadata().unwrap());
        #[cfg(not(unix))]
        let owner = 0;
        installed_keys(root.path(), owner, &sums).unwrap();
        sums.insert("bridge", digest(b"substitution"));
        assert_eq!(
            installed_keys(root.path(), owner, &sums),
            Err(Failure::Stale)
        );
        sums.remove("bridge");
        assert_eq!(
            installed_keys(root.path(), owner, &sums),
            Err(Failure::Stale)
        );
    }
    #[test]
    fn only_the_connected_public_core_and_explicit_choice_can_cross_templates() {
        let mut ops: Operations =
            serde_json::from_str(include_str!("../../../../ops/operations.example.json")).unwrap();
        let release = digest(b"release");
        for app in [None, Some("shared".to_owned())] {
            ops._shared_feishu_app_id = app.clone();
            let g = json!({"publicCoreId":"core","issuer":ops.issuer,"publicOrigin":"origin","shared_feishu_app_id":app,"release":release});
            let w = json!({"publicCoreId":"core","workspaceCoreId":"core","origin":"origin","shared_feishu_app_id":app,"release":release});
            let n = json!({"publicCoreId":"core","issuer":ops.issuer,"publicOrigin":"origin","sharedFeishuAppId":app});
            selection(&g, &w, &n, &ops, "core", &release).unwrap();
            assert!(selection(&g, &w, &n, &ops, "other", &release).is_err());
            for (field, value) in [
                ("workspaceCoreId", json!("personal")),
                ("release", json!("old")),
                ("shared_feishu", json!({})),
            ] {
                let mut wrong = w.clone();
                wrong[field] = value;
                assert!(selection(&g, &wrong, &n, &ops, "core", &release).is_err());
            }
        }
    }
}

#[cfg(all(test, windows))]
mod installed;
