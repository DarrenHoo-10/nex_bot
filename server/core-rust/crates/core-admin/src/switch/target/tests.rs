use super::*;
use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use std::io::Write;

fn state() -> State {
    State::new(Uuid::new_v4(), Uuid::new_v4(), digest(b"release"), 1).unwrap()
}

#[test]
fn legacy_socket_reserves_a_nul_and_counts_path_bytes() {
    let cut = Uuid::parse_str("ABCDEF12-3456-4789-9ABC-DEF012345678").unwrap();
    for base in ["/Users/Shared/nexbot-local", "/Users/Shared/nexbot-drill"] {
        let batch = legacy_dir(&Path::new(base).join("control"), cut).unwrap();
        assert_eq!(
            batch.file_name().unwrap(),
            "abcdef12-3456-4789-9abc-def012345678"
        );
        assert_eq!(batch.join(LEGACY_SOCKET).as_os_str().len(), 87);
        check_legacy_socket(&batch).unwrap();
    }
    let path = |suffix: &str| {
        let base = format!("/Users/Shared/nexbot-local{suffix}");
        legacy_dir(&Path::new(&base).join("control"), cut).unwrap()
    };
    assert_eq!(check_legacy_socket(&path(&"x".repeat(16))), Ok(()));
    assert_eq!(
        check_legacy_socket(&path(&"x".repeat(17))),
        Err(Failure::InvalidConfig)
    );
    assert_eq!(check_legacy_socket(&path("旧旧旧旧旧x")), Ok(()));
    assert_eq!(
        check_legacy_socket(&path("旧旧旧旧旧xx")),
        Err(Failure::InvalidConfig)
    );
}

#[test]
fn oversized_legacy_socket_stops_preparation_before_side_effects() {
    let tmp = files::Temporary::dir(&std::env::temp_dir()).unwrap();
    let base = tmp.path().join("x".repeat(104));
    let control = base.join("control");
    let site: Site =
        serde_json::from_str(include_str!("../../../../../ops/site.example.json")).unwrap();
    let mut s = state();
    let mut journal = Journal::init(tmp.path(), &s).unwrap();
    assert!(matches!(
        prepare(&control, &site, &mut journal, &mut s),
        Err(Failure::InvalidConfig)
    ));
    assert!(!base.exists());
    assert!(!s.database_attempted);
    assert_eq!(Journal::export_chain(tmp.path()).unwrap().2.len(), 1);
}

fn import_receipt(dir: &Path, current: &mut State) {
    current.public_import = Some(ImportProof {
        cut_id: current.cut_id,
        cut_epoch: current.cut_epoch,
        wid: current.edge,
        batch: Uuid::new_v4(),
        snapshot: current.primary.clone().unwrap(),
        source_hash: backup::source_hash(dir, current, true).unwrap(),
        prepared_hash: None,
        tables: 1,
        verified_tables: 1,
        sealed: true,
        mismatches: 0,
        ciphertext: true,
        objects: true,
        projections: true,
        chains: true,
    });
}

fn role_templates(control: &Path, config: &Path, s: &State) {
    let mut hashes = json!({});
    for (role, login) in [("edge", "nex_edge"), ("workspace", "nex_workspace")] {
        let path = config.join(format!("{role}.json"));
        let mut data = json!({"shared_feishu_app_id":null,"release":s.release,"postgres":{"database":"nex_core","role":login}});
        if role == "edge" {
            data["wid"] = json!(s.edge);
            data["primaryWid"] = json!(s.wid);
            data["rootKey"] = json!(config.join("edge-root.bin"));
        } else {
            data["wid"] = json!(s.wid);
            data["edge"] = json!(s.edge);
        }
        files::save(&path, &data).unwrap();
        hashes[role] = json!(files::hash(&path).unwrap());
    }
    files::save(&control.join("inventory/configuration.json"), &hashes).unwrap();
}

