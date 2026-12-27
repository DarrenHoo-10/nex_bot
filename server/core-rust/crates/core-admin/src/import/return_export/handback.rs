//! Explicit Windows integration fixture. The controller restores an actual
//! SQLite backup and accepts the reports only after reopening both files.
//! Use real PostgreSQL under the fixture's disposable read-only role. No
//! launchd, peer socket, external account, deployment or release bundle.
use super::*;
use crate::import::return_export::{archive::Store, postgres};
use crate::switch::{ProtectionDir, ProtectionDirs, State, backup, protections, return_check};
use core_store::postgres::fixture::{Database, isolated};
use serde_json::json;
use sqlx::Executor;
use std::{collections::BTreeMap, env, fs};

async fn export(db: &Database, root: &Path, state: &mut State) -> Value {
    let name: String = sqlx::query_scalar("SELECT current_user::text")
        .fetch_one(&db.shadow)
        .await
        .unwrap();
    db.admin.execute(format!("ALTER ROLE {name} BYPASSRLS;
        GRANT USAGE ON SCHEMA app,control TO {name}; GRANT SELECT ON ALL TABLES IN SCHEMA app,control TO {name}").as_str()).await.unwrap();
    sqlx::query("UPDATE control.principal SET wid=$1 WHERE purpose='edge'")
        .bind(state.edge)
        .execute(&db.admin)
        .await
        .unwrap();
    let mut tx = db.admin.begin().await.unwrap();
    tx.execute("SET LOCAL session_replication_role='replica'")
        .await
        .unwrap();
    sqlx::query("UPDATE control.authority SET phase='FROZEN',first_write_at=now() WHERE cut_id=$1")
        .bind(db.cut)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO app.secrets VALUES($1,'model-key','synthetic-only')")
        .bind(db.wid)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO app.bots(wid,id,owner_user_id,status,legacy_seq) VALUES($1,'b','local-owner','active',1)")
        .bind(db.wid).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO control.external_identities VALUES($1,'owner','local-owner','native-v1','http://127.0.0.1:48991','boss','active',1,NULL)")
        .bind(state.edge).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO control.identity_provider VALUES($1,1,'nex-user','http://127.0.0.1:48991','Fixture','owner',true,1)")
        .bind(state.edge).execute(&mut *tx).await.unwrap();
    sqlx::query(
        "INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,legacy_seq)
        VALUES($1,'c','b','local-owner','open',1),($1,'topic','b','local-owner','open',2)",
    )
    .bind(db.wid)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms,conversation_id,legacy_seq)
        VALUES($1,'report','b','local-owner',8,'assistant','result','job-report:rep','ok',1,'c',8),
          ($1,'m','b','local-owner',2,'user','message','m','private',1,'c',2),
          ($1,'tm','b','local-owner',9,'user','message','tm','topic private',1,'topic',9)")
        .bind(db.wid).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO app.sync_head(wid,cursor_value,privacy_epoch) VALUES($1,456789,123)")
        .bind(db.wid)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    state.frozen_ms = Some(state.started);
    let scope = Scope {
        cut_id: db.cut,
        cut_epoch: 1,
        wid: db.wid,
        edge: state.edge,
    };
    let directory = root.join("exports");
    files::directory(&directory).unwrap();
    let key_file = root.join("export-key");
    files::create(&key_file)
        .unwrap()
        .write_all(&[47; 32])
        .unwrap();
    let store = Store::open(&directory, &key_file, scope).unwrap();
    let _lock = store.lock().unwrap();
    let snapshot = postgres::capture(&db.shadow, scope).await.unwrap();
    let meta = store.publish(&snapshot).unwrap();
    assert!(meta.frozen);
    // This checkout's controller checks the path and digest using the
    // original four fields. The cleaner receives the complete export below.
    let selected = crate::switch::Supplement {
        cut_id: meta.cut_id,
        cut_epoch: meta.cut_epoch,
        captured_ms: meta.captured_ms,
        sha256: meta.sha256.clone(),
    };
    return_check::check_export(&directory, state, &selected).unwrap();
    state.supplement = Some(selected);
    json!({"scope":scope,"directory":directory,"key_file":key_file,"meta":meta})
}

fn run_fixture(node: &Path, script: &Path, action: &str, attempt: Uuid) {
    let out = node_command(node)
        .arg(script)
        .arg(action)
        .arg(attempt.to_string())
        .output()
        .unwrap();
    if !out.status.success() {
        // The fixture never prints raw legacy runtime diagnostics.
        panic!("isolated Node action {action} failed: {}", out.status);
    }
}

fn unconfirmed_intents(s: &State) -> Vec<u8> {
    use core_domain::domains::identity::{hash, sha};
    use core_store::domains::identity::protection::Action;
    let mut bytes = Vec::new();
    for (op, action, object) in [
        ("a", Action::MessageForget, "m"),
        ("b", Action::TopicForget, "topic"),
    ] {
        let event_id =
            hash(&serde_json::to_string(&(s.cut_id, s.wid, op, action, object, 1)).unwrap());
        let record = Record {
            cut_id: s.cut_id,
            event_id,
            wid: Some(s.wid),
            operation_id: Some(op.into()),
            action,
            object: object.into(),
            version: 1,
        };
        let data = serde_json::to_vec(&record).unwrap();
        bytes.extend((data.len() as u32).to_be_bytes());
        bytes.extend(&data);
        bytes.extend(sha(&data));
    }
    bytes
}

#[tokio::test]
#[ignore = "explicit Node 24 + repository dependencies + isolated PG"]
async fn handback_controller_to_legacy_node() {
    async fn scenario(db: Database) {
        let temp = files::Temporary::dir(&env::temp_dir()).unwrap();
        let root = temp.path();
        files::create(&root.join(".synthetic"))
            .unwrap()
            .write_all(b"isolated")
            .unwrap();
        let node = PathBuf::from(env::var_os("CORE_RETURN_TEST_NODE").expect("Node path"));
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .unwrap();
        let packages = env::var_os("CORE_RETURN_TEST_PACKAGES")
            .map(PathBuf::from)
            .unwrap_or_else(|| source.parent().unwrap().to_owned());
        let paths = json!({"source":source,"packages":packages});
        let script = root.join("return-cleaner.mjs");
        let loader = include_str!("../../../../../fixtures/return/isolated.mjs")
            .replace("__ISOLATED_PATHS__", &paths.to_string());
        files::create(&script)
            .unwrap()
            .write_all(loader.as_bytes())
            .unwrap();
        let vault = root.join("vault-key.bin");
        files::save(
            &root.join("operations.json"),
            &json!({
                "cleaner_js":{"path":script,"sha256":files::hash(&script).unwrap()},
                "node":node,"vault":vault,"issuer":"http://127.0.0.1:48991"
            }),
        )
        .unwrap();
        run_fixture(&node, &script, "seed", Uuid::nil());
        let edge = sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1")
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
        let mut state = State::new(db.wid, edge, "a".repeat(64), 1).unwrap();
        state.pg_system_id = Some(i64::MAX - 5);
        state.cut_id = db.cut;
        state.switched = true;
        let inventory = backup::Inventory {
            main: root.join("core.db"),
            runtime: root.join("runtime.db"),
            forget_journal: root.join("forget-journal.json"),
            accounts: BTreeMap::from([(Uuid::new_v4(), root.join("legacy-directory.db"))]),
            databases: BTreeMap::new(),
            files: BTreeMap::new(),
            budget: backup::Budget {
                pg: 0,
                wal: 0,
                staging: 0,
                backups: 0,
                restore: 0,
                growth: 0,
            },
        };
        state.primary = Some(inventory.snapshot(root, &state, "primary").unwrap());
        let accounts: BTreeMap<_, _> = inventory
            .accounts
            .keys()
            .map(|id| (*id, crate::switch::digest(id.as_bytes())))
            .collect();
        let dirs = ProtectionDirs {
            edge: ProtectionDir {
                dir: root.join("edge"),
                user: "edge".into(),
            },
            workspace: ProtectionDir {
                dir: root.join("workspace"),
                user: "work".into(),
            },
        };
        files::directory(&dirs.edge.dir).unwrap();
        files::directory(&dirs.workspace.dir).unwrap();
        protections::prepare(&dirs, &state).unwrap();
        state.begin_return();
        let selection = export(&db, root, &mut state).await;
        for (emergency, offline, crash, damaged) in [
            (false, false, false, false),
            (false, false, true, false),
            (false, true, false, false),
            (true, true, false, false),
            (true, true, true, false),
            (false, false, false, true),
            (true, true, false, true),
        ] {
            let mut s = state.clone();
            s.emergency = emergency;
            s.pg_offline = offline;
            if offline {
                s.frozen_ms = None;
            }
            if emergency {
                s.supplement = None;
                s.frozen_ms = None;
            }
            let mut edge_bytes = vec![];
            let mut work_bytes = if offline || damaged {
                unconfirmed_intents(&s)
            } else {
                vec![]
            };
            let (account, key) = accounts.first_key_value().unwrap();
            if damaged {
                use core_store::domains::identity::protection::Action;
                let scope = Scope {
                    cut_id: s.cut_id,
                    cut_epoch: s.cut_epoch,
                    edge: s.edge,
                    wid: s.wid,
                };
                let hold = super::tests::frame(scope, Action::Isolate, &account.to_string());
                edge_bytes.extend_from_slice(&hold);
                edge_bytes.extend_from_slice(&hold[..hold.len() / 2]);
                work_bytes.extend([255u8; 4]);
                work_bytes.extend(super::tests::frame(scope, Action::BotDelete, "b"));
            }
            fs::write(dirs.path(s.cut_id, None), edge_bytes).unwrap();
            fs::write(dirs.path(s.cut_id, Some(s.wid)), work_bytes).unwrap();
            let mut interrupted = false;
            loop {
                s.attempt = Some(Uuid::new_v4());
                let candidate = backup::restore(root, &s, false).unwrap();
                let input = return_check::inputs(&s, &dirs, None).unwrap();
                let mut ctx = json!({"version":2,"root":root,"batch_root":root,"candidate":candidate,
                    "report":candidate.join("report.json"),"cut_id":s.cut_id,"cut_epoch":s.cut_epoch,
                    "edge":s.edge,"wid":s.wid,"epoch":s.epoch(),"rollback_id":s.rollback_id,
                    "pg_system_id":s.pg_system_id,"offline":s.pg_offline,"emergency":s.emergency,
                    "legacy_directory":root.join("legacy-directory.db"),"accounts":accounts,
                    "logs":[dirs.path(s.cut_id,None),dirs.path(s.cut_id,Some(s.wid))],
                    "required_checks":return_check::CHECKS,"input":input});
                if let Some(item) = &s.supplement {
                    ctx["export"] = selection.clone();
                    ctx["exported_ms"] = json!(item.captured_ms);
                    ctx["supplement"] = json!(
                        root.join("exports")
                            .join(format!("{}-{}", s.cut_id, s.cut_epoch))
                            .join(format!("{}-{}.enc", item.captured_ms, item.sha256))
                    );
                }
                if crash && !interrupted {
                    let stop = root.join(".interrupt");
                    files::create(&stop).unwrap();
                    assert!(invoke("sanitize", ctx.clone()).is_err());
                    fs::remove_file(stop).unwrap();
                    assert!(candidate.join(".sanitizing").is_file());
                    assert!(!candidate.join("report.json").exists());
                    assert!(return_check::verify(&candidate, &input).is_err());
                    assert!(invoke("sanitize", ctx).is_err());
                    interrupted = true;
                    continue;
                }
                assert!(invoke("sanitize", ctx.clone()).unwrap());
                ctx["report"] = json!(candidate.join("verify.json"));
                assert!(invoke("verify", ctx.clone()).unwrap());
                let details: Value = files::json(&candidate.join("details.json")).unwrap();
                if damaged {
                    // Check both independent outputs at the cleaner boundary.
                    // Publication and boot require a controller that recognises log_issues.
                    assert_eq!(details["missingLogs"], 2);
                    let marker: Value = files::json(
                        &candidate
                            .join("deleted-workspaces")
                            .join(format!("{key}.json")),
                    )
                    .unwrap();
                    assert_eq!(marker["state"], "unknown");
                    let reports = ["report.json", "verify.json"]
                        .map(|name| files::json::<Value>(&candidate.join(name)).unwrap());
                    assert_eq!(reports[0]["log_issues"], reports[1]["log_issues"]);
                    for (area, reason, n) in
                        [("edge", "incomplete", 1), ("workspace", "corrupt", 2)]
                    {
                        let issue = &reports[0]["log_issues"][area];
                        assert_eq!(issue["issue"], reason);
                        assert_eq!(issue["retained"], n);
                        assert!(issue["untrusted_from_ms"].is_i64());
                    }
                    assert_eq!(
                        details["protections"][if offline { "unknown" } else { "uncommitted" }],
                        2
                    );
                    assert_eq!(details["protections"]["confirmed"], 1);
                    break;
                }
                assert_eq!(details["missingLogs"], 0);
                if offline {
                    assert_eq!(details["protections"]["unknown"], 2);
                }
                let (files, hash) = return_check::verify(&candidate, &input).unwrap();
                assert_eq!(hash, return_check::reports_hash(&candidate).unwrap());
                assert!(invoke("decrypt-probe", ctx).unwrap());
                assert_eq!(files, return_check::Candidate::measure(&candidate).unwrap());
                run_fixture(&node, &script, "start", s.attempt.unwrap());
                eprintln!(
                    "legacy boot ok emergency={emergency} offline={offline} interrupted={interrupted}"
                );
                assert_eq!(interrupted, crash);
                break;
            }
        }
    }
    isolated(scenario).await;
}
