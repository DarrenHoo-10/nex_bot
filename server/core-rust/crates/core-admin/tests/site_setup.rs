//! Windows-only rehearsal of the installer. Never invoke a live PG command.
#![cfg(windows)]
#[path = "../src/site/setup.rs"]
mod setup;

use core_admin::switch;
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
            edge_callers: 75,
            work_callers: 76,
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
        assert!(legacy["accounts"].as_array().unwrap().is_empty());
        assert!(
            site["inventory"]["accounts"]
                .as_object()
                .unwrap()
                .is_empty()
        );
        assert!(
            site["inventory"]["databases"]
                .as_object()
                .unwrap()
                .is_empty()
        );
        let preview: Value =
            serde_json::from_slice(&fs::read(installed["preflight"].as_str().unwrap()).unwrap())
                .unwrap();
        assert_eq!(preview["accounts"].as_object().unwrap().len(), size);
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
        serde_json::json!({"pg17":{"pg_ident":ident,"pg_hba":hba},"drill":{
        "pg_ident":rules["drill"]["pg_ident"],"pg_hba":rules["drill"]["pg_hba"]}})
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
    assert!(!h.base.join("control/site.json").exists());
    assert!(!h.base.join("ops/core-site").exists());
    let key = fs::read(h.base.join("control/independent-export.bin")).unwrap();
    let again = install(&h, true, |_, _, _| {
        calls.set(calls.get() + 1);
        Ok(())
    })
    .unwrap();
    assert_eq!(calls.get(), 2);
    assert_eq!(again["create"].as_array().unwrap().len(), 2);
    assert!(h.base.join("control/site.json").is_file());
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