// Called from the real public_inputs fixture. Only the installed role IDs,
// static config and the successful PG import receipt are synthetic.
pub(crate) fn check_extracted_inventory(control: &Path, stopped: &State) {
    let mut s = stopped.clone();
    let batch = control.join(s.cut_id.to_string());
    let config = control.parent().unwrap().join("config");
    files::directory(&config).unwrap();
    let owners = backup::wecom::Owners::fixture(control);
    role_templates(control, &config, &s);
    import_receipt(&batch, &mut s);
    s.next = Step::StartPublic;
    s.switched = true;
    let publish = |state: &State, write| service_files_for(control, state, write, owners);
    let source = fs::read(batch.join("public/wecom.json")).unwrap();
    let destination = config.join(format!("wecom-{}.json", s.cut_id));
    let edge = config.join(format!("edge-{}.json", s.cut_id));

    let mut stale = s.clone();
    stale.public_import.as_mut().unwrap().source_hash = digest(b"another import");
    assert_eq!(publish(&stale, true), Err(Failure::Import));
    assert!(!edge.exists() && !destination.exists());
    publish(&s, true).unwrap();
    publish(&s, false).unwrap();
    let g: serde_json::Value = files::json(&edge).unwrap();
    assert_eq!(g["cutId"], json!(s.cut_id));
    assert_eq!(g["cutEpoch"], s.cut_epoch);
    assert_eq!(g["frozen"], json!(stopped.accounts));
    assert_eq!(g["wecom_inventory"], json!(destination));
    assert_eq!(g["wecom_inventory_sha256"], digest(&source));
    assert_eq!(fs::read(&destination).unwrap(), source);

    fs::remove_file(&destination).unwrap();
    for write in [false, true] {
        assert_eq!(publish(&s, write), Err(Failure::Stale));
        assert!(!destination.exists());
    }
}

