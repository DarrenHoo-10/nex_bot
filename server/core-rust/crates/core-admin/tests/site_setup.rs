//! Windows-only rehearsal of the installer. Never invoke a live PG command.
#![cfg(windows)]
#[allow(dead_code)]
#[path = "../src/site/legacy_env.rs"]
mod legacy_env;
#[path = "../src/site/setup.rs"]
mod setup;
#[path = "../src/site/template.rs"]
mod template;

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

#[path = "support/site_fixture.rs"]
mod site_fixture;
use site_fixture::{Temp, account, put, site_fixture, write_legacy_launch};

fn fixture(n: usize) -> (Temp, Host) {
    site_fixture(n, setup::profile::PRODUCTION)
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
fn shared_app_is_pinned_once_from_legacy_launch_settings() {
    // 1. Real structure: plist (no EnvironmentVariables) -> run-core.py -> runtime-env.json
    //    with a decoy stock-finance.env that must be ignored.
    for (runtime_env, plist_env, expected) in [
        (
            br#"{"NEX_CORE_PUBLIC_ORIGIN":"https://localhost","NEX_CORE_STOCK_FEISHU_APP_ID":" cli_from_json ","OSS_BUCKET":"private-fixture-bucket"}"#.as_slice(),
            &[][..],
            Some("cli_from_json"),
        ),
        (
            br#"{"NEX_CORE_PUBLIC_ORIGIN":"https://localhost","NEX_CORE_STOCK_FEISHU_APP_ID":"cli_json_wins","OSS_BUCKET":"private-fixture-bucket"}"#,
            &[("NEX_CORE_STOCK_FEISHU_APP_ID", "cli_from_plist")][..],
            Some("cli_json_wins"),
        ),
        (
            br#"{"NEX_CORE_PUBLIC_ORIGIN":"https://localhost","TZ":"Asia/Shanghai","OSS_BUCKET":"private-fixture-bucket"}"#,
            &[("NEX_CORE_STOCK_FEISHU_APP_ID", "cli_from_plist")][..],
            Some("cli_from_plist"),
        ),
        (
            br#"{"NEX_CORE_PUBLIC_ORIGIN":"https://localhost","TZ":"Asia/Shanghai","OSS_BUCKET":"private-fixture-bucket"}"#,
            &[][..],
            None,
        ),
    ] {
        let (_t, mut h) = fixture(0);
        // Empty supplied origin takes NEX_CORE_PUBLIC_ORIGIN from legacy runtime-env.json.
        h.origin.clear();
        write_legacy_launch(&h.home, Some(runtime_env), plist_env);
        let creds_src = h.home.join("nexbot/config/google-adc.json");
        put(&creds_src, br#"{"type":"authorized_user"}"#);
        let mut with_creds: Value = serde_json::from_slice(runtime_env).unwrap();
        with_creds["GOOGLE_APPLICATION_CREDENTIALS"] =
            serde_json::json!(creds_src.to_str().unwrap());
        with_creds["NEX_CORE_TRUST_PROXY"] = serde_json::json!("1");
        with_creds["NODE_USE_ENV_PROXY"] = serde_json::json!("1");
        let with_creds_bytes = serde_json::to_vec(&with_creds).unwrap();
        put(
            &h.home.join("nexbot/config/runtime-env.json"),
            &with_creds_bytes,
        );
        put(
            &h.home.join("nexbot/config/stock-finance.env"),
            b"NEX_CORE_STOCK_FEISHU_APP_ID=cli_decoy_stock_env\n",
        );
        install(&h, true, |_, _, _| Ok(())).unwrap();
        for name in [
            "control/operations.json",
            "config/edge.json",
            "config/workspace.json",
        ] {
            let text = fs::read_to_string(h.base.join(name)).unwrap();
            let settings: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(
                settings.get("shared_feishu_app_id"),
                Some(&serde_json::json!(expected))
            );
            assert!(!text.contains("private-fixture-bucket"));
            assert!(!text.contains("cli_decoy_stock_env"));
        }
        assert_eq!(
            read(&h.base, "config/workspace.json")["origin"],
            "https://localhost"
        );
        assert_eq!(
            read(&h.base, "config/edge.json")["publicOrigin"],
            "https://localhost"
        );
        let edge_env = fs::read_to_string(h.base.join("config/edge.env")).unwrap();
        let work_env = fs::read_to_string(h.base.join("config/workspace.env")).unwrap();
        let legacy_env = fs::read_to_string(h.base.join("legacy/legacy.env")).unwrap();
        assert!(edge_env.contains("NEX_CORE_TRUST_PROXY=1\n"));
        assert!(!edge_env.contains("GOOGLE_APPLICATION_CREDENTIALS="));
        assert!(work_env.contains(&format!(
            "GOOGLE_APPLICATION_CREDENTIALS={}\n",
            h.base
                .join("config/workspace-google-credentials.json")
                .display()
        )));
        assert!(work_env.contains("NODE_USE_ENV_PROXY=1\n"));
        assert!(legacy_env.contains(&format!(
            "GOOGLE_APPLICATION_CREDENTIALS={}\n",
            h.base.join("legacy/google-credentials.json").display()
        )));
        assert!(legacy_env.contains("NODE_USE_ENV_PROXY=1\n"));
        assert!(legacy_env.contains(
            "PATH=/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin\n"
        ));
        assert!(!legacy_env.contains("NEX_CORE_STOCK_FEISHU_APP_ID="));
        assert_eq!(
            fs::read(h.base.join("config/workspace-google-credentials.json")).unwrap(),
            br#"{"type":"authorized_user"}"#
        );
        assert_eq!(
            fs::read(h.base.join("legacy/google-credentials.json")).unwrap(),
            br#"{"type":"authorized_user"}"#
        );
        assert_eq!(
            fs::read_to_string(h.base.join("launchd/cn.nexorai.nexbot-core.launcher.sha256"))
                .unwrap(),
            hash(&fs::read_to_string(h.home.join("nexbot/run-core.py")).unwrap())
        );
        assert_eq!(
            fs::read_to_string(h.base.join("launchd/cn.nexorai.nexbot-core.runtime-env.sha256"))
                .unwrap(),
            hash(std::str::from_utf8(&with_creds_bytes).unwrap())
        );

        // Mutating runtime-env.json after install must fail digest pinning on repeat plan.
        put(
            &h.home.join("nexbot/config/runtime-env.json"),
            br#"{"NEX_CORE_PUBLIC_ORIGIN":"https://localhost","NEX_CORE_STOCK_FEISHU_APP_ID":"cli_drifted"}"#,
        );
        assert!(install(&h, false, |_, _, _| Ok(())).is_err());
    }

    // 2. Supplied origin mismatching legacy NEX_CORE_PUBLIC_ORIGIN must stop before writing.
    let (_t, mut h) = fixture(0);
    h.origin = "https://mismatch.example.invalid".into();
    assert!(install(&h, true, |_, _, _| panic!()).is_err());
    assert!(!h.base.join("control/operations.json").exists());

    // 3. Unknown key in runtime-env.json must fail listing only key names, never values.
    let (_t, h) = fixture(0);
    put(
        &h.home.join("nexbot/config/runtime-env.json"),
        br#"{"NEX_CORE_PUBLIC_ORIGIN":"https://localhost","UNLISTED_FUTURE_KEY":"secret-never-appear"}"#,
    );
    let err = install(&h, true, |_, _, _| panic!()).unwrap_err();
    assert!(err.contains("UNLISTED_FUTURE_KEY"));
    assert!(!err.contains("secret-never-appear"));
    assert!(!h.base.join("control/operations.json").exists());

    // 4. Missing or malformed runtime-env.json must fail closed, never writing null.
    let (_t, h) = fixture(0);
    fs::remove_file(h.home.join("nexbot/config/runtime-env.json")).unwrap();
    assert!(install(&h, true, |_, _, _| panic!()).is_err());
    assert!(!h.base.join("control/operations.json").exists());

    for bad in [
        b"{broken".as_slice(),
        b"[]",
        br#"{"NEX_CORE_PUBLIC_ORIGIN":"https://localhost","NEX_CORE_STOCK_FEISHU_APP_ID":null}"#,
        br#"{"NEX_CORE_PUBLIC_ORIGIN":"https://localhost","NEX_CORE_STOCK_FEISHU_APP_ID":""}"#,
        br#"{"NEX_CORE_PUBLIC_ORIGIN":"https://localhost","NEX_CORE_STOCK_FEISHU_APP_ID":123}"#,
    ] {
        put(&h.home.join("nexbot/config/runtime-env.json"), bad);
        assert!(install(&h, true, |_, _, _| panic!()).is_err());
        assert!(!h.base.join("control/operations.json").exists());
    }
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
    print_rules(rules);
}
// Synthetic rules only, no workspace paths, credentials or contents.
fn print_rules(rules: &Value) {
    let cluster = |name: &str| {
        serde_json::json!({
            "port":rules[name]["port"],
            "pg_ident":rules[name]["pg_ident"],
            "pg_hba":rules[name]["pg_hba"]
        })
    };
    println!(
        "site_peer_rules={}",
        serde_json::json!({"pg17":cluster("pg17"),"drill":cluster("drill")})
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
        setup::postgres::load_export(setup::profile::PRODUCTION, |args| {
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

#[test]
fn preserved_return_never_reprovisions_the_bootstrap_database() {
    let (_t, h) = fixture(0);
    install(&h, true, |_, _, _| Ok(())).unwrap();
    let dir = h.base.join("control");
    let mut state = switch::State::new(Uuid::new_v4(), Uuid::new_v4(), "b".repeat(64), 1).unwrap();
    state.switched = true;
    state.begin_return();
    state.next = switch::Step::Complete;
    state.preserved = true;
    drop(switch::Journal::init(&dir, &state).unwrap());
    assert!(!switch::installation_in_progress(&dir).unwrap());
    let database = format!("nexbot_{}", state.cut_id.simple());
    let site = dir.join("site.json");
    let hba = h.base.join("config/pg17/pg_hba.conf");
    put(
        &site,
        fs::read_to_string(&site)
            .unwrap()
            .replace("nex_core", &database)
            .as_bytes(),
    );
    put(
        &hba,
        format!(
            "local {database} nex_controller peer map=nex\n{}",
            fs::read_to_string(&hba).unwrap()
        )
        .as_bytes(),
    );
    let before = fingerprint(&h.base);
    for apply in [false, true] {
        let result = install(&h, apply, |_, _, _| {
            panic!("must keep sealed logins disabled")
        })
        .unwrap();
        assert_eq!(result["preserved"], true);
        assert!(result["message"].as_str().unwrap().contains("已切回并封存"));
        assert_eq!(before, fingerprint(&h.base));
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
fn legacy_cut_socket_and_config_are_scoped_and_both_parent_acls_are_checked() {
    for profile in [setup::profile::PRODUCTION, setup::profile::DRILL] {
        let (_root, h) = site_fixture(0, profile);
        let plan = install(&h, false, |_, _, _| Ok(())).unwrap();
        assert_eq!(
            plan["legacy_search"],
            serde_json::json!(["legacy", "legacy/cuts"])
        );
        assert!(plan["create"].as_array().unwrap().iter().any(|item| {
            let item = item.as_str().unwrap().replace('\\', "/");
            item.ends_with("/legacy/cuts uid=501 mode=0700")
        }));
        // Existing legacy/ with no cuts/ must still request the second ACL.
        fs::create_dir(h.base.join("legacy")).unwrap();
        let apply = install(&h, true, |_, _, _| Ok(())).unwrap();
        assert_eq!(apply["legacy_search"], serde_json::json!(["legacy/cuts"]));
        assert_eq!(apply["repair_legacy_acl"], true);
        let again = install(&h, false, |_, _, _| Ok(())).unwrap();
        assert_eq!(again["legacy_search"], serde_json::json!([]));
        assert_eq!(again["repair_legacy_acl"], false);
        let launcher = fs::read_to_string(h.base.join("ops/core-launch")).unwrap();
        let check = launcher
            .find(r#"valid_uuid "${cut:-}" || exit 20"#)
            .unwrap();
        let socket = launcher
            .find(r#"socket="$base/legacy/cuts/$cut/legacy.sock""#)
            .unwrap();
        let start = launcher.find(r#"exec "$base/node/bin/node""#).unwrap();
        assert!(check < socket && socket < start);
        assert!(launcher.contains(r#"config="$base/legacy/cuts/$cut/config.json""#));
        assert!(!launcher.contains("$base/legacy/legacy.sock"));
        assert!(launcher.contains(r#"user:_nex_edge allow read,write" "$socket""#));
    }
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
        format!("{repaired},list"),
        format!("{repaired},read"),
        format!("{repaired},directory_inherit"),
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
        ("run/probes", "uid=71 mode=0700"),
        ("control", "uid=0 mode=0700"),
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
            setup::postgres::load_export(setup::profile::PRODUCTION, |args| {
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

#[test]
fn drill_uses_only_its_own_artifacts_and_keeps_the_shared_policy() {
    let (_prod, prod) = fixture(1);
    let (_drill, h) = site_fixture(1, setup::profile::DRILL);
    let before = fingerprint(&h.base);
    let plan = install(&h, false, |_, _, _| Ok(())).unwrap();
    assert_eq!(plan["site_mode"], "drill");
    print_rules(&plan["peer_mappings"]);
    assert_eq!(before, fingerprint(&h.base));
    let result = install(&h, true, |_, _, _| Ok(())).unwrap();
    let reference = install(&prod, true, |_, _, _| Ok(())).unwrap();
    assert_eq!(plan["peer_mappings"], result["peer_mappings"]);
    assert_eq!(reference["template_sha256"], result["template_sha256"]);
    assert_eq!(result["template_sha256"], plan["template_sha256"]);
    let site = read(&h.base, "control/site.json");
    let ops = read(&h.base, "control/operations.json");
    let production = read(&prod.base, "control/site.json");
    assert_eq!(site["mode"], "drill");
    assert_eq!(production["mode"], "production");
    for key in ["operations_sha256", "supervisor_sha256", "wid", "edge"] {
        assert_ne!(site[key], production[key], "{key}");
    }
    let marker = read(&h.base, "source/.nexbot-drill");
    assert_eq!(
        marker,
        serde_json::json!({"wid":site["wid"],"edge":site["edge"]})
    );
    assert!(!prod.home.join("nexbot/data/.nexbot-drill").exists());
    assert_eq!(ops["data"], serde_json::json!(h.base.join("source")));
    assert_eq!(ops["job_prefix"], "cn.nexorai.drill");
    assert_eq!(ops["label"], "cn.nexorai.drill.node");
    assert_eq!(ops["http_port"], 18799);
    assert_eq!(site["postgres"]["source"]["port"], 56432);
    assert_eq!(site["postgres"]["restore"]["port"], 56433);
    assert_eq!(
        read(&h.base, "config/edge.json")["address"],
        "127.0.0.1:18799"
    );
    assert_eq!(
        read(&h.base, "config/workspace.json")["postgres"]["port"],
        56432
    );
    assert!(!h.base.join("legacy/legacy-directory.db").exists());
    assert!(h.base.join("legacy/cuts").is_dir());
    for job in ["edge", "workspace", "legacy", "pg17", "node", "export"] {
        let label = format!("cn.nexorai.drill.{job}");
        let text = fs::read_to_string(h.base.join(format!("launchd/{label}.plist"))).unwrap();
        assert!(text.contains(&label) && text.contains("/Users/Shared/nexbot-drill/"));
    }
    for (path, body) in fingerprint(&h.base) {
        if let Ok(text) = std::str::from_utf8(&body) {
            for term in [
                "/Users/Shared/nexbot-local",
                "cn.nexorai.core.",
                "cn.nexorai.nexbot-core",
                "55432",
                "55433",
                "127.0.0.1:8799",
            ] {
                if (term == "55432" || term == "55433")
                    && !text.contains("port = ")
                    && !text.contains("postgresql://")
                {
                    continue;
                }
                assert!(!text.contains(term), "{} contains {term}", path.display());
            }
        }
    }
    let existing = fingerprint(&h.base);
    assert!(
        install(&h, true, |_, _, _| Ok(())).unwrap()["create"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(existing, fingerprint(&h.base));
}

#[test]
fn workspace_uses_checked_runner_and_pdf_paths_for_each_site() {
    for profile in [setup::profile::PRODUCTION, setup::profile::DRILL] {
        let (_t, h) = site_fixture(0, profile);
        let runner = h.base.join("current/server/core-rust/pi-runner");
        for name in [
            "index.ts",
            "pdf.mjs",
            "node_modules/pdfjs-dist/legacy/build/pdf.mjs",
        ] {
            assert!(setup::profile::check_runner(&h.base).is_err());
            put(&runner.join(name), b"synthetic");
        }
        setup::profile::check_runner(&h.base).unwrap();
        install(&h, true, |_, _, _| Ok(())).unwrap();
        let job = fs::read_to_string(
            h.base
                .join(format!("launchd/{}.workspace.plist", profile.prefix)),
        )
        .unwrap();
        for (key, script) in [
            ("CORE_PI_RUNNER", "index.ts"),
            ("CORE_PDF_READER", "pdf.mjs"),
        ] {
            assert!(job.contains(&format!(
                "<key>{key}</key><string>{}/current/server/core-rust/pi-runner/{script}</string>",
                profile.root
            )));
            put(&runner.join(script), b"");
            assert!(setup::profile::check_runner(&h.base).is_err());
            put(&runner.join(script), b"synthetic");
        }
    }
}

#[test]
fn drill_rejects_crossed_targets_before_provisioning() {
    use setup::profile::{DRILL, PRODUCTION};
    let (_t, mut h) = site_fixture(0, DRILL);
    for invalid in [
        setup::profile::Profile {
            root: PRODUCTION.root,
            ..DRILL
        },
        setup::profile::Profile {
            label: PRODUCTION.label,
            ..DRILL
        },
        setup::profile::Profile {
            prefix: PRODUCTION.prefix,
            ..DRILL
        },
        setup::profile::Profile {
            primary: PRODUCTION.primary,
            ..DRILL
        },
        setup::profile::Profile {
            restore: PRODUCTION.restore,
            ..DRILL
        },
        setup::profile::Profile {
            http: PRODUCTION.http,
            ..DRILL
        },
        PRODUCTION,
    ] {
        h.profile = invalid;
        assert!(install(&h, true, |_, _, _| panic!()).is_err());
    }
    h.profile = DRILL;
    install(&h, true, |_, _, _| Ok(())).unwrap();
    for (file, key, bad) in [
        ("control/site.json", "mode", serde_json::json!("production")),
        (
            "control/operations.json",
            "data",
            serde_json::json!("/Users/operator/nexbot/data"),
        ),
        (
            "control/operations.json",
            "work_socket",
            serde_json::json!("/Users/Shared/nexbot-local/run/workspace/workspace.sock"),
        ),
        (
            "control/operations.json",
            "pg_data",
            serde_json::json!("/Users/Shared/nexbot-local/pg17"),
        ),
        (
            "source/.nexbot-drill",
            "edge",
            serde_json::json!(Uuid::nil()),
        ),
    ] {
        let path = h.base.join(file);
        let bytes = fs::read(&path).unwrap();
        let mut json = read(&h.base, file);
        json[key] = bad;
        put(&path, &serde_json::to_vec_pretty(&json).unwrap());
        assert!(
            install(&h, true, |_, _, _| panic!()).is_err(),
            "{file} {key}"
        );
        put(&path, &bytes);
    }
    fs::remove_file(h.base.join("source/.nexbot-drill")).unwrap();
    assert!(install(&h, true, |_, _, _| panic!()).is_err());
}

#[test]
fn production_rejects_marker_and_unclosed_test_sources() {
    let (_t, h) = fixture(0);
    let data = h.home.join("nexbot/data");
    for name in [
        "core.db-wal",
        "core.db-shm",
        "core.db-journal",
        ".nexbot-drill",
    ] {
        let path = data.join(name);
        put(&path, b"pending");
        assert!(install(&h, false, |_, _, _| panic!()).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"pending");
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn retry_after_drill_publication_failure_keeps_identifiers() {
    let (_t, h) = site_fixture(1, setup::profile::DRILL);
    assert!(install(&h, true, |_, _, _| Err("before publish".to_owned())).is_err());
    let marker = read(&h.base, "source/.nexbot-drill");
    assert!(!h.base.join("control/site.json").exists());
    install(&h, true, |_, _, _| Ok(())).unwrap();
    assert_eq!(marker, read(&h.base, "source/.nexbot-drill"));
    assert_eq!(marker["wid"], read(&h.base, "control/site.json")["wid"]);
}

#[test]
fn root_traversal_requires_named_search_only() {
    assert_eq!(
        groups::missing_search("root\n 0: user:_nex_edge allow search", "operator")
            .unwrap()
            .len(),
        4
    );
    for rule in [
        "group:everyone allow search",
        "user:other allow search",
        "user:_nex_edge allow read,search",
        "user:_nex_pg allow search\n 1: user:_nex_pg allow search",
    ] {
        assert!(groups::missing_search(&format!("root\n 0: {rule}"), "operator").is_err());
    }
}

#[test]
fn supply_static_templates_bind_original_identity_and_separate_keys() {
    use std::collections::BTreeSet;
    for profile in [setup::profile::PRODUCTION, setup::profile::DRILL] {
        let (_temp, h) = site_fixture(0, profile);
        let data = if profile == setup::profile::DRILL {
            h.base.join("source")
        } else {
            h.home.join("nexbot/data")
        };
        rusqlite::Connection::open(data.join("core.db"))
            .unwrap()
            .execute("UPDATE workspaces SET core_id='original-core'", [])
            .unwrap();
        let status = install(&h, true, |_, _, _| Ok(())).unwrap();
        let g = read(&h.base, "config/edge.json");
        let w = read(&h.base, "config/workspace.json");
        let site = read(&h.base, "control/site.json");
        let manifest = fs::read_to_string(h.base.join("current/manifest.json")).unwrap();
        assert_eq!(site["release"], hash(&manifest));
        assert_eq!(g["uiRoot"], serde_json::json!(h.base.join("current/ui")));
        assert!(w.get("uiRoot").is_none());
        assert_eq!(w["workspaceCoreId"], "original-core");
        assert_ne!(w["wid"], w["workspaceCoreId"]);
        let vault = fs::read(data.join("vault-key.bin")).unwrap();
        let mut unique = BTreeSet::from([vault.clone()]);
        for path in [
            "config/routes.bin",
            "control/independent-export.bin",
            "config/legacy.bin",
        ] {
            assert!(unique.insert(fs::read(h.base.join(path)).unwrap()));
        }
        for (role, config) in [("edge", &g), ("workspace", &w)] {
            assert_eq!(config["publicCoreId"], "original-core");
            assert_eq!(config["release"], site["release"]);
            assert_eq!(
                config["rootKey"],
                serde_json::json!(h.base.join(format!("config/{role}-root.bin")))
            );
            assert!(fs::read(config["rootKey"].as_str().unwrap()).unwrap() == vault);
            for dynamic in [
                "cutId",
                "cutEpoch",
                "frozen",
                "wecom_inventory",
                "wecom_inventory_sha256",
            ] {
                assert!(config.get(dynamic).is_none());
            }
            for (field, purpose) in [
                ("gToWKey", "g-to-w"),
                ("wToGKey", "w-to-g"),
                ("bridgeKey", "bridge"),
            ] {
                assert_eq!(
                    config[field],
                    serde_json::json!(h.base.join(format!("config/{role}-{purpose}.bin")))
                );
                let bytes = fs::read(config[field].as_str().unwrap()).unwrap();
                assert!(bytes.len() == 32 && bytes.iter().any(|b| *b != 0));
                if role == "edge" {
                    assert!(unique.insert(bytes));
                } else {
                    assert!(bytes == fs::read(g[field].as_str().unwrap()).unwrap());
                }
            }
        }
        assert_eq!(unique.len(), 7);
        let pins = read(&h.base, "control/inventory/service-keys.json");
        for digest in pins["sha256"].as_object().unwrap().values() {
            assert!(!status.to_string().contains(digest.as_str().unwrap()));
        }
        let before = fingerprint(&h.base);
        assert!(
            install(&h, true, |_, _, _| Ok(())).unwrap()["create"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert!(before == fingerprint(&h.base));
    }
}

fn supply_rejects_without_changes(h: &Host) {
    let before = fingerprint(&h.base);
    for apply in [false, true] {
        assert!(install(h, apply, |_, _, _| panic!("must stop before database")).is_err());
        assert!(before == fingerprint(&h.base));
    }
}

fn with_credentials() -> (Temp, Host) {
    let (temp, h) = fixture(0);
    let adc = h.home.join("nexbot/config/fixture-google.json");
    put(&adc, br#"{"project_id":"fixture"}"#);
    let env = serde_json::json!({
        "NEX_CORE_PUBLIC_ORIGIN":"https://localhost",
        "NEX_CORE_STOCK_FEISHU_APP_ID":"cli_fixture",
        "NEX_CORE_TRUST_PROXY":"1",
        "GOOGLE_APPLICATION_CREDENTIALS":adc
    });
    put(
        &h.home.join("nexbot/config/runtime-env.json"),
        env.to_string().as_bytes(),
    );
    (temp, h)
}

#[test]
fn supply_sealed_prefix_refuses_lost_inputs_before_any_repair() {
    let (_temp, h) = with_credentials();
    let base = &h.base;
    let plan = install(&h, false, |_, _, _| Ok(())).unwrap();
    assert!(install(&h, true, |_, _, _| Err("interrupt".into())).is_err());
    let preview = PathBuf::from(plan["preflight"].as_str().unwrap());
    fs::remove_file(preview).unwrap();
    for name in [
        "template.sha256",
        "inventory/protection.json",
        "inventory/handoff.json",
        "inventory/object_versions.json",
        "inventory/deletion_intents.json",
    ] {
        fs::remove_file(base.join("control").join(name)).unwrap();
    }
    // At the very first configuration inventory, no later inventory,
    // preview, policy, supervisor or site.json has been written.
    for name in [
        "launchd/cn.nexorai.nexbot-core.sha256",
        "launchd/cn.nexorai.nexbot-core.launcher.sha256",
        "launchd/cn.nexorai.nexbot-core.runtime-env.sha256",
        "launchd/cn.nexorai.nexbot-core.google-credentials.sha256",
        "launchd/cn.nexorai.nexbot-core.edge-env.sha256",
        "launchd/cn.nexorai.nexbot-core.workspace-env.sha256",
        "launchd/cn.nexorai.nexbot-core.legacy-env.sha256",
        "launchd/cn.nexorai.core.pg17.plist",
        "config/edge.env",
        "config/workspace.env",
        "legacy/legacy.env",
        "config/workspace-google-credentials.json",
        "legacy/google-credentials.json",
        "config/pg17/pg_hba.conf",
        "config/pg17/pg_ident.conf",
        "config/pg17/postgresql.conf",
        "config/drill/pg_hba.conf",
        "config/drill/pg_ident.conf",
        "config/drill/postgresql.conf",
        "ops/pg-migrate",
        "control/grants.sql",
        "ops/hooks/node-return",
        "ops/hooks/inspect.sha256",
        "ops/core-launch",
        "ops/core-switch",
        "ops/core-admin",
        "ops/importer",
        "ops/probes",
        "ops/return-cleaner.mjs",
    ] {
        let path = base.join(name);
        let original = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        supply_rejects_without_changes(&h);
        put(&path, &original);
    }
    let next = install(&h, false, |_, _, _| Ok(())).unwrap();
    assert_eq!(next["create"].as_array().unwrap().len(), 8);
    install(&h, true, |_, _, _| Ok(())).unwrap();
    for name in [
        "deletion_intents",
        "object_versions",
        "handoff",
        "protection",
    ] {
        let path = base.join(format!("control/inventory/{name}.json"));
        let bytes = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        supply_rejects_without_changes(&h);
        put(&path, &bytes);
    }
    // A writable log can grow or rotate without changing the sealed plan.
    fs::remove_file(base.join("log/drill/startup.log")).unwrap();
    install(&h, true, |_, _, _| {
        put(&base.join("control/logs/install-pg.log"), b"fixture log");
        Ok(())
    })
    .unwrap();
    assert!(
        install(&h, true, |_, _, _| Ok(())).unwrap()["create"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn supply_real_publish_interruption_only_resumes_the_unpublished_suffix() {
    let (_temp, h) = site_fixture(0, setup::profile::DRILL);
    let site = h.base.join("control/site.json");
    let supervisor = h.base.join("ops/core-site");
    let result = install(&h, true, |_, _, _| {
        // Interrupt at the first atomic publication, after the core-site rename.
        setup::INTERRUPT.set(Some(7));
        Ok(())
    });
    setup::INTERRUPT.set(None);
    assert_eq!(
        result.unwrap_err(),
        format!("{} interrupted after rename", supervisor.display())
    );
    assert!(!site.exists());
    let original = fs::read(&supervisor).unwrap();
    let plan = install(&h, false, |_, _, _| Ok(())).unwrap();
    assert_eq!(plan["create"].as_array().unwrap().len(), 1);
    let path = h.base.join("control/inventory/protection.json");
    let saved = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    supply_rejects_without_changes(&h);
    put(&path, &saved);
    let result = install(&h, true, |_, _, _| {
        put(&supervisor, b"stale");
        Ok(())
    });
    assert!(result.is_err() && !site.exists());
    put(&supervisor, &original);
    install(&h, true, |_, _, _| Ok(())).unwrap();
    assert!(site.is_file());
    assert_eq!(fs::read(supervisor).unwrap(), original);
}

#[test]
fn supply_sealed_site_never_repins_changed_inputs_with_missing_copies() {
    let (_temp, h) = with_credentials();
    install(&h, true, |_, _, _| Ok(())).unwrap();
    let base = &h.base;
    let env = h.home.join("nexbot/config/runtime-env.json");
    let original = fs::read(&env).unwrap();
    let mut data: Value = serde_json::from_slice(&original).unwrap();
    data["NEX_CORE_TRUST_PROXY"] = Value::String("0".into());
    put(&env, data.to_string().as_bytes());
    let mut removed = Vec::new();
    for name in [
        "config/edge.env",
        "launchd/cn.nexorai.nexbot-core.runtime-env.sha256",
        "launchd/cn.nexorai.nexbot-core.edge-env.sha256",
    ] {
        let path = base.join(name);
        removed.push((path.clone(), fs::read(&path).unwrap()));
        fs::remove_file(&path).unwrap();
    }
    supply_rejects_without_changes(&h);
    put(&env, &original);
    for (path, bytes) in removed {
        put(&path, &bytes);
    }
    install(&h, false, |_, _, _| Ok(())).unwrap();
    let launcher = h.home.join("nexbot/run-core.py");
    let script = fs::read_to_string(&launcher).unwrap();
    for name in ["service.js", "workspaces.js"] {
        put(
            &h.home.join("nexbot/releases/other/core").join(name),
            &fs::read(base.join("node/core").join(name)).unwrap(),
        );
    }
    put(
        &launcher,
        script.replace("release-fixture", "other").as_bytes(),
    );
    fs::remove_file(base.join("launchd/cn.nexorai.nexbot-core.launcher.sha256")).unwrap();
    supply_rejects_without_changes(&h);
}

#[test]
fn supply_callback_cannot_replace_or_drop_staged_security_files() {
    let (_temp, h) = with_credentials();
    let base = &h.base;
    let unpublished = || {
        assert!(!base.join("control/site.json").exists());
        assert!(!base.join("ops/core-site").exists());
    };
    assert!(install(&h, true, |_, _, _| Err("interrupted".into())).is_err());
    for path in [
        h.home.join("nexbot/config/runtime-env.json"),
        h.home.join("nexbot/config/fixture-google.json"),
        h.home
            .join("Library/LaunchAgents/cn.nexorai.nexbot-core.plist"),
        base.join("config/edge.env"),
        base.join("config/workspace.env"),
        base.join("legacy/legacy.env"),
        base.join("launchd/cn.nexorai.nexbot-core.workspace-env.sha256"),
        base.join("config/workspace-google-credentials.json"),
        base.join("legacy/google-credentials.json"),
        base.join("config/pg17/pg_ident.conf"),
        base.join("config/drill/pg_hba.conf"),
        base.join("config/pg17/postgresql.conf"),
        base.join("config/drill/postgresql.conf"),
        base.join("ops/pg-migrate"),
        base.join("ops/core-launch"),
        base.join("ops/hooks/import.sha256"),
        base.join("current/bin/importer"),
        base.join("ops/probes"),
        base.join("control/inventory/handoff.json"),
        base.join("current/migrations/0001_fixture.sql"),
    ] {
        let bytes = fs::read(&path).unwrap();
        for delete in [false, true] {
            let mut entered = false;
            let result = install(&h, true, |_, _, _| {
                entered = true;
                if delete {
                    fs::remove_file(&path).unwrap();
                } else {
                    let mut replacement = bytes.clone();
                    if replacement.is_empty() {
                        replacement.push(1);
                    } else {
                        replacement[0] ^= 1;
                    }
                    put(&path, &replacement);
                }
                Ok(())
            });
            assert!(
                entered && result.is_err(),
                "{} delete={delete}",
                path.display()
            );
            unpublished();
            put(&path, &bytes);
        }
    }
    let extra = base.join("current/migrations/0002_extra.sql");
    assert!(
        install(&h, true, |_, _, _| {
            put(&extra, b"-- extra");
            Ok(())
        })
        .is_err()
    );
    unpublished();
    fs::remove_file(extra).unwrap();
    let link = base.join("other-copy");
    let result = install(&h, true, |_, _, _| {
        fs::hard_link(base.join("config/pg17/pg_ident.conf"), &link).unwrap();
        Ok(())
    });
    assert!(result.is_err());
    unpublished();
    fs::remove_file(link).unwrap();
    install(&h, true, |_, _, _| Ok(())).unwrap();
}

#[test]
fn supply_callback_cannot_repin_source_and_copies_together() {
    let (_temp, h) = with_credentials();
    let base = &h.base;
    let site = base.join("control/site.json");
    let command = base.join("ops/core-site");
    let adc = h.home.join("nexbot/config/fixture-google.json");
    let pin = base.join("launchd/cn.nexorai.nexbot-core.google-credentials.sha256");
    let original = fs::read_to_string(&adc).unwrap();
    let replace = |data: &str| {
        for p in [
            &adc,
            &base.join("config/workspace-google-credentials.json"),
            &base.join("legacy/google-credentials.json"),
        ] {
            put(p, data.as_bytes());
        }
        put(&pin, hash(data).as_bytes());
    };
    let mut entered = false;
    let result = install(&h, true, |_, _, _| {
        entered = true;
        replace(r#"{"project_id":"changed"}"#);
        Ok(())
    });
    assert!(entered && result.is_err() && !site.exists() && !command.exists());
    replace(&original);
    install(&h, true, |_, _, _| Ok(())).unwrap();
    let published = (fs::read(&site).unwrap(), fs::read(&command).unwrap());
    let env = h.home.join("nexbot/config/runtime-env.json");
    let env_pin = base.join("launchd/cn.nexorai.nexbot-core.runtime-env.sha256");
    let raw = fs::read_to_string(&env).unwrap();
    for changed in [
        format!("{raw}\n"),
        raw.replace("https://localhost", "https://new.invalid"),
        raw.replace("cli_fixture", "cli_other"),
    ] {
        assert_ne!(changed, raw);
        let mut called = false;
        let result = install(&h, true, |_, _, _| {
            called = true;
            put(&env, changed.as_bytes());
            put(&env_pin, hash(&changed).as_bytes());
            Ok(())
        });
        assert!(called && result.is_err());
        assert_eq!(
            (fs::read(&site).unwrap(), fs::read(&command).unwrap()),
            published
        );
        put(&env, raw.as_bytes());
        put(&env_pin, hash(&raw).as_bytes());
    }
    install(&h, true, |_, _, _| Ok(())).unwrap();
}

#[test]
fn supply_callback_keeps_unconfigured_credentials_absent() {
    let (_temp, h) = fixture(0);
    let path = h.base.join("legacy/google-credentials.json");
    let result = install(&h, true, |_, _, _| {
        put(&path, b"{}");
        Ok(())
    });
    assert!(result.is_err() && path.is_file());
    assert!(!h.base.join("ops/core-site").exists());
    assert!(!h.base.join("control/site.json").exists());
    supply_rejects_without_changes(&h);
    fs::remove_file(path).unwrap();
    install(&h, true, |_, _, _| Ok(())).unwrap();
}

#[test]
fn supply_requires_both_provisioned_roots_and_distinct_purposes() {
    let (_temp, h) = fixture(0);
    let root = h.base.join("config/workspace-root.bin");
    fs::remove_file(&root).unwrap();
    supply_rejects_without_changes(&h);
    for bytes in [vec![0; 32], vec![49; 31], vec![53; 32]] {
        put(&root, &bytes);
        supply_rejects_without_changes(&h);
    }
    put(&root, &[49; 32]);
    let from = h.base.join("config/edge-bridge.bin");
    let to = h.base.join("config/workspace-bridge.bin");
    for bytes in [vec![0; 32], vec![31; 33], vec![49; 32]] {
        put(&from, &bytes);
        supply_rejects_without_changes(&h);
    }
    put(&from, &[12; 32]);
    put(&to, &[13; 32]);
    supply_rejects_without_changes(&h);
    put(&to, &[12; 32]);
    for path in [
        "config/edge-g-to-w.bin",
        "config/workspace-w-to-g.bin",
        "config/routes.bin",
        "config/legacy.bin",
        "control/independent-export.bin",
    ] {
        let target = h.base.join(path);
        put(&target, &[12; 32]);
        supply_rejects_without_changes(&h);
        fs::remove_file(target).unwrap();
    }
}

#[test]
fn supply_can_resume_before_pin_but_never_replace_sealed_material() {
    let (_temp, h) = fixture(0);
    let first = h.base.join("config/edge-g-to-w.bin");
    let second = h.base.join("config/workspace-g-to-w.bin");
    put(&first, &[71; 32]);
    assert!(install(&h, true, |_, _, _| Err("database interrupted".into())).is_err());
    assert!(!h.base.join("control/site.json").exists());
    assert!(fs::read(&second).unwrap() == [71; 32]);
    fs::remove_file(&second).unwrap();
    supply_rejects_without_changes(&h);
    put(&second, &[71; 32]);
    install(&h, true, |_, _, _| Ok(())).unwrap();
    for name in [
        "config/edge-root.bin",
        "config/workspace-root.bin",
        "config/routes.bin",
        "config/edge-bridge.bin",
        "config/workspace-bridge.bin",
        "config/edge-w-to-g.bin",
        "config/workspace-w-to-g.bin",
        "config/edge-g-to-w.bin",
        "config/workspace-g-to-w.bin",
        "control/inventory/service-keys.json",
        "config/workspace.json",
        "config/edge.json",
        "control/inventory/configuration.json",
    ] {
        let path = h.base.join(name);
        let bytes = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        supply_rejects_without_changes(&h);
        put(&path, &bytes);
    }
    put(&first, &[87; 32]);
    supply_rejects_without_changes(&h);
    put(&second, &[87; 32]);
    supply_rejects_without_changes(&h);
}

#[test]
fn supply_manifest_binds_the_whole_ui_and_both_node_artifacts() {
    let (_temp, h) = fixture(0);
    let base = &h.base;
    let manifest = base.join("current/manifest.json");
    let raw = fs::read_to_string(&manifest).unwrap();
    let parsed = read(base, "current/manifest.json");
    assert_eq!(setup::release::verify(base).unwrap(), hash(&raw));
    for name in [
        "current/ui/index.html",
        "current/ui/personal.html",
        "current/ui/html-preview.html",
        "current/ui/assets/main.js",
        "node/core/service.js",
        "node/core/workspaces.js",
    ] {
        let path = base.join(name);
        let original = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        supply_rejects_without_changes(&h);
        put(&path, b"changed");
        supply_rejects_without_changes(&h);
        put(&path, &original);
    }
    let extra = base.join("current/ui/unlisted.js");
    put(&extra, b"not in release");
    supply_rejects_without_changes(&h);
    fs::remove_file(extra).unwrap();
    let service = hash("{}");
    for invalid in [
        "{}".to_owned(),
        raw.replace(&service, &service.to_uppercase()),
        serde_json::json!({"ui":parsed["ui"], "nodeReturn":[1,service,hash("fixture-workspaces")]})
            .to_string(),
        serde_json::json!({"ui":[1,parsed["ui"]["files"]], "nodeReturn":parsed["nodeReturn"]})
            .to_string(),
        serde_json::json!([parsed["ui"], parsed["nodeReturn"]]).to_string(),
        format!("{raw}null"),
        raw.replace("index.html", "../index.html"),
        raw.replace("\"nodeReturn\":", "\"nodeReturn\": {}, \"nodeReturn\":"),
        raw.replace("\"index.html\":", "\"index.html\":\"bad\", \"index.html\":"),
        raw.replace(
            "\"serviceSha256\":",
            "\"serviceSha256\":\"bad\", \"serviceSha256\":",
        ),
        raw.replace(
            "\"workspacesSha256\":",
            "\"extra\":true, \"workspacesSha256\":",
        ),
        raw.replace("\"version\": 1", "\"version\": 2"),
    ] {
        assert_ne!(raw, invalid);
        put(&manifest, invalid.as_bytes());
        supply_rejects_without_changes(&h);
    }
    put(&manifest, raw.as_bytes());
    install(&h, true, |_, _, _| Ok(())).unwrap();
    put(&manifest, parsed.to_string().as_bytes());
    supply_rejects_without_changes(&h);
}

#[test]
fn supply_rechecks_service_owned_files_before_publication() {
    for name in ["config/edge-g-to-w.bin", "config/workspace.json"] {
        let (_temp, h) = fixture(0);
        let path = h.base.join(name);
        let mut saved = Vec::new();
        let result = install(&h, true, |_, _, _| {
            saved = fs::read(&path).unwrap();
            put(&path, &[88; 32]);
            Ok(())
        });
        assert!(result.is_err());
        assert!(!h.base.join("control/site.json").exists());
        assert!(!h.base.join("ops/core-site").exists());
        supply_rejects_without_changes(&h);
        put(&path, &saved);
        install(&h, true, |_, _, _| Ok(())).unwrap();
    }
}

#[test]
fn supply_ordinary_return_requires_the_independent_launcher_pair() {
    use std::os::windows::fs::symlink_file;
    let (_temp, h) = fixture(0);
    let chosen = h.home.join("nexbot/releases/release-fixture/core");
    let other = h.home.join("other-copy");
    for name in ["service.js", "workspaces.js"] {
        let path = chosen.join(name);
        let bytes = fs::read(&path).unwrap();
        assert_eq!(
            bytes,
            fs::read(h.base.join("node/core").join(name)).unwrap()
        );
        fs::remove_file(&path).unwrap();
        supply_rejects_without_changes(&h);
        for bad in [b"".as_slice(), b"old-version"] {
            put(&path, bad);
            supply_rejects_without_changes(&h);
        }
        put(&path, &bytes);
        fs::hard_link(&path, &other).unwrap();
        supply_rejects_without_changes(&h);
        fs::remove_file(&other).unwrap();
        fs::remove_file(&path).unwrap();
        symlink_file(h.base.join("node/core").join(name), &path).unwrap();
        supply_rejects_without_changes(&h);
        fs::remove_file(&path).unwrap();
        put(&path, &bytes);
    }
    // A valid installed pair elsewhere cannot substitute for the one
    // actually selected by both chdir and execve.
    let launcher = h.home.join("nexbot/run-core.py");
    let script = fs::read_to_string(&launcher).unwrap();
    put(
        &launcher,
        script.replace("release-fixture", "other").as_bytes(),
    );
    supply_rejects_without_changes(&h);
    for name in ["service.js", "workspaces.js"] {
        put(
            &h.home.join("nexbot/releases/other/core").join(name),
            &fs::read(chosen.join(name)).unwrap(),
        );
    }
    install(&h, false, |_, _, _| Ok(())).unwrap();
    install(&h, true, |_, _, _| Ok(())).unwrap();
}

#[test]
fn supply_ordinary_launcher_and_image_are_rechecked_after_staging() {
    let (_temp, h) = fixture(0);
    let release = h.home.join("nexbot/releases/release-fixture/core");
    let launcher = h.home.join("nexbot/run-core.py");
    let script = fs::read_to_string(&launcher).unwrap();
    for name in ["service.js", "workspaces.js"] {
        let path = release.join(name);
        let bytes = fs::read(&path).unwrap();
        let result = install(&h, true, |_, _, _| {
            put(&path, b"replaced");
            Ok(())
        });
        assert!(result.is_err());
        assert!(!h.base.join("control/site.json").exists());
        assert!(!h.base.join("ops/core-site").exists());
        supply_rejects_without_changes(&h);
        put(&path, &bytes);
        put(
            &h.home.join("nexbot/releases/other/core").join(name),
            &bytes,
        );
    }
    // The two releases have identical bytes, but the launcher's pin changed.
    let result = install(&h, true, |_, _, _| {
        put(
            &launcher,
            script.replace("release-fixture", "other").as_bytes(),
        );
        Ok(())
    });
    assert!(result.is_err());
    assert!(!h.base.join("control/site.json").exists());
    assert!(!h.base.join("ops/core-site").exists());
    supply_rejects_without_changes(&h);
    put(&launcher, script.as_bytes());
    install(&h, true, |_, _, _| Ok(())).unwrap();
}

#[test]
fn supply_sealed_configuration_cannot_be_recreated_without_site_json() {
    for published in [false, true] {
        let (_temp, h) = fixture(0);
        let installed = install(&h, true, |_, _, _| {
            if published {
                Ok(())
            } else {
                Err("database interrupted".into())
            }
        });
        let site = h.base.join("control/site.json");
        if published {
            installed.unwrap();
            fs::remove_file(&site).unwrap();
        } else {
            assert_eq!(installed.unwrap_err(), "database interrupted");
        }
        assert!(!site.exists());
        for name in [
            "legacy/config.json",
            "config/edge.json",
            "config/workspace.json",
            "control/operations.json",
            "control/inventory/configuration.json",
        ] {
            let path = h.base.join(name);
            let saved = fs::read(&path).unwrap();
            fs::remove_file(&path).unwrap();
            supply_rejects_without_changes(&h);
            put(&path, &saved);
        }
        if published {
            let pin = h.base.join("control/template.sha256");
            let saved = fs::read(&pin).unwrap();
            fs::remove_file(&pin).unwrap();
            supply_rejects_without_changes(&h);
            put(&pin, &saved);
        }
        // Interrupted before site.json but with all prior files intact.
        install(&h, true, |_, _, _| Ok(())).unwrap();
        assert!(site.is_file());
    }
}

#[test]
fn supply_first_configuration_inventory_seals_templates_but_not_a_partial_install() {
    let (_temp, h) = fixture(0);
    let plan = install(&h, false, |_, _, _| Ok(())).unwrap();
    assert!(install(&h, true, |_, _, _| Err("database interrupted".into())).is_err());
    // Reconstruct the exact prefix up to the first configuration inventory.
    let base = &h.base;
    let preview = PathBuf::from(plan["preflight"].as_str().unwrap());
    assert!(preview.starts_with(base.join("control/preflight")));
    let saved_preview = fs::read(&preview).unwrap();
    fs::remove_file(&preview).unwrap();
    for name in [
        "template.sha256",
        "inventory/deletion_intents.json",
        "inventory/object_versions.json",
        "inventory/handoff.json",
        "inventory/protection.json",
    ] {
        fs::remove_file(base.join("control").join(name)).unwrap();
    }
    let edge = base.join("config/edge.json");
    let original = fs::read(&edge).unwrap();
    fs::remove_file(&edge).unwrap();
    supply_rejects_without_changes(&h);
    fs::remove_file(base.join("control/inventory/configuration.json")).unwrap();
    put(&preview, &saved_preview);
    supply_rejects_without_changes(&h);
    fs::remove_file(&preview).unwrap();
    // A legitimate partial first installation has only the earlier prefix.
    for name in ["config/workspace.json", "control/operations.json"] {
        fs::remove_file(base.join(name)).unwrap();
    }
    let before = fingerprint(base);
    install(&h, false, |_, _, _| Ok(())).unwrap();
    assert!(before == fingerprint(base));
    install(&h, true, |_, _, _| Ok(())).unwrap();
    assert!(fs::read(edge).unwrap() == original);
    assert!(base.join("control/site.json").is_file());
}

#[test]
fn supply_checks_policy_after_the_database_callback() {
    let (_temp, h) = fixture(0);
    let pin = h.base.join("control/template.sha256");
    let result = install(&h, true, |_, _, _| {
        put(&pin, b"changed");
        Ok(())
    });
    assert_eq!(
        result.unwrap_err(),
        "template pin changed during database setup"
    );
    assert!(!h.base.join("control/site.json").exists());
    assert!(!h.base.join("ops/core-site").exists());
    supply_rejects_without_changes(&h);
}

#[test]
fn supply_rechecks_the_pinned_release_after_database_and_on_retry() {
    for profile in [setup::profile::PRODUCTION, setup::profile::DRILL] {
        let (_temp, h) = site_fixture(0, profile);
        let manifest = h.base.join("current/manifest.json");
        let original = fs::read_to_string(&manifest).unwrap();
        let preview = h.base.join("current/ui/html-preview.html");
        let bytes = fs::read(&preview).unwrap();
        let unpublished = || {
            assert!(!h.base.join("control/site.json").exists());
            assert!(!h.base.join("ops/core-site").exists());
        };
        // The first callback is interrupted after staging the templates.
        assert_eq!(
            install(&h, true, |_, _, _| Err("database interrupted".into())).unwrap_err(),
            "database interrupted"
        );
        unpublished();
        put(&preview, b"other-preview");
        supply_rejects_without_changes(&h);
        put(&preview, &bytes);

        // With the manifest unchanged, a second full artifact check is needed.
        let mut called = false;
        let result = install(&h, true, |_, _, _| {
            called = true;
            put(&preview, b"other-preview");
            Ok(())
        });
        assert!(called && result.is_err());
        unpublished();
        put(&preview, &bytes);

        // Even a valid manifest with the same parsed fields must match the
        // original bytes. The interrupted installation cannot adopt new pins.
        let replacement = format!("{original}\n");
        let result = install(&h, true, |_, _, _| {
            put(&manifest, replacement.as_bytes());
            Ok(())
        });
        assert_eq!(setup::release::verify(&h.base).unwrap(), hash(&replacement));
        assert_eq!(result.unwrap_err(), "release changed during database setup");
        unpublished();
        supply_rejects_without_changes(&h);
        put(&manifest, original.as_bytes());
        install(&h, true, |_, _, _| Ok(())).unwrap();
        assert_eq!(
            read(&h.base, "control/site.json")["release"],
            hash(&original)
        );
        assert_eq!(fs::read_to_string(&manifest).unwrap(), original);
    }
}

#[test]
fn supply_rejects_owner_placeholders_before_installation() {
    let (_reference, installed) = fixture(0);
    install(&installed, true, |_, _, _| Ok(())).unwrap();
    let legacy = read(&installed.base, "legacy/config.json");
    let (_temp, h) = fixture(0);
    for core in [
        "personal",
        legacy["primaryWid"].as_str().unwrap(),
        legacy["primaryKey"].as_str().unwrap(),
        " leading",
        "trailing ",
        "embedded\nline",
    ] {
        rusqlite::Connection::open(h.home.join("nexbot/data/core.db"))
            .unwrap()
            .execute("UPDATE workspaces SET core_id=?1", [core])
            .unwrap();
        supply_rejects_without_changes(&h);
    }
}

#[test]
fn supply_manifest_limits_and_distinct_keys_apply_to_the_original_bytes() {
    let (_temp, h) = fixture(0);
    let path = h.base.join("current/manifest.json");
    let raw = fs::read_to_string(&path).unwrap();
    assert_eq!(raw.len(), 598);
    assert_eq!(
        setup::release::verify(&h.base).unwrap(),
        "493c69acee8027575d678584cd6e15626ad00d209fee9dd8a9aafe28bf45f902"
    );
    let mut full = raw.clone();
    full.push_str(&" ".repeat((1 << 20) - raw.len()));
    put(&path, full.as_bytes());
    assert_eq!(setup::release::verify(&h.base).unwrap(), hash(&full));
    full.push(' ');
    put(&path, full.as_bytes());
    assert!(setup::release::verify(&h.base).is_err());
    for bad in [
        String::new(),
        raw.replace("\"ui\":", "\"ui\":{},\"ui\":"),
        raw.replace("\"build\":", "\"build\":null,\"build\":"),
        raw.replace("\"files\":", "\"extra\":true,\"files\":"),
        raw.replace("\"files\":", "\"files\":{},\"files\":"),
        raw.replace("\"version\": 1", "\"version\": 1,\"version\": 1"),
        raw.replace(
            "\"index.html\":",
            "\"index.html\":\"bad\",\"\\u0069ndex.html\":",
        ),
        raw.replace(&hash("fixture-ui"), &hash("fixture-ui").to_uppercase()),
        raw.replace(&hash("fixture-ui"), "00"),
    ] {
        assert_ne!(bad, raw);
        put(&path, bad.as_bytes());
        assert!(setup::release::verify(&h.base).is_err());
    }
}

#[test]
fn supply_three_entries_are_required_even_if_the_manifest_matches_the_tree() {
    let (_temp, h) = fixture(0);
    let manifest = h.base.join("current/manifest.json");
    let ui = h.base.join("current/ui");
    let original = read(&h.base, "current/manifest.json");
    for name in ["index.html", "personal.html", "html-preview.html"] {
        let entry = ui.join(name);
        let bytes = fs::read(&entry).unwrap();
        let mut data = original.clone();
        data["ui"]["files"].as_object_mut().unwrap().remove(name);
        fs::remove_file(&entry).unwrap();
        put(&manifest, data.to_string().as_bytes());
        assert!(setup::release::verify(&h.base).is_err());
        put(&entry, b"");
        data["ui"]["files"][name] = serde_json::json!(hash(""));
        put(&manifest, data.to_string().as_bytes());
        assert!(setup::release::verify(&h.base).is_err());
        put(&entry, &bytes);
    }
    // Both files individually match their own SHA256, but are not one build.
    put(&ui.join("personal.html"), b"different");
    let mut split = original;
    split["ui"]["files"]["personal.html"] = serde_json::json!(hash("different"));
    put(&manifest, split.to_string().as_bytes());
    supply_rejects_without_changes(&h);
}

#[test]
fn supply_rejects_noncanonical_ui_names_and_hard_links() {
    let (_temp, h) = fixture(0);
    let manifest = h.base.join("current/manifest.json");
    let original = read(&h.base, "current/manifest.json");
    let raw = fs::read(&manifest).unwrap();
    let deep = format!("{}main.js", "d/".repeat(32));
    for alias in [
        "",
        "/assets/main.js",
        "c:/assets/main.js",
        "assets//main.js",
        "./assets/main.js",
        "assets/../assets/main.js",
        "assets\\main.js",
        "assets/main.js.",
        "assets/main.js ",
        "assets/%2e%2e/main.js",
        "assets/main.js:stream",
        "assets/main.js?query",
        "assets/main.js#x",
        "assets/MAIN.JS",
        "assets/ｍain.js",
        &deep,
    ] {
        let mut data = original.clone();
        data["ui"]["files"][alias] = serde_json::json!(hash("fixture-ui"));
        put(&manifest, data.to_string().as_bytes());
        assert!(setup::release::verify(&h.base).is_err(), "{alias}");
    }
    put(&manifest, &raw);
    let link = h.base.join("duplicate");
    for entry in [
        "current/manifest.json",
        "current/ui/index.html",
        "current/ui/assets/main.js",
        "node/core/workspaces.js",
    ] {
        fs::hard_link(h.base.join(entry), &link).unwrap();
        assert!(setup::release::verify(&h.base).is_err(), "{entry}");
        fs::remove_file(&link).unwrap();
    }
    assert!(setup::release::verify(&h.base).is_ok());
}

#[test]
fn supply_manifest_rejects_linked_files_and_directories_even_with_matching_bytes() {
    use std::os::windows::fs::{symlink_dir, symlink_file};
    let (_temp, h) = fixture(0);
    let ui = h.base.join("current/ui");
    let entry = ui.join("personal.html");
    fs::remove_file(&entry).unwrap();
    symlink_file(ui.join("index.html"), &entry).unwrap();
    assert!(setup::release::verify(&h.base).is_err());
    fs::remove_file(&entry).unwrap();
    put(&entry, b"<html>fixture</html>");
    let assets = ui.join("assets");
    let target = h.base.join("other-assets");
    fs::rename(&assets, &target).unwrap();
    symlink_dir(&target, &assets).unwrap();
    assert!(setup::release::verify(&h.base).is_err());
    fs::remove_dir(&assets).unwrap();
    fs::rename(&target, &assets).unwrap();
    assert!(setup::release::verify(&h.base).is_ok());
}

#[test]
fn supply_ui_counts_empty_directories_at_the_path_limit() {
    let (_temp, h) = fixture(0);
    let ui = h.base.join("current/ui");
    let leaf = ui.join("x/".repeat(31)).join("empty");
    fs::create_dir_all(&leaf).unwrap();
    install(&h, false, |_, _, _| Ok(())).unwrap();
    install(&h, true, |_, _, _| Ok(())).unwrap();
    fs::create_dir(leaf.join("too-deep")).unwrap();
    supply_rejects_without_changes(&h);
}

#[test]
fn supply_ui_traversal_depth_is_bounded_even_when_all_hashes_match() {
    let (_temp, h) = fixture(0);
    let manifest = h.base.join("current/manifest.json");
    let mut data = read(&h.base, "current/manifest.json");
    for depth in [32, 33] {
        let rel = format!("{}leaf.bin", "x/".repeat(depth - 1));
        put(&h.base.join("current/ui").join(&rel), b"fixture-asset");
        data["ui"]["files"][rel] = serde_json::json!(hash("fixture-asset"));
        put(&manifest, data.to_string().as_bytes());
        assert_eq!(setup::release::verify(&h.base).is_ok(), depth == 32);
    }
}
