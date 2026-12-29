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
    let selected = serde_json::from_value(serde_json::to_value(&meta).unwrap()).unwrap();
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

// Derive the expected tables, columns and ordered keys independently of both
// the live Node fixture and the restored copy. A change in both must not pass.
fn legacy_contract() -> Vec<crate::import::Mapping> {
    use crate::import::{Column, Disposition, Kind, Mapping};
    let db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch(include_str!(
        "../../../../../fixtures/legacy/schema-143.sql"
    ))
    .expect("shared legacy schema 143");
    let mut mappings = Vec::new();
    let mut query = db
        .prepare(
            "SELECT name,type FROM pragma_table_list
             WHERE schema='main' AND type<>'view' AND name NOT GLOB 'sqlite_*'",
        )
        .unwrap();
    for pair in query
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .unwrap()
    {
        let (name, kind) = pair.unwrap();
        let name: &'static str = name.leak();
        if kind != "table" {
            mappings.push(Mapping::omit(name, Disposition::Rebuild));
            continue;
        }
        let mut keys = BTreeMap::new();
        let mut fields = Vec::new();
        let mut info = db
            .prepare("SELECT name,pk FROM pragma_table_xinfo(?) ORDER BY cid")
            .unwrap();
        for row in info
            .query_map([name], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, u32>(1)?))
            })
            .unwrap()
        {
            let (col, pk) = row.unwrap();
            let col: &'static str = col.leak();
            if pk > 0 {
                keys.insert(pk, col);
            }
            fields.push(Column::new(col, Kind::Text));
        }
        if keys.is_empty() {
            keys.insert(1, "rowid");
            fields.push(Column::legacy_seq());
        }
        mappings.push(Mapping::copy(
            name,
            name,
            keys.into_values().collect::<Vec<_>>().leak(),
            fields.leak(),
        ));
    }
    mappings
}

// Separate public and workspace plans can legitimately read the same
// source (user_preferences). Check each against the same stopped copy.
fn mapped_contract(raw: &[crate::import::Mapping], public: bool) -> Vec<crate::import::Mapping> {
    let mut mapped: Vec<_> = crate::import::return_export::plan::mappings()
        .filter(|m| m.target.starts_with("control.") == public)
        .copied()
        .collect();
    for table in raw {
        if !mapped.iter().any(|m| m.source == table.source) {
            mapped.push(*table);
        }
    }
    mapped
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
        // Import only the closed backup. A read of the live WAL-mode source
        // could create sidecars before the controller has taken its snapshot.
        let original = root.join("primary").join("core.db");
        let legacy = legacy_contract();
        crate::import::source::Source::open(&original, &legacy).expect("legacy input preflight");
        let scopes = [
            mapped_contract(&legacy, true),
            mapped_contract(&legacy, false),
        ];
        for tables in &scopes {
            crate::import::source::Source::open(&original, tables)
                .expect("original scoped input preflight");
        }
        // Even a snapshot that already contains an unexpected column before
        // sanitizing must be rejected. No D25 columns are patched in the fixture.
        let drift = root.join("drift.db");
        fs::copy(&original, &drift).unwrap();
        rusqlite::Connection::open(&drift)
            .unwrap()
            .execute_batch("ALTER TABLE cli_agent_ops ADD COLUMN unexpected TEXT")
            .unwrap();
        for tables in [&legacy, &scopes[1]] {
            assert!(matches!(
                crate::import::source::Source::open(&drift, tables),
                Err(crate::import::Error::Mapping)
            ));
        }
        // Regression control for the table introduced by the old sanitizer.
        let incompatible = root.join("incompatible.db");
        fs::copy(&original, &incompatible).unwrap();
        rusqlite::Connection::open(&incompatible)
            .unwrap()
            .execute_batch("CREATE TABLE return_isolation(task_id TEXT PRIMARY KEY, body TEXT)")
            .unwrap();
        assert!(matches!(
            crate::import::source::Source::open(&incompatible, &legacy),
            Err(crate::import::Error::Unmapped)
        ));
        let accounts: BTreeMap<_, _> = inventory
            .accounts
            .keys()
            .map(|id| {
                let pair = json!(["http://127.0.0.1:48991", id]).to_string();
                (*id, crate::switch::digest(pair.as_bytes()))
            })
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
                    "retired_subjects": if interrupted { json!([account]) } else {json!([])},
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
                if interrupted {
                    let mut changed = ctx.clone();
                    changed["retired_subjects"] = json!([]);
                    assert!(matches!(invoke("verify", changed), Err(Error::Integrity)));
                    assert!(!candidate.join("verify.json").exists());
                }
                let verified = invoke("verify", ctx.clone()).unwrap();
                let report: Value = files::json(&candidate.join("verify.json")).unwrap();
                assert!(verified, "return check counts: {}", report["violations"]);
                if interrupted {
                    let marker: Value = files::json(
                        &candidate
                            .join("deleted-workspaces")
                            .join(format!("{key}.json")),
                    )
                    .unwrap();
                    assert_eq!(marker["state"], "confirmed");
                    assert_eq!(marker["subject"], account.to_string());
                }
                if emergency {
                    let retained = root
                        .join("retained")
                        .join(format!("{}.enc", s.attempt.unwrap()));
                    files::private(&retained, false).unwrap();
                    crate::import::source::Source::open(&candidate.join("core.db"), &legacy)
                        .expect("post-emergency import preflight");
                    for tables in &scopes {
                        crate::import::source::Source::open(&candidate.join("core.db"), tables)
                            .expect("post-emergency scoped input preflight");
                    }
                }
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