#[test]
fn generated_database_names_and_service_files_cannot_cross_cuts() {
    let root = files::Temporary::dir(&std::env::temp_dir()).unwrap();
    let config = root.path().join("config");
    let control = root.path().join("control");
    files::directory(&control).unwrap();
    files::directory(&config).unwrap();
    files::directory(&control.join("inventory")).unwrap();
    let owners = backup::wecom::Owners::fixture(&control);
    let materialize = |s: &State, publish| service_files_for(&control, s, publish, owners);
    let mut a = state();
    assert_eq!(materialize(&a, true), Err(Failure::Stale));
    a.set_prepared(Accounts::new()).unwrap();
    let batch = files::generation(&control, &a).unwrap();
    let stopped = Accounts::from([(Uuid::new_v4(), digest(b"later"))]);
    a.set_stopped(&batch, stopped).unwrap();
    a.directory_frozen_ms = Some(now());
    a.stopped_ms = a.directory_frozen_ms;
    a.next = Step::StartPublic;
    a.pending = true;
    a.switched = true;
    a.primary = Some(digest(b"snapshot"));
    let mut b = a.clone();
    b.cut_id = Uuid::new_v4();
    b.accounts_sha256 = None;
    b.prepared_accounts = None;
    b.set_prepared(Accounts::new()).unwrap();
    b.set_stopped(&files::generation(&control, &b).unwrap(), Accounts::new())
        .unwrap();
    for current in [&mut a, &mut b] {
        let dir = control.join(current.cut_id.to_string());
        let primary = dir.join("primary");
        files::directory(&primary).unwrap();
        let manifest = primary.join("manifest.json");
        files::save(&manifest,&json!({"cut":current.cut_id,"epoch":current.cut_epoch,"release":current.release,"kind":"primary","entries":{},"sizes":{}})).unwrap();
        current.primary = Some(files::hash(&manifest).unwrap());
        let public = dir.join("public");
        files::directory(&public).unwrap();
        for f in ["edge-primary.sqlite", "edge-routes.sqlite"] {
            files::save(&public.join(f), &json!([current.cut_id, f])).unwrap();
        }
        backup::bind_public(&public, current).unwrap();
        let accounts: std::collections::BTreeMap<_, _> = current
            .accounts
            .keys()
            .copied()
            .chain([current.wid])
            .map(|id| (id, json!([])))
            .collect();
        let raw =
            json!({"cut_id":current.cut_id,"cut_epoch":current.cut_epoch,"accounts":accounts})
                .to_string();
        backup::wecom::seal(&public, current, raw.as_bytes()).unwrap();
        import_receipt(&dir, current);
    }
    role_templates(&control, &config, &a);
    assert_ne!(name(a.cut_id), name(b.cut_id));
    assert!(managed(&name(a.cut_id)));
    assert!(!managed("nex_core") && !managed("nexbot_123;"));
    assert_eq!(materialize(&a, false), Err(Failure::Stale));
    for current in [&a, &a, &b] {
        let id = current.cut_id;
        materialize(current, true).unwrap();
        materialize(current, false).unwrap();
        for role in ["workspace", "edge"] {
            let path = config.join(format!("{role}-{id}.json"));
            let value: serde_json::Value = files::json(&path).unwrap();
            assert_eq!(value["postgres"]["database"], name(id));
            assert_eq!(value["cutId"], json!(id));
            assert_eq!(value["cutEpoch"], current.cut_epoch);
            assert_eq!(value["release"], current.release);
            if role == "edge" {
                assert_eq!(value["frozen"], json!(current.accounts));
                assert_eq!(value["primaryWid"], json!(current.wid));
                assert_eq!(value["rootKey"], json!(config.join("edge-root.bin")));
                assert!(value.get("wecomInventory").is_none());
                assert!(value.get("wecomInventorySha256").is_none());
                let path = config.join(format!("wecom-{id}.json"));
                assert_eq!(value["wecom_inventory"], json!(path));
                assert_eq!(value["wecom_inventory_sha256"], files::hash(&path).unwrap());
                assert_eq!(
                    files::hash(&path).unwrap(),
                    files::hash(&control.join(id.to_string()).join("public/wecom.json")).unwrap()
                );
            } else {
                assert!(value.get("frozen").is_none());
                assert!(value.get("wecom_inventory").is_none());
                assert!(value.get("wecom_inventory_sha256").is_none());
            }
            let template: serde_json::Value =
                files::json(&config.join(format!("{role}.json"))).unwrap();
            assert_eq!(template["postgres"]["database"], "nex_core");
        }
    }
    // A mutually consistent change to both edge-owned files cannot
    // supersede the root-owned source, even with the same account count.
    let out = config.join(format!("edge-{}.json", a.cut_id));
    let published = config.join(format!("wecom-{}.json", a.cut_id));
    let original = fs::read(&published).unwrap();
    let g: serde_json::Value = files::json(&out).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let body = serde_json::to_vec(&g).unwrap();
        assert_eq!(
            owners.other_edge().gateway_config(&out, &body),
            Err(Failure::Permission)
        );
        fs::set_permissions(&out, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(materialize(&a, false), Err(Failure::Permission));
        fs::set_permissions(&out, fs::Permissions::from_mode(0o600)).unwrap();
        materialize(&a, false).unwrap();
    }
    let mut forged = g.clone();
    let mut other: serde_json::Value = serde_json::from_slice(&original).unwrap();
    let old = a.accounts.keys().next().unwrap().to_string();
    let added = Uuid::new_v4().to_string();
    other["accounts"].as_object_mut().unwrap().remove(&old);
    other["accounts"][&added] = json!([]);
    forged["frozen"] = json!({(added):digest(b"dynamic")});
    let bytes = serde_json::to_vec(&other).unwrap();
    forged["wecom_inventory_sha256"] = json!(digest(&bytes));
    fs::write(&published, &bytes).unwrap();
    files::save(&out, &forged).unwrap();
    assert_eq!(materialize(&a, false), Err(Failure::Stale));
    assert_eq!(materialize(&a, true), Err(Failure::Stale));
    assert_eq!(fs::read(&published).unwrap(), bytes);
    fs::write(&published, &original).unwrap();
    assert_eq!(materialize(&a, false), Err(Failure::Stale));
    files::save(&out, &g).unwrap();
    materialize(&a, false).unwrap();
    let handoff = config.join(format!("wecom-{}.json", a.cut_id));
    // Matching owners within config/ cannot attest the installed root.
    let root_key = config.join("edge-root.bin");
    fs::write(&root_key, [11; 32]).unwrap();
    assert_eq!(materialize(&a, false), Err(Failure::Stale));
    fs::write(&root_key, [77; 32]).unwrap();
    materialize(&a, false).unwrap();
    let bytes = fs::read(&handoff).unwrap();
    fs::write(&handoff, b"{}").unwrap();
    assert_eq!(materialize(&a, true), Err(Failure::Stale));
    fs::remove_file(&handoff).unwrap();
    assert_eq!(materialize(&a, true), Err(Failure::Stale));
    assert!(!handoff.exists());
    files::create(&handoff).unwrap().write_all(&bytes).unwrap();
    materialize(&a, false).unwrap();
    files::save(
        &config.join(format!("edge-{}.json", a.cut_id)),
        &json!({"postgres":{"database":name(b.cut_id)}}),
    )
    .unwrap();
    assert_eq!(materialize(&a, true), Err(Failure::Stale));
    files::save(&config.join("edge.json"), &json!({"changed":true})).unwrap();
    assert_eq!(materialize(&b, false), Err(Failure::Stale));
}