#[test]
fn interrupted_at_each_boundary_resumes_without_replacing_an_installed_key() {
    for index in 0..2000 {
        let (_t, h) = fixture(0);
        let database_ready = Cell::new(false);
        setup::INTERRUPT.set(Some(index));
        let result = install(&h, true, |_, _, _| {
            database_ready.set(true);
            Ok(())
        });
        setup::INTERRUPT.set(None);
        match result {
            Ok(_) => {
                assert!(index > 300);
                eprintln!("verified {index} interruptions");
                return;
            }
            Err(e) => assert!(e.contains("interrupted"), "unexpected {index} {e}"),
        }
        if h.base.join("control/site.json").is_file() {
            assert!(database_ready.get());
            assert!(h.base.join("ops/core-site").is_file());
            assert!(
                install(&h, false, |_, _, _| Ok(())).unwrap()["create"]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
        }
        let existing = fingerprint(&h.base);
        for (path, data) in &existing {
            assert!(
                !path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(".install-")
            );
            if path.extension().is_some_and(|ext| ext == "bin") {
                assert_eq!(data.len(), 32);
            }
        }
        install(&h, true, |_, _, _| Ok(())).unwrap_or_else(|e| panic!("retry {index} {e}"));
        for (path, data) in existing {
            if path.is_file() {
                assert!(fs::read(path).unwrap() == data);
            }
        }
        assert!(h.base.join("control/site.json").is_file());
    }
    panic!("interruptions never converged");
}

#[test]
fn failed_initdb_never_publishes_partial_data() {
    let (_t, h) = fixture(0);
    let pg = h.base.join("pg17");
    let before = fingerprint(&h.base);
    assert!(
        setup::atomic::directory(&pg, h.pg, None, 0o700, |staging| {
            assert_ne!(staging, pg);
            assert!(!pg.exists());
            put(&staging.join("PG_VERSION"), b"17\n");
            Err("failed initdb".into())
        })
        .is_err()
    );
    assert_eq!(fingerprint(&h.base), before);
    setup::atomic::directory(&pg, h.pg, None, 0o700, |staging| {
        put(&staging.join("PG_VERSION"), b"17\n");
        put(&staging.join("global/pg_control"), b"ok");
        Ok(())
    })
    .unwrap();
    assert!(pg.join("global/pg_control").is_file());
}

#[test]
fn changing_preview_cannot_replace_the_stopped_roster() {
    let (_t, h) = fixture(0);
    let first = install(&h, true, |_, _, _| Ok(())).unwrap();
    let site = read(&h.base, "control/site.json");
    let data = h.home.join("nexbot/data");
    let key = hash(&serde_json::json!(["https://user.nexorai.com.cn", "new"]).to_string());
    account(&data.join("account-workspaces").join(&key), "new");
    let db = rusqlite::Connection::open(data.join("core.db")).unwrap();
    db.execute(
        "INSERT INTO attachment_objects VALUES ('b','another','digest')",
        [],
    )
    .unwrap();
    drop(db);
    let old = "d".repeat(64);
    put(
        &data.join("deleted-workspaces").join(format!("{old}.json")),
        serde_json::json!({"key":old,"state":"unknown"})
            .to_string()
            .as_bytes(),
    );
    let before = fingerprint(&h.base);
    let plan = install(&h, false, |_, _, _| Ok(())).unwrap();
    assert_eq!(fingerprint(&h.base), before);
    assert_ne!(plan["preflight"], first["preflight"]);
    assert_eq!(plan["create"].as_array().unwrap().len(), 1);
    let second = install(&h, true, |_, _, _| Ok(())).unwrap();
    assert_eq!(site, read(&h.base, "control/site.json"));
    assert_eq!(second["accounts"], 1);
    let preview: Value =
        serde_json::from_slice(&fs::read(second["preflight"].as_str().unwrap()).unwrap()).unwrap();
    assert_eq!(preview["deletion_intents"][&old]["state"], "unknown");
    assert_eq!(preview["object_versions"]["another"]["sha256"], "digest");
    assert!(
        read(&h.base, "legacy/config.json")["accounts"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn export_loaded_once_and_empty_before_first_cut() {
    let (_t, h) = fixture(0);
    let dir = h.base.join("control");
    let enabled = Cell::new(false);
    let loaded = Cell::new(false);
    let calls = Cell::new(0);
    for _ in 0..2 {
        setup::postgres::load_export(|args| {
            match args[0] {
                "enable" => enabled.set(true),
                "print" => return Ok(loaded.get()),
                "bootstrap" => {
                    assert!(enabled.get());
                    calls.set(calls.get() + 1);
                    loaded.set(true);
                }
                _ => unreachable!(),
            }
            Ok(true)
        })
        .unwrap();
    }
    assert_eq!(calls.get(), 1);
    fs::create_dir_all(&dir).unwrap();
    assert!(setup::idle_export(&dir, &h.base));
    assert!(!dir.join("handoff.db").exists());
    put(&dir.join("handoff.db"), b"invalid");
    assert!(!setup::idle_export(&dir, &h.base));
    assert!(install(&h, true, |_, _, _| panic!()).is_err());
}

#[test]
fn live_or_unpreserved_cut_retains_both_controller_files() {
    let (_t, h) = fixture(0);
    install(&h, true, |_, _, _| Ok(())).unwrap();
    let dir = h.base.join("control");
    let mut s = switch::State::new(Uuid::new_v4(), Uuid::new_v4(), "a".repeat(64), 1).unwrap();
    let mut j = switch::Journal::init(&dir, &s).unwrap();
    put(&dir.join("site.json"), b"switched");
    put(&h.base.join("config/pg17/pg_hba.conf"), b"bound");
    for stage in [
        switch::Step::ImportPublic,
        switch::Step::Preserve,
        switch::Step::Complete,
    ] {
        s.next = stage;
        j.append(&s).unwrap();
        // The running controller owns a Windows-exclusive switch.lock.
        // Read the two protected outputs while keeping that lock held.
        for apply in [true, false] {
            let status = install(&h, apply, |_, _, _| panic!()).unwrap();
            assert_eq!(status["preserved"], true);
            assert_eq!(fs::read(dir.join("site.json")).unwrap(), b"switched");
            assert_eq!(
                fs::read(h.base.join("config/pg17/pg_hba.conf")).unwrap(),
                b"bound"
            );
            assert_eq!(switch::Journal::read(&dir).unwrap().next, stage);
        }
    }
}

#[path = "../src/site/setup/groups.rs"]
mod groups;
use groups::exact_members;
use std::collections::BTreeMap;
#[test]
fn group_membership_is_exact() {
    let mut users = BTreeMap::from([
        ("work".into(), vec![1, 2]),
        ("edge".into(), vec![1, 3]),
        ("desktop".into(), vec![8]),
    ]);
    assert!(exact_members(&users, 2, &["work"]));
    assert!(!exact_members(&users, 2, &["edge"]));
    assert!(!exact_members(&users, 1, &["work", "edge", "shadow"]));
    users.get_mut("desktop").unwrap().push(1);
    assert!(!exact_members(&users, 1, &["work", "edge"]));
}

#[test]
fn missing_legacy_acl_is_repaired_and_other_access_is_rejected() {
    let dir = "drwx------  2 operator staff 64 Dec 27 12:00 legacy";
    assert!(!groups::parse_legacy_acl(dir).unwrap());
    let repaired = format!("{dir}\n 0: user:_nex_edge allow search");
    assert!(groups::parse_legacy_acl(&repaired).unwrap());
    for invalid in [
        format!("{dir}\n 0: user:_nex_shadow allow search"),
        format!("{repaired}\n 1: user:other allow list"),
        format!("{repaired},readattr"),
    ] {
        assert!(groups::parse_legacy_acl(&invalid).is_err());
    }
}

#[test]
fn socket_roles_and_restricted_migration_tool() {
    let (_t, h) = fixture(0);
    let result = install(&h, true, |_, _, _| Ok(())).unwrap();
    let entries = result["create"].as_array().unwrap();
    for (path, mode) in [
        ("run/pg", "uid=73 gid=74 mode=0750"),
        ("run/drill", "uid=73 mode=0700"),
        ("run/edge", "uid=71 gid=75 mode=0750"),
        ("run/workspace", "uid=72 gid=76 mode=0750"),
        ("ops/pg-migrate", "uid=73 mode=0700"),
        ("control/logs/install-pg.log", "uid=0 mode=0600"),
    ] {
        let expected = format!("{} {mode}", h.base.join(path).display());
        assert!(entries.contains(&Value::String(expected)), "{path}");
    }
    let settings = fs::read_to_string(h.base.join("config/drill/postgresql.conf")).unwrap();
    assert!(settings.contains("unix_socket_permissions = 0700"));
    assert!(!settings.contains("_nex_pg_clients"));
}

#[test]
fn interrupted_migrations_grants_and_export_always_recheck() {
    // The fixture database may already have the first migration. The
    // installer must still call migrate on every retry, even after grants.
    for failure in 0..16 {
        let migrated = Cell::new(0);
        let granted = Cell::new(0);
        let verified = Cell::new(false);
        let loaded = Cell::new(false);
        let bootstrap = Cell::new(0);
        let apply = |fault: Option<usize>| {
            let index = Cell::new(0);
            let boundary = || -> Result<(), String> {
                let i = index.get();
                index.set(i + 1);
                if fault == Some(i) {
                    return Err("injected stop".into());
                }
                Ok(())
            };
            setup::postgres::provision(
                || {
                    boundary()?;
                    migrated.set(migrated.get() + 1);
                    boundary()
                },
                || {
                    boundary()?;
                    let pending = granted.get() == 0;
                    boundary()?;
                    Ok(pending)
                },
                || {
                    boundary()?;
                    granted.set(granted.get() + 1);
                    boundary()
                },
                || {
                    boundary()?;
                    verified.set(true);
                    boundary()
                },
            )?;
            setup::postgres::load_export(|args| {
                boundary()?;
                let ok = match args[0] {
                    "enable" => true,
                    "print" => loaded.get(),
                    "bootstrap" => {
                        bootstrap.set(bootstrap.get() + 1);
                        loaded.set(true);
                        true
                    }
                    _ => unreachable!(),
                };
                boundary()?;
                Ok(ok)
            })
        };
        assert!(apply(Some(failure)).is_err());
        let migrations = migrated.get();
        apply(None).unwrap();
        assert_eq!(migrated.get(), migrations + 1);
        assert_eq!(granted.get(), 1);
        assert!(verified.get() && loaded.get());
        assert_eq!(bootstrap.get(), 1);
    }
}
