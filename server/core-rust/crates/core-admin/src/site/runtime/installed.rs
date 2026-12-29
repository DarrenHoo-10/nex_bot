//! These tests run the real plan/apply and controller validators with
//! fixture role IDs. No service or PostgreSQL cluster is started.
use super::*;
use crate::site::site_fixture::site_fixture;
use std::fs;

fn stage(root: &Path, ops: &Operations, pre: &State) -> State {
    let mut s = pre.clone();
    let dir = files::generation(root, &s).unwrap();
    s.set_stopped(&dir, Accounts::new()).unwrap();
    s.stopped_ms = Some(now() - 100);
    s.directory_frozen_ms = Some(now());
    s.switched = true;
    s.next = Step::StartPublic;
    s.phase = Phase::Stopped;
    let image = dir.join("primary");
    files::directory(&image).unwrap();
    let main = image.join("core.db");
    fs::copy(ops.data.join("core.db"), &main).unwrap();
    let manifest = image.join("manifest.json");
    files::save(
        &manifest,
        &json!({"cut":s.cut_id,"epoch":s.cut_epoch,"release":s.release,
        "kind":"primary","entries":{"core.db":files::hash(&main).unwrap()},
        "sizes":{"core.db":main.metadata().unwrap().len()}}),
    )
    .unwrap();
    s.primary = Some(files::hash(&manifest).unwrap());
    s
}

#[test]
fn actual_installation_is_rechecked_before_the_first_pin_and_after_stop() {
    for profile in [setup::profile::PRODUCTION, setup::profile::DRILL] {
        let (_temp, h) = site_fixture(0, profile);
        let base = &h.base;
        let manifest = base.join("current/manifest.json");
        // Use the unmodified setup release. Do not authorize the test
        // artifacts by rewriting the manifest from the files we inspect.
        const RELEASE: &str = "493c69acee8027575d678584cd6e15626ad00d209fee9dd8a9aafe28bf45f902";
        assert_eq!(files::hash(&manifest).unwrap(), RELEASE);
        setup::install(&h, true, |host, _, _| {
            fs::create_dir_all(host.base.join("pg17")).map_err(|e| e.to_string())
        })
        .unwrap();
        let root = base.join("control");
        let mut site = Site::load(&root).unwrap();
        assert_eq!(site.release, RELEASE);
        let ops = Operations::load(&root, &site).unwrap();
        let installed_release = || {
            setup::release::installed(base, site.mode, &ops.label, &ops.plist, &ops.data, ops.uid)
        };
        assert_eq!(installed_release().unwrap(), RELEASE);
        let mut s = State::new(
            site.wid,
            site.edge,
            site.release.clone(),
            site.initial_epoch,
        )
        .unwrap();
        s.config_digest = Some(site.fingerprint().unwrap());
        s.set_prepared(Accounts::new()).unwrap();
        s.database_oid = Some(73);
        site.postgres.source.database = format!("nexbot_{}", s.cut_id.simple());
        s.next = Step::Preflight;
        s.pending = true;
        let dir = files::generation(&root, &s).unwrap();
        let pin = dir.join("runtime-inputs.json");
        let owners = legacy_env::Owners {
            root: Some(0),
            edge: Some(h.edge),
            work: Some(h.work),
            legacy: setup::GUI,
        };
        let check = |state: &State| check_as(&root, &site, &ops, state, owners);
        let stopped = stage(&root, &ops, &s);
        let mut pinned = None;
        for state in [&s, &stopped] {
            let keys = root.join("inventory/service-keys.json");
            let installed = fs::read(&keys).unwrap();
            fs::remove_file(&keys).unwrap();
            assert_eq!(check(state), Err(Failure::InvalidConfig));
            assert!(!keys.exists());
            fs::write(&keys, installed).unwrap();
            // Two matching but replaced copies must not become the new pin.
            let g = base.join("config/edge-bridge.bin");
            let w = base.join("config/workspace-bridge.bin");
            let key = fs::read(&g).unwrap();
            fs::write(&g, [99; 32]).unwrap();
            fs::write(&w, [99; 32]).unwrap();
            assert_eq!(check(state), Err(Failure::InvalidConfig));
            fs::write(&g, &key).unwrap();
            fs::write(&w, &key).unwrap();

            // Even a matching config hash cannot authorize a template that
            // differs from the installation recipe.
            let cfg = base.join("config/edge.json");
            let index = root.join("inventory/configuration.json");
            let saved = fs::read(&cfg).unwrap();
            let sums = fs::read(&index).unwrap();
            let mut edge: Value = serde_json::from_slice(&saved).unwrap();
            edge["address"] = json!("127.0.0.1:1");
            let other = serde_json::to_vec_pretty(&edge).unwrap();
            let mut inventory: Value = serde_json::from_slice(&sums).unwrap();
            inventory["edge"] = json!(digest(&other));
            fs::write(&cfg, other).unwrap();
            fs::write(&index, serde_json::to_vec_pretty(&inventory).unwrap()).unwrap();
            assert_eq!(check(state), Err(Failure::InvalidConfig));
            fs::write(&cfg, saved).unwrap();
            fs::write(&index, sums).unwrap();

            for name in [
                "node/core/service.js",
                "node/core/workspaces.js",
                "current/ui/html-preview.html",
                "current/ui/personal.html",
                "current/ui/assets/main.js",
            ] {
                let file = base.join(name);
                let saved = fs::read(&file).unwrap();
                fs::write(&file, b"changed").unwrap();
                assert!(check(state).is_err(), "{name}");
                fs::write(file, saved).unwrap();
            }
            if profile == setup::profile::PRODUCTION {
                // The depot can still verify when the selected ordinary
                // service drifts. The combined release must reject it.
                let chosen = h.home.join("nexbot/releases/release-fixture/core");
                for name in ["service.js", "workspaces.js"] {
                    let file = chosen.join(name);
                    let original = fs::read(&file).unwrap();
                    fs::write(&file, b"changed").unwrap();
                    assert_eq!(setup::release::verify(base).unwrap(), RELEASE);
                    assert!(installed_release().is_err());
                    fs::write(file, original).unwrap();
                }
            }
            assert_eq!(installed_release().unwrap(), RELEASE);
            let raw = fs::read(&manifest).unwrap();
            let mut equivalent = raw.clone();
            equivalent.push(b'\n');
            fs::write(&manifest, equivalent).unwrap();
            assert_eq!(check(state), Err(Failure::Stale));
            fs::write(&manifest, raw).unwrap();
            assert_eq!(fs::read(&pin).ok(), pinned);
            check(state).unwrap();
            let actual = fs::read(&pin).unwrap();
            assert!(!actual.is_empty());
            if let Some(previous) = pinned.as_ref() {
                assert_eq!(previous, &actual)
            }
            pinned = Some(actual);
        }
        fs::remove_file(&pin).unwrap();
        assert!(check(&stopped).is_err());
        assert!(!pin.exists());
    }
}