#[test]
fn peer_access_is_limited_to_installed_logins_and_the_current_target() {
    let s = state();
    let mut template = "local postgres,nex_core nex_bootstrap peer map=nex\n".to_owned();
    for role in [
        "nex_controller",
        "nex_backup",
        "nex_edge",
        "nex_workspace",
        "nex_shadow",
        "nex_import_edge",
        "nex_import_workspace",
        "nex_return_reader",
    ] {
        template.push_str(&format!("local nex_core {role} peer map=nex\n"));
    }
    template.push_str("local all all reject\n");
    let updated = owner::hba(&template, s.cut_id).unwrap();
    assert!(updated.ends_with(&template));
    assert_eq!(updated.matches(&name(s.cut_id)).count(), 9);
    assert_eq!(owner::hba(&updated, s.cut_id).unwrap(), updated);
    assert!(
        owner::hba(
            &template.replace("nex_return_reader", "another_login"),
            s.cut_id
        )
        .is_err()
    );
}

async fn exercise_database(
    base: PgPool,
    mut s: State,
    statement: String,
    options: sqlx::postgres::PgConnectOptions,
) {
    assert!(base.execute(statement.as_str()).await.is_err());
    base.execute(owner::restrict_sql(s.cut_id).as_str())
        .await
        .unwrap();
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options.clone())
        .await
        .unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations");
    core_store::postgres::migrate(&pool, core_store::postgres::Migration::Apply(&root))
        .await
        .unwrap();
    let (oid, system) = identity(&pool, s.cut_id).await.unwrap();
    let removed = Uuid::new_v4();
    let added = Uuid::new_v4();
    s.set_prepared(Accounts::from([(removed, digest(b"removed"))]))
        .unwrap();
    s.database_oid = Some(oid);
    s.pg_system_id = Some(system);
    empty(&pool, &s).await.unwrap();
    verify_reader(&pool, &s).await.unwrap();
    pool.execute("CREATE TABLE control.test_live(id int);INSERT INTO control.test_live VALUES(1)")
        .await
        .unwrap();
    assert_eq!(empty(&pool, &s).await, Err(Failure::NotEmpty));
    pool.execute("DELETE FROM control.test_live").await.unwrap();
    let mut other = s.clone();
    other.database_oid = Some(oid + 1);
    assert_eq!(verify_reader(&pool, &other).await, Err(Failure::Stale));
    assert_eq!(empty(&pool, &other).await, Err(Failure::Stale));
    other = s.clone();
    other.cut_id = Uuid::new_v4();
    assert_eq!(empty(&pool, &other).await, Err(Failure::Stale));
    pool.execute("CREATE TABLE app.empty_check(id integer);INSERT INTO app.empty_check VALUES(1)")
        .await
        .unwrap();
    assert_eq!(empty(&pool, &s).await, Err(Failure::NotEmpty));
    pool.execute("DELETE FROM app.empty_check").await.unwrap();
    sqlx::query("INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id) VALUES($1,'one','personal','public')")
                .bind(s.wid).execute(&pool).await.unwrap();
    let stage = files::Temporary::dir(&std::env::temp_dir()).unwrap();
    s.set_stopped(stage.path(), Accounts::from([(added, digest(b"added"))]))
        .unwrap();
    pool.execute(format!("INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
        VALUES('{}','edge','personal','public'),('{removed}','{}','personal','public');
        INSERT INTO control.authority(wid,cut_id,phase,cut_epoch) SELECT wid,gen_random_uuid(),'HOLD',0
        FROM control.workspace WHERE wid IN ('{}','{}')",s.edge,digest(b"removed"),s.edge,s.wid).as_str()).await.unwrap();
    let reconcile = owner::roster_sql(&s).unwrap();
    for _ in 0..2 {
        pool.execute(reconcile.as_str()).await.unwrap();
        let ids: Vec<Uuid> =
            sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid NOT IN ($1,$2)")
                .bind(s.wid)
                .bind(s.edge)
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(ids, [added]);
    }
    sqlx::query("INSERT INTO control.import_batch(wid,batch_id,snapshot,mapping,cut_id,cut_epoch,state)
                    VALUES($1,gen_random_uuid(),decode(repeat('00',32),'hex'),'history',$2,1,'sealed')")
                .bind(s.wid).bind(s.cut_id).execute(&pool).await.unwrap();
    assert_eq!(empty(&pool, &s).await, Err(Failure::NotEmpty));
    assert!(pool.execute(reconcile.as_str()).await.is_err());
    pool.execute("ROLLBACK").await.unwrap();
    // Only test-owned, unprivileged, generated principals may be used
    // here. Do not create or touch any of the real installation roles.
    let prefix = base.connect_options().get_database().unwrap().to_owned();
    let mut archive = owner::archive_sql(s.cut_id, oid, system);
    for (name, suffix) in [
        ("nex_controller", "runtime"),
        ("nex_edge", "edge"),
        ("nex_workspace", "single"),
        ("nex_import_edge", "import"),
        ("nex_import_workspace", "second"),
        ("nex_shadow", "shadow"),
    ] {
        archive = archive.replace(name, &format!("{prefix}_{suffix}"));
    }
    let login = format!("{prefix}_runtime");
    pool.execute(format!("GRANT UPDATE(phase,cut_id,cut_epoch,owner_boot) ON control.authority TO {login};
                GRANT DELETE ON control.lease TO {login}; GRANT EXECUTE ON FUNCTION control.freeze(uuid,uuid,bigint) TO {login};
                GRANT CONNECT ON DATABASE {} TO {prefix}_edge",name(s.cut_id)).as_str()).await.unwrap();
    pool.execute(archive.as_str()).await.unwrap();
    pool.close().await;
    let retained = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, String>("SHOW transaction_read_only")
            .fetch_one(&retained)
            .await
            .unwrap(),
        "on"
    );
    assert!(
        retained
            .execute("INSERT INTO app.empty_check VALUES(2)")
            .await
            .is_err()
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM control.import_batch")
            .fetch_one(&retained)
            .await
            .unwrap(),
        1
    );
    retained.execute(archive.as_str()).await.unwrap();
    retained.close().await;
}
#[tokio::test]
async fn dedicated_database_is_migrated_empty_and_retained_without_reuse() {
    core_store::postgres::fixture::isolated(|db| async move {
        let s = state();
        let dbname = name(s.cut_id);
        let base = db.admin.clone();
        let options = base.connect_options().as_ref().clone().database(&dbname);
        let statement = owner::create_sql(s.cut_id);
        base.execute(statement.as_str()).await.unwrap();
        let cleanup = base.clone();
        let test = tokio::spawn(exercise_database(base, s, statement, options)).await;
        // The unconditional CREATE above must have succeeded before this test
        // owns its private database. Production never drops a target.
        cleanup
            .execute(format!("DROP DATABASE {dbname} WITH (FORCE)").as_str())
            .await
            .unwrap();
        test.unwrap();
    })
    .await;
}

#[test]
fn grant_plan_is_rebound_only_to_its_registered_cut() {
    use std::collections::BTreeMap;
    let s = state();
    let plan = format!(
        "BEGIN;
        SELECT current_database() <> 'nex_core';
        REVOKE CONNECT ON DATABASE nex_core FROM PUBLIC;
        GRANT CONNECT ON DATABASE nex_core TO nex_controller;
        SELECT '{}','{}','unchanged_nex_core';
        COMMIT;",
        s.wid, s.edge
    );
    let id = Uuid::new_v4();
    let accounts = BTreeMap::from([(id, digest(b"legacy"))]);
    let sql = owner::grants(&plan, &s, &accounts).unwrap();
    assert_eq!(sql.matches(&name(s.cut_id)).count(), 3);
    assert!(sql.contains("unchanged_nex_core") && sql.contains(&id.to_string()));
    assert!(owner::grants(&plan, &state(), &accounts).is_err());
    assert!(owner::grants(&plan, &s, &BTreeMap::from([(s.wid, digest(b"main"))])).is_err());
    assert!(owner::grants(&plan, &s, &BTreeMap::from([(id, "invalid".into())])).is_err());
    assert!(owner::grants(&plan.replace("nex_controller", "different"), &s, &accounts).is_err());
}

#[test]
fn active_database_is_pinned_without_changing_the_drill_fingerprint() {
    let mut site: Site =
        serde_json::from_str(include_str!("../../../../../ops/site.example.json")).unwrap();
    site.release = digest(b"release");
    let mut s = State::new(
        site.wid,
        site.edge,
        site.release.clone(),
        site.initial_epoch,
    )
    .unwrap();
    s.config_digest = Some(site.fingerprint().unwrap());
    s.set_prepared(Accounts::new()).unwrap();
    s.database_oid = Some(123);
    s.next = Step::Preflight;
    assert_eq!(site.bind(&s), Err(Failure::Stale));
    site.postgres.source.database = name(s.cut_id);
    site.bind(&s).unwrap();
    site.postgres.source.database = name(Uuid::new_v4());
    assert_eq!(site.bind(&s), Err(Failure::Stale));
    site.postgres.source.database = name(s.cut_id);
    site.postgres.source.port += 1;
    assert_eq!(site.bind(&s), Err(Failure::Stale));
}

#[test]
fn status_binds_in_memory_and_every_locked_command_repairs_the_site() {
    let root = files::Temporary::dir(&std::env::temp_dir()).unwrap();
    let config = root.path().join("site.json");
    let mut site: Site =
        serde_json::from_str(include_str!("../../../../../ops/site.example.json")).unwrap();
    site.release = digest(b"release");
    let mut s = State::new(
        site.wid,
        site.edge,
        site.release.clone(),
        site.initial_epoch,
    )
    .unwrap();
    s.config_digest = Some(site.fingerprint().unwrap());
    s.set_prepared(Accounts::new()).unwrap();
    s.database_attempted = true;
    s.database_oid = Some(91);
    for old in ["nex_core".to_owned(), name(Uuid::new_v4())] {
        site.postgres.source.database = old;
        for step in [Step::Backup, Step::StopAll, Step::Preserve, Step::Complete] {
            s.next = step;
            files::save(&config, &site).unwrap();
            let original = files::hash(&config).unwrap();
            assert_eq!(
                effective(&site, &s).unwrap().postgres.source.database,
                name(s.cut_id)
            );
            assert_eq!(original, files::hash(&config).unwrap());
            let synced = synchronize(root.path(), &site, &s).unwrap();
            let disk: Site = files::json(&config).unwrap();
            disk.bind(&s).unwrap();
            let mut next = State::new(s.wid, s.edge, s.release.clone(), s.cut_epoch + 1).unwrap();
            next.config_digest = s.config_digest.clone();
            assert_eq!(
                effective(&synced, &next).unwrap().postgres.source.database,
                "nex_core"
            );
            synchronize(root.path(), &synced, &next).unwrap();
            let disk: Site = files::json(&config).unwrap();
            assert_eq!(disk.postgres.source.database, "nex_core");
        }
    }
}

#[tokio::test]
async fn interrupted_create_is_isolated_without_opening_a_closed_target() {
    use sqlx::Connection;
    core_store::postgres::fixture::isolated(|db| async move {
        let system: i64 = sqlx::query_scalar("SELECT system_identifier FROM pg_control_system()")
            .fetch_one(&db.admin)
            .await
            .unwrap();
        for opened in [false, true] {
            let cut = Uuid::new_v4();
            let dbname = name(cut);
            let base = db.admin.clone();
            let options = base.connect_options().as_ref().clone().database(&dbname);
            base.execute(owner::create_sql(cut).as_str()).await.unwrap();
            let cleanup = base.clone();
            let test = tokio::spawn(async move {
                let mut client = if opened {
                    base.execute(owner::restrict_sql(cut).as_str())
                        .await
                        .unwrap();
                    let mut c = sqlx::PgConnection::connect_with(&options).await.unwrap();
                    c.execute(owner::revoke_partial_sql(cut, system).as_str())
                        .await
                        .unwrap();
                    Some(c)
                } else {
                    None
                };
                for _ in 0..2 {
                    base.execute(owner::isolate_sql(cut, system).as_str())
                        .await
                        .unwrap();
                    assert!(sqlx::PgConnection::connect_with(&options).await.is_err());
                }
                if let Some(c) = &mut client {
                    assert!(
                        c.execute("CREATE TABLE must_not_write(n int)")
                            .await
                            .is_err()
                    );
                }
            })
            .await;
            cleanup
                .execute(format!("DROP DATABASE {dbname} WITH (FORCE)").as_str())
                .await
                .unwrap();
            test.unwrap();
        }
    })
    .await;
}
