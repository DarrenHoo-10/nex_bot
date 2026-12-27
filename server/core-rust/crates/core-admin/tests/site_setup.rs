//! Windows-only rehearsal of the installer. Never invoke a live PG command.
#![cfg(windows)]
#[path = "../src/site/setup.rs"]
mod setup;

use core_domain::domains::identity::hash;
use serde_json::Value;
use setup::{Host, install};
use std::{
    cell::Cell,
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let parent = std::env::temp_dir();
        if self.0.parent() == Some(parent.as_path())
            && self
                .0
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("setup-test-")
        {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
}
fn put(path: &Path, body: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}
fn account(path: &Path, name: &str) {
    fs::create_dir_all(path).unwrap();
    let db = rusqlite::Connection::open(path.join("core.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE identity_provider(connected,base_url,external_identity_id);
        CREATE TABLE external_identities(id,user_id,subject,status,revoked_at,issuer);
        CREATE TABLE workspaces(id,owner_user_id,core_id,status);
        INSERT INTO identity_provider VALUES(1,'https://user.nexorai.com.cn','i');
        CREATE TABLE attachment_objects(attachment_id,object_key,ciphertext_hash);
        INSERT INTO attachment_objects VALUES('a','version','sum');",
    )
    .unwrap();
    db.execute("INSERT INTO external_identities VALUES('i','o',?,'active',NULL,'https://user.nexorai.com.cn')",[name]).unwrap();
    db.execute(
        "INSERT INTO workspaces VALUES('personal','o',?,'active')",
        [name],
    )
    .unwrap();
    rusqlite::Connection::open(path.join("runtime.db"))
        .unwrap()
        .execute_batch("CREATE TABLE projections(id);")
        .unwrap();
}
fn fixture(n: usize) -> (Temp, Host) {
    let root = Temp(std::env::temp_dir().join(format!("setup-test-{}", Uuid::new_v4())));
    let base = root.0.join("nexbot-local");
    let home = root.0.join("desktop");
    let data = home.join("nexbot/data");
    let node = root.0.join("node");
    for name in [
        "current/bin/core-edge",
        "current/bin/core-service",
        "current/bin/probes",
        "current/bin/importer",
        "current/bin/return-cleaner.mjs",
        "current/bin/core-admin",
        "node/bin/node",
        "node/core/service.js",
        "current/manifest.json",
    ] {
        put(&base.join(name), b"{}");
    }
    put(&node, b"node");
    put(
        &home.join("Library/LaunchAgents/cn.nexorai.nexbot-core.plist"),
        b"<string>cn.nexorai.nexbot-core</string>",
    );
    put(&base.join("config/edge-root.bin"), &[49; 32]);
    put(&data.join("vault-key.bin"), &[49; 32]);
    account(&data, "owner");
    fs::create_dir_all(data.join("account-workspaces")).unwrap();
    for i in 0..n {
        let name = format!("subject-{i}");
        let key = hash(&serde_json::json!(["https://user.nexorai.com.cn", name]).to_string());
        account(&data.join("account-workspaces").join(key), &name);
    }
    (
        root,
        Host {
            base,
            home,
            node,
            origin: "https://localhost".into(),
            desktop: "operator".into(),
            edge: 71,
            work: 72,
            pg: 73,
            clients: 74,
        },
    )
}
fn read(root: &Path, name: &str) -> Value {
    serde_json::from_slice(&fs::read(root.join(name)).unwrap()).unwrap()
}
fn fingerprint(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut list = vec![];
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            list.push((path.clone(), vec![]));
            list.extend(fingerprint(&path));
        } else {
            list.push((path.clone(), fs::read(path).unwrap()));
        }
    }
    list.sort();
    list
}
#[test]
fn plan_then_apply_then_repeat() {
    for size in [0, 1, 13] {
        let (t, h) = fixture(size);
        let before = fingerprint(&t.0);
        let initial = install(&h, false, |_, _, apply| {
            assert!(!apply);
            Ok(())
        })
        .unwrap();
        assert_eq!(initial["accounts"], size);
        assert_eq!(fingerprint(&t.0), before);
        let installed = install(&h, true, |_, _, _| Ok(())).unwrap();
        assert_eq!(initial["create"], installed["create"]);
        let done = fingerprint(&t.0);
        let again = install(&h, true, |_, _, _| Ok(())).unwrap();
        assert!(again["create"].as_array().unwrap().is_empty());
        assert_eq!(done, fingerprint(&t.0));
        let site = read(&h.base, "control/site.json");
        let legacy = read(&h.base, "legacy/config.json");
        assert_eq!(legacy["accounts"].as_array().unwrap().len(), size);
        assert_eq!(site["inventory"]["files"].as_object().unwrap().len(), 5);
        for path in site["inventory"]["files"].as_object().unwrap().values() {
            assert!(Path::new(path.as_str().unwrap()).is_file());
        }
        assert_eq!(
            site["operations_sha256"],
            hash(&fs::read_to_string(h.base.join("control/operations.json")).unwrap())
        );
        assert_eq!(
            site["supervisor_sha256"],
            hash(&fs::read_to_string(h.base.join("ops/core-site")).unwrap())
        );
        let ops = read(&h.base, "control/operations.json");
        assert!(ops.get("accounts").is_none());
        assert_eq!(ops["cleaner"], ops["exporter"]);
        assert_ne!(ops["importer"], ops["cleaner"]);
        assert_eq!(ops["cleaner_js"]["sha256"], hash("{}"));
        let key = fs::read(h.base.join("config/legacy.bin")).unwrap();
        assert_eq!(key, fs::read(h.base.join("legacy/signing.bin")).unwrap());
        assert_ne!(
            key,
            fs::read(h.base.join("control/independent-export.bin")).unwrap()
        );
        assert_eq!(key.len(), 32);
        assert!(
            fs::read_to_string(h.base.join("launchd/cn.nexorai.core.legacy.plist"))
                .unwrap()
                .contains("<string>operator</string>")
        );
    }
}
#[test]
fn reject_wrong_root_key_without_writing() {
    let (t, h) = fixture(1);
    put(&h.base.join("config/edge-root.bin"), &[91; 32]);
    let before = fingerprint(&t.0);
    assert!(install(&h, true, |_, _, _| panic!()).is_err());
    assert_eq!(before, fingerprint(&t.0));
}
#[test]
fn no_partial_writes_on_conflict() {
    let (t, h) = fixture(0);
    put(&h.base.join("control/site.json"), b"user");
    put(&h.base.join("control/independent-export.bin"), b"wrong");
    let before = fingerprint(&t.0);
    let err = install(&h, true, |_, _, _| panic!()).unwrap_err();
    assert!(err.contains("site.json") && err.contains("independent-export.bin"));
    assert_eq!(before, fingerprint(&t.0));
}
#[test]
fn plan_lists_installed_peer_rules() {
    let (_root, h) = fixture(1);
    let planned = install(&h, false, |_, _, _| Ok(())).unwrap();
    let installed = install(&h, true, |_, _, _| Ok(())).unwrap();
    let repeat = install(&h, false, |_, _, _| Ok(())).unwrap();
    let rules = &planned["peer_mappings"];
    assert_eq!(rules, &installed["peer_mappings"]);
    assert_eq!(rules, &repeat["peer_mappings"]);
    for cluster in ["pg17", "drill"] {
        for kind in ["pg_ident", "pg_hba"] {
            let bytes =
                fs::read_to_string(h.base.join(format!("config/{cluster}/{kind}.conf"))).unwrap();
            assert_eq!(
                rules[cluster][kind],
                serde_json::json!(bytes.lines().collect::<Vec<_>>())
            );
        }
    }
    let ident = rules["pg17"]["pg_ident"].as_array().unwrap();
    let hba = rules["pg17"]["pg_hba"].as_array().unwrap();
    for login in ["nex_controller", "nex_import_edge", "nex_import_workspace"] {
        let expected = format!("nex root {login}");
        assert_eq!(
            ident
                .iter()
                .filter(|s| s.as_str().unwrap().ends_with(&format!(" {login}")))
                .collect::<Vec<_>>(),
            vec![&Value::String(expected)]
        );
        assert!(hba.contains(&Value::String(format!(
            "local nex_core {login} peer map=nex"
        ))));
        assert!(!rules["drill"].to_string().contains(login));
    }
    assert!(
        !ident
            .iter()
            .any(|s| s.as_str().unwrap().ends_with(" nex_import"))
    );
    // Only synthetic peer rules, no account paths, credentials or contents.
    // Capture with --nocapture for the isolated Unix socket rehearsal.
    println!(
        "site_peer_rules={}",
        serde_json::json!({
            "pg_ident":ident,"pg_hba":hba
        })
    );
}
#[test]
fn pg_contract_and_failure_retry() {
    let (_root, h) = fixture(2);
    let calls = Cell::new(0);
    assert!(
        install(&h, true, |_, _, _| {
            calls.set(calls.get() + 1);
            Err("fixture".into())
        })
        .is_err()
    );
    let key = fs::read(h.base.join("control/independent-export.bin")).unwrap();
    let again = install(&h, true, |_, _, _| {
        calls.set(calls.get() + 1);
        Ok(())
    })
    .unwrap();
    assert_eq!(calls.get(), 2);
    assert_eq!(again["create"], serde_json::json!([]));
    assert_eq!(
        key,
        fs::read(h.base.join("control/independent-export.bin")).unwrap()
    );
    let sql = fs::read_to_string(h.base.join("control/grants.sql")).unwrap();
    for keyword in [
        "pg_signal_backend",
        "MAINTAIN",
        "nex_import_workspace NOLOGIN",
        "nex_import_edge NOLOGIN",
        "control.provision",
        "NEW.state='sealed'",
    ] {
        assert!(sql.contains(keyword));
    }
    let ident = fs::read_to_string(h.base.join("config/pg17/pg_ident.conf")).unwrap();
    for name in [
        "nex_controller",
        "nex_return_reader",
        "nex_import_edge",
        "nex_import_workspace",
    ] {
        assert!(ident.contains(&format!("nex root {name}")));
    }
    let site = read(&h.base, "control/site.json");
    assert_ne!(
        site["postgres"]["source"]["socket"],
        site["postgres"]["restore"]["socket"]
    );
}
#[test]
fn refuses_live_install_on_windows() {
    assert_ne!(
        setup::entry(&["--apply".into()]),
        std::process::ExitCode::SUCCESS
    );
    assert_ne!(setup::entry(&[]), std::process::ExitCode::SUCCESS);
}

#[test]
fn lost_installed_key_never_regenerated() {
    let (tmp, h) = fixture(0);
    install(&h, true, |_, _, _| Ok(())).unwrap();
    let target = h.base.join("control/independent-export.bin");
    assert!(target.starts_with(&tmp.0));
    fs::remove_file(&target).unwrap();
    let before = fingerprint(&tmp.0);
    assert!(
        install(&h, true, |_, _, _| panic!())
            .unwrap_err()
            .contains("independent-export.bin")
    );
    assert_eq!(before, fingerprint(&tmp.0));
}
#[test]
fn incorrect_account_stops_plan_and_apply() {
    let (tmp, h) = fixture(0);
    let dir = h
        .home
        .join("nexbot/data/account-workspaces")
        .join("a".repeat(64));
    account(&dir, "wrong");
    let before = fingerprint(&tmp.0);
    for mode in [false, true] {
        assert!(
            install(&h, mode, |_, _, _| panic!())
                .unwrap_err()
                .contains("aaaaaaaaaaaa")
        );
    }
    assert_eq!(before, fingerprint(&tmp.0));
}
