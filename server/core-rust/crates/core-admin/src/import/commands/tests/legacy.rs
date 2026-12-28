use super::*;

fn roster(root: &Path, db: &Database, edge: Uuid, system: (i64, i64), n: u8) -> [Request; 3] {
    let [mut before, mut public, mut primary] = fixture(root, db.cut, db.wid, edge, system);
    let paths: [PathBuf; 2] = serde_json::from_value(public["inputs"].clone()).unwrap();
    let sqlite = Connection::open(&paths[1]).unwrap();
    let mut accounts = BTreeMap::new();
    for index in 1..=n {
        let id = Uuid::new_v4();
        let subject = format!("frozen-{index}");
        let hash = digest(&serde_json::to_vec(&("issuer", &subject)).unwrap());
        accounts.insert(id, hash);
        sqlite
            .execute(
                "INSERT INTO accounts VALUES('issuer',?, ?,1,1)",
                rusqlite::params![subject, id.to_string()],
            )
            .unwrap();
        sqlite
            .execute(
                "INSERT INTO routes VALUES('session',?,?,'N',1,1,2000000000000)",
                rusqlite::params![vec![index; 32], id.to_string()],
            )
            .unwrap();
        sqlite
            .execute(
                "INSERT INTO legacy VALUES(?,'session',?,'issuer',?)",
                rusqlite::params![vec![index; 32], format!("old-{index}"), subject],
            )
            .unwrap();
    }
    drop(sqlite);
    let (hash, pins) = contract::source_digest(&paths).unwrap();
    let manifest = root.join(db.cut.to_string()).join("public/inputs.json");
    let mut pin: Json = contract::json_file(&manifest, None).unwrap();
    pin["routes"] = json!(pins[1]);
    put(&manifest, &serde_json::to_vec(&pin).unwrap());
    public["source_hash"] = json!(hash);
    for item in [&mut before, &mut public, &mut primary] {
        item["accounts"] = json!(accounts);
    }
    [parsed(&before), parsed(&public), parsed(&primary)]
}

async fn counts(db: &Database) -> (i64, i64, i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM control.workspace),
        (SELECT count(*) FROM control.import_batch),
        (SELECT count(*) FROM control.identity),
        (SELECT count(*) FROM control.route)",
    )
    .fetch_one(&db.admin)
    .await
    .unwrap()
}

async fn scenario(db: &Database, dst: &Destination, edge: Uuid, system: (i64, i64), n: u8) {
    let dir = Folder::new();
    let [pre, public, primary] = roster(&dir.0, db, edge, system, n);
    let models = registry();
    db.admin
        .execute("UPDATE control.authority SET phase='HOLD',cut_epoch=0")
        .await
        .unwrap();
    let inputs = pre.load(Action::Preflight).unwrap();
    let preflight = || database::check(&dst.control, &pre, Action::Preflight, &inputs.accounts);
    if n > 0 {
        assert_eq!(preflight().await, Err(Error::Integrity));
        assert_eq!(counts(db).await, (2, 0, 0, 0));
    }
    // The owner has already reconciled the prepared list before preflight.
    // Match switch::target::owner::roster_sql, never use an importer to seed it.
    let insert = "INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
        SELECT $1,$2,'personal',public_core_id FROM control.workspace WHERE wid=$3";
    for (id, key) in &pre.accounts {
        sqlx::query(insert)
            .bind(id)
            .bind(key)
            .bind(db.wid)
            .execute(&db.admin)
            .await
            .unwrap();
    }
    assert_eq!(preflight().await, Ok(Batch::Empty));
    if let Some((&id, key)) = pre.accounts.first_key_value() {
        let change = "UPDATE control.workspace SET legacy_key=$2 WHERE wid=$1";
        sqlx::query(change)
            .bind(id)
            .bind(digest(b"wrong"))
            .execute(&db.admin)
            .await
            .unwrap();
        assert_eq!(preflight().await, Err(Error::Integrity));
        sqlx::query(change)
            .bind(id)
            .bind(key)
            .execute(&db.admin)
            .await
            .unwrap();
    }
    let clean = (2 + i64::from(n), 0, 0, 0);
    assert_eq!(counts(db).await, clean);
    let inputs = public.load(Action::Public).unwrap();
    mappings::check_directory(&inputs, public.wid).unwrap();
    db.admin
        .execute("UPDATE control.authority SET phase='IMPORTING',cut_epoch=1")
        .await
        .unwrap();

    for pool in [&dst.importer, &db.import, &dst.control] {
        let writable: bool = sqlx::query_scalar(
            "SELECT has_any_column_privilege(current_user,'control.workspace','INSERT,UPDATE')
                OR has_table_privilege(current_user,'control.workspace','DELETE,TRUNCATE')",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert!(!writable);
    }
    let attempt = || {
        import(dst, Action::Public, &public, &inputs, &models, None, |_| {
            panic!("a mismatched controller roster must not reach a page write")
        })
    };
    let remove = "DELETE FROM control.workspace WHERE wid=$1";
    let extra = Uuid::new_v4();
    sqlx::query(insert)
        .bind(extra)
        .bind(digest(b"extra"))
        .bind(db.wid)
        .execute(&db.admin)
        .await
        .unwrap();
    assert_eq!(attempt().await, Err(Error::Integrity));
    assert_eq!(counts(db).await, (clean.0 + 1, 0, 0, 0));
    sqlx::query(remove)
        .bind(extra)
        .execute(&db.admin)
        .await
        .unwrap();
    if let Some((&id, key)) = public.accounts.first_key_value() {
        sqlx::query(remove)
            .bind(id)
            .execute(&db.admin)
            .await
            .unwrap();
        assert_eq!(attempt().await, Err(Error::Integrity));
        assert_eq!(counts(db).await, (clean.0 - 1, 0, 0, 0));
        sqlx::query(insert)
            .bind(id)
            .bind(digest(b"wrong"))
            .bind(db.wid)
            .execute(&db.admin)
            .await
            .unwrap();
        assert_eq!(attempt().await, Err(Error::Integrity));
        // An older installation may not use the controller's current
        // 'personal' value. Import must neither depend on nor rewrite it.
        sqlx::query(
            "UPDATE control.workspace SET legacy_key=$2,legacy_core_id='prior-core' WHERE wid=$1",
        )
        .bind(id)
        .bind(key)
        .execute(&db.admin)
        .await
        .unwrap();
        assert_eq!(counts(db).await, clean);
    }
    let paused = import(
        dst,
        Action::Public,
        &public,
        &inputs,
        &models,
        None,
        |report| report.chunks == 0,
    )
    .await;
    assert_eq!(paused, Err(Error::Interrupted));
    let Batch::Loading(id, _) =
        database::check(&dst.control, &public, Action::Public, &inputs.accounts)
            .await
            .unwrap()
    else {
        panic!()
    };
    assert_eq!(counts(db).await.0, 2 + i64::from(n));
    let proof = import(dst, Action::Public, &public, &inputs, &models, None, |_| {
        true
    })
    .await
    .unwrap();
    assert_eq!(proof.batch, id);
    assert_eq!(
        import(
            dst,
            Action::Public,
            &public,
            &inputs,
            &models,
            None,
            |_| panic!()
        )
        .await
        .unwrap(),
        proof
    );
    let n = i64::from(n);
    assert_eq!(counts(db).await, (2 + n, 1, 1 + n, n));
    let legacy: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT wid,legacy_key FROM control.workspace w
       WHERE status='active' AND public_core_id='public'
       AND NOT EXISTS(SELECT FROM control.authority a WHERE a.wid=w.wid)
       AND NOT EXISTS(SELECT FROM control.principal p WHERE p.wid=w.wid)",
    )
    .fetch_all(&db.admin)
    .await
    .unwrap();
    assert_eq!(
        legacy.into_iter().collect::<BTreeMap<_, _>>(),
        public.accounts
    );

    sqlx::query("UPDATE control.authority SET phase='RUST_ACTIVE' WHERE wid=$1")
        .bind(edge)
        .execute(&db.admin)
        .await
        .unwrap();
    let revoked = public.accounts.keys().next().copied();
    let fresh = roles::register(db, edge, revoked).await;
    assert!(!public.accounts.contains_key(&fresh));
    let revoked_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM control.identity WHERE revoked_at IS NOT NULL")
            .fetch_one(&db.admin)
            .await
            .unwrap();
    assert_eq!(revoked_count, 1);
    // A live registration or revocation is not part of the frozen snapshot.
    assert_eq!(
        import(
            dst,
            Action::Public,
            &public,
            &inputs,
            &models,
            None,
            |_| panic!()
        )
        .await
        .unwrap(),
        proof
    );
    let worker = Destination {
        control: dst.control.clone(),
        importer: db.import.clone(),
    };
    let inputs = primary.load(Action::Primary).unwrap();
    if let Some(id) = revoked {
        // A valid PG login bound to a frozen account is still foreign residue.
        let change = "UPDATE control.principal SET wid=$1 WHERE purpose='shadow'";
        sqlx::query(change)
            .bind(id)
            .execute(&db.admin)
            .await
            .unwrap();
        assert_eq!(
            database::check(&dst.control, &primary, Action::Primary, &inputs.accounts).await,
            Err(Error::Integrity)
        );
        sqlx::query(change)
            .bind(db.wid)
            .execute(&db.admin)
            .await
            .unwrap();
    }
    let proof = import(
        &worker,
        Action::Primary,
        &primary,
        &inputs,
        &models,
        Some(staging::HOOKS),
        |_| true,
    )
    .await
    .unwrap();
    assert!(proof.sealed);
    assert_eq!(counts(db).await, (3 + n, 2, 2 + n, n));
    // Sealing retires both logins and CONNECT. The remaining table ACLs
    // still have to pass the same checks used before either batch started.
    let retired: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM control.principal p JOIN pg_roles r ON p.role_oid=r.oid
         JOIN control.import_batch b USING(wid) WHERE p.purpose='import' AND b.state='sealed'
         AND NOT r.rolcanlogin AND NOT has_database_privilege(r.oid,current_database(),'CONNECT')",
    )
    .fetch_one(&db.admin)
    .await
    .unwrap();
    assert_eq!(retired, 2);
    database::verify_control_role(&mut dst.control.acquire().await.unwrap())
        .await
        .unwrap();
    if let Some(id) = revoked {
        let prior: String =
            sqlx::query_scalar("SELECT legacy_core_id FROM control.workspace WHERE wid=$1")
                .bind(id)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(prior, "prior-core");
    }
}

async fn run(n: u8) {
    controlled(move |db, control, _| async move {
        let (edge, system) = scopes(&db).await;
        let dst = Destination {
            control,
            importer: roles::edge_import(&db, edge).await,
        };
        scenario(&db, &dst, edge, system, n).await;
    })
    .await
}

#[tokio::test]
async fn empty_roster_then_new_account_revoked() {
    run(0).await
}
#[tokio::test]
async fn one_legacy_account_then_new_registration() {
    run(1).await
}
#[tokio::test]
async fn thirteen_legacy_accounts_including_a_revocation() {
    run(13).await
}

#[tokio::test]
async fn only_the_scoped_importer_can_stamp_legacy_sessions_and_runtime_cannot_move_them() {
    use core_store::{Store, WriteTx, postgres::fixture::call};
    async fn check(mut db: Database, control: PgPool, _: String) {
        let (edge, system) = scopes(&db).await;
        let dir = Folder::new();
        let [_, public, _] = roster(&dir.0, &db, edge, system, 2);
        for (wid, key) in &public.accounts {
            sqlx::query(
                "INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
              SELECT $1,$2,'personal',public_core_id FROM control.workspace WHERE wid=$3",
            )
            .bind(wid)
            .bind(key)
            .bind(db.wid)
            .execute(&db.admin)
            .await
            .unwrap();
        }
        let dst = Destination {
            control,
            importer: roles::edge_import(&db, edge).await,
        };
        for pool in [&db.edge, &dst.importer] {
            let restricted:bool=sqlx::query_scalar(
                "SELECT NOT has_function_privilege(current_user,'control.set_legacy_origin()','EXECUTE')
                    AND NOT has_function_privilege(current_user,'control.guard_legacy_destination()','EXECUTE')
                    AND NOT has_table_privilege(current_user,'control.legacy_session','TRUNCATE,TRIGGER')")
                .fetch_one(pool).await.unwrap();
            assert!(restricted);
        }
        db.admin
            .execute("UPDATE control.authority SET phase='IMPORTING',cut_epoch=1")
            .await
            .unwrap();
        let inputs = public.load(Action::Public).unwrap();
        let models = registry();
        let proof = import(
            &dst,
            Action::Public,
            &public,
            &inputs,
            &models,
            None,
            |_| true,
        )
        .await
        .unwrap();
        assert!(proof.sealed);
        assert!(
            public
                .mapping(Action::Public)
                .unwrap()
                .ends_with(":legacy-origin-v2")
        );
        sqlx::query("UPDATE control.authority SET phase='RUST_ACTIVE' WHERE wid=$1")
            .bind(edge)
            .execute(&db.admin)
            .await
            .unwrap();
        // Activate the actual installed edge login for its own authority.
        db.permit.wid = edge;
        let store = db.edge_store().await;
        let ctx = core_store::test_support::workspace(edge, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let original = [1u8; 32];
        let next = [3u8; 32];
        let mut read = store.read(&ctx).await.unwrap();
        let owner = read.legacy(&original).await.unwrap().unwrap();
        drop(read);
        let mut write = store.write(&ctx, &fence).await.unwrap();
        write
            .record_legacy(
                &owner,
                &next,
                core_domain::domains::identity::now() + 60_000,
            )
            .await
            .unwrap();
        write
            .block_credential(&contract::hex(&original), owner.session.version)
            .await
            .unwrap();
        write.commit().await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        assert!(read.legacy(&original).await.unwrap().is_none());
        assert!(read.legacy(&next).await.unwrap().is_some());
        drop(read);
        let mut tx = db.edge.begin().await.unwrap();
        sqlx::query("SELECT set_config('app.wid',$1,true)")
            .bind(edge.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("SELECT control.bind_writer($1,1,$2,$3)")
            .bind(db.cut)
            .bind(fence.owner_boot())
            .bind(fence.epoch() as i64)
            .execute(&mut *tx)
            .await
            .unwrap();
        let totals = "SELECT count(*) FILTER (WHERE imported),count(*) FILTER (WHERE NOT imported)
            FROM control.legacy_session WHERE wid=app.current_wid()";
        assert_eq!(
            sqlx::query_as::<_, (i64, i64)>(totals)
                .fetch_one(&mut *tx)
                .await
                .unwrap(),
            (2, 1)
        );
        for sql in [
            "UPDATE control.legacy_session SET imported=true WHERE NOT imported",
            "UPDATE control.legacy_session SET imported=false WHERE imported",
            "UPDATE control.legacy_session SET subject='other' WHERE imported",
            "DELETE FROM control.legacy_session WHERE imported",
            "INSERT INTO control.legacy_session(wid,digest,session_id,issuer,subject,imported)
                SELECT wid,digest,session_id,issuer,subject,true FROM control.legacy_session
                WHERE NOT imported ON CONFLICT DO NOTHING",
            "INSERT INTO control.legacy_session(wid,digest,session_id,issuer,subject)
                SELECT wid,digest,session_id,issuer,subject FROM control.legacy_session
                WHERE imported ON CONFLICT(wid,digest) DO UPDATE SET session_id='replaced'",
            "UPDATE control.route SET target='W' WHERE kind='session' AND digest IN
                (SELECT digest FROM control.legacy_session WHERE imported)",
            "UPDATE control.route SET target_wid=app.current_wid() WHERE kind='session' AND digest IN
                (SELECT digest FROM control.legacy_session WHERE imported)",
            "UPDATE control.identity SET target_wid=app.current_wid() WHERE subject='frozen-2'",
        ] {
            tx.execute("SAVEPOINT denied").await.unwrap();
            let err=tx.execute(sql).await.unwrap_err();
            assert!(err.as_database_error().is_some_and(|e| e.code().as_deref()==Some("42501")));
            tx.execute("ROLLBACK TO SAVEPOINT denied; RELEASE SAVEPOINT denied").await.unwrap();
        }
        tx.execute("UPDATE control.route SET expires_at=clock_timestamp() WHERE kind='session'
            AND digest IN (SELECT digest FROM control.legacy_session WHERE subject='frozen-2');
            UPDATE control.identity SET revoked_at=clock_timestamp(),version=version+1 WHERE subject='frozen-1'").await.unwrap();
        assert_eq!(
            sqlx::query_as::<_, (i64, i64)>(totals)
                .fetch_one(&mut *tx)
                .await
                .unwrap(),
            (2, 1)
        );
        let frozen: i64 = sqlx::query_scalar(
            "SELECT count(DISTINCT r.target_wid)
            FROM control.legacy_session l JOIN control.route r USING(wid,kind,digest)
            JOIN control.identity i ON i.wid=l.wid AND i.issuer=l.issuer AND i.subject=l.subject
              AND i.target_wid=r.target_wid
            WHERE l.wid=app.current_wid() AND l.imported AND r.kind='session' AND r.target='N'",
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert_eq!(frozen, 2);
        // Live W logins have no N legacy row. A proof replay must not
        // apply frozen-only constraints to the active route directory.
        sqlx::query("INSERT INTO control.route(wid,kind,digest,target_wid,target,route_version,session_version,expires_at)
            VALUES(app.current_wid(),'session',$1,$2,'W',1,1,clock_timestamp()+interval '1 hour')")
            .bind([4u8;32].as_slice()).bind(db.wid).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            import(
                &dst,
                Action::Public,
                &public,
                &inputs,
                &models,
                None,
                |_| panic!()
            )
            .await
            .unwrap(),
            proof
        );
        let mut read = store.read(&ctx).await.unwrap();
        assert!(read.legacy(&[2u8; 32]).await.unwrap().is_none());
        assert!(read.legacy(&next).await.unwrap().is_none());
        drop(read);
        let mut other = db.import.begin().await.unwrap();
        sqlx::query("SELECT set_config('app.wid',$1,true)")
            .bind(edge.to_string())
            .execute(&mut *other)
            .await
            .unwrap();
        let visible: bool =
            sqlx::query_scalar("SELECT control.allowed(app.current_wid(),ARRAY['edge','import'])")
                .fetch_one(&mut *other)
                .await
                .unwrap();
        assert!(!visible);
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM control.legacy_session")
            .fetch_one(&mut *other)
            .await
            .unwrap();
        assert_eq!(rows, 0);
        other.rollback().await.unwrap();
    }
    controlled(check).await;
}

#[tokio::test]
async fn legacy_route_crossed_between_two_valid_accounts_cannot_seal() {
    async fn crossed(db: Database, control: PgPool, _: String) {
        let (edge, system) = scopes(&db).await;
        let dir = Folder::new();
        let [_, mut public, _] = roster(&dir.0, &db, edge, system, 2);
        for (wid, key) in &public.accounts {
            sqlx::query(
                "INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
                SELECT $1,$2,'personal',public_core_id FROM control.workspace WHERE wid=$3",
            )
            .bind(wid)
            .bind(key)
            .bind(db.wid)
            .execute(&db.admin)
            .await
            .unwrap();
        }
        // Keep both valid FK parents and both distinct session digests.
        // Only the route-to-issuer ownership is inconsistent.
        let paths = public.paths(Action::Public);
        let directory = Connection::open(&paths[1]).unwrap();
        let n=directory.execute("UPDATE routes SET target_wid=(SELECT target_wid FROM accounts WHERE subject='frozen-2')
            WHERE kind='session' AND digest=?",[vec![1u8;32]]).unwrap();
        assert_eq!(n, 1);
        drop(directory);
        let (hash, pins) = contract::source_digest(&paths).unwrap();
        let manifest = public.batch_root.join("public/inputs.json");
        let mut pin: Json = contract::json_file(&manifest, None).unwrap();
        pin["routes"] = json!(pins[1]);
        put(&manifest, &serde_json::to_vec(&pin).unwrap());
        public.source_hash = Some(hash);
        let inputs = public.load(Action::Public).unwrap();
        let models = registry();
        db.admin
            .execute("UPDATE control.authority SET phase='IMPORTING',cut_epoch=1")
            .await
            .unwrap();
        let dst = Destination {
            control,
            importer: roles::edge_import(&db, edge).await,
        };
        let result = import(
            &dst,
            Action::Public,
            &public,
            &inputs,
            &models,
            None,
            |_| true,
        )
        .await;
        assert!(matches!(result, Err(Error::Integrity)));
        let sealed: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM control.import_batch WHERE state='sealed')",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(!sealed);
    }
    controlled(crossed).await;
}

async fn provision_frozen(db: &Database, r: &Request) {
    for (wid, key) in &r.accounts {
        sqlx::query(
            "INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
                    SELECT $1,$2,'personal',public_core_id FROM control.workspace WHERE wid=$3",
        )
        .bind(wid)
        .bind(key)
        .bind(db.wid)
        .execute(&db.admin)
        .await
        .unwrap();
    }
    db.admin
        .execute("UPDATE control.authority SET phase='IMPORTING',cut_epoch=1")
        .await
        .unwrap();
}

fn repin(r: &mut Request) {
    let (hash, pins) = contract::source_digest(&r.paths(Action::Public)).unwrap();
    let path = r.batch_root.join("public/inputs.json");
    let mut pin: Json = contract::json_file(&path, None).unwrap();
    pin["routes"] = json!(pins[1]);
    put(&path, &serde_json::to_vec(&pin).unwrap());
    r.source_hash = Some(hash);
}

#[tokio::test]
async fn malformed_but_rehashed_frozen_sessions_never_reserve_or_seal() {
    async fn run(db: Database, control: PgPool, _: String) {
        let (edge, system) = scopes(&db).await;
        let dir = Folder::new();
        let [_, mut public, _] = roster(&dir.0, &db, edge, system, 1);
        provision_frozen(&db, &public).await;
        let dst = Destination {
            control,
            importer: roles::edge_import(&db, edge).await,
        };
        let models = registry();
        let path = public.paths(Action::Public)[1].clone();
        let original = fs::read(&path).unwrap();
        for damage in [
            "UPDATE routes SET target_wid=(SELECT target_wid FROM accounts WHERE subject='fixture');
             UPDATE legacy SET subject='fixture'",
            "DELETE FROM legacy",
            "DELETE FROM routes",
            "UPDATE legacy SET kind='device'",
            "UPDATE routes SET kind='device'",
            "UPDATE routes SET route_version=2",
            "UPDATE accounts SET version=2 WHERE subject='frozen-1'",
            "UPDATE routes SET session_version=0",
            "UPDATE routes SET session_version=NULL",
            "UPDATE routes SET target='W'",
            "UPDATE legacy SET digest=zeroblob(32)",
            "UPDATE routes SET digest=zeroblob(31); UPDATE legacy SET digest=zeroblob(31)",
            "UPDATE legacy SET issuer='other'",
            "UPDATE legacy SET subject='fixture'",
            "UPDATE legacy SET session_id=' '",
            "UPDATE routes SET expires_at=1",
            &format!("UPDATE routes SET target_wid='{edge}'"),
        ] {
            put(&path,&original);
            Connection::open(&path).unwrap().execute_batch(damage).unwrap();
            repin(&mut public);
            let inputs=public.load(Action::Public).unwrap();
            assert!(matches!(mappings::check_directory(&inputs,public.wid),Err(Error::Integrity)));
            let result=import(&dst,Action::Public,&public,&inputs,&models,None,|_|panic!("unexpected write")).await;
            assert!(matches!(result,Err(Error::Integrity)));
            assert_eq!(counts(&db).await,(3,0,0,0));
        }
        put(&path, &original);
        repin(&mut public);
        let inputs = public.load(Action::Public).unwrap();
        let proof = import(
            &dst,
            Action::Public,
            &public,
            &inputs,
            &models,
            None,
            |_| true,
        )
        .await
        .unwrap();
        assert!(proof.sealed);
    }
    controlled(run).await;
}

#[tokio::test]
async fn pg_seal_requires_exact_pairs_and_the_original_frozen_account() {
    async fn run(db: Database, _control: PgPool, _: String) {
        let (edge, system) = scopes(&db).await;
        let dir = Folder::new();
        let [_, public, _] = roster(&dir.0, &db, edge, system, 1);
        provision_frozen(&db, &public).await;
        let inputs = public.load(Action::Public).unwrap();
        let expected = mappings::check_directory(&inputs, db.wid).unwrap();
        let actual = *public.accounts.keys().next().unwrap();
        let pool = roles::edge_import(&db, edge).await;
        let mut conn = pool.acquire().await.unwrap();
        let mut tx = target::scoped(&mut conn, edge).await.unwrap();
        let mut hash = Context::new(&SHA256);
        for path in &inputs.paths {
            hash.update(&source::fingerprint(path).unwrap());
        }
        let version = format!("{}:{CHUNK}", public.mapping(Action::Public).unwrap());
        let _batch = target::Destination::start(&mut tx, edge, hash.finish().as_ref(), &version)
            .await
            .unwrap();
        // All writes go through the actual scoped importer. Only the default
        // and the installed role trigger may set the origin flag.
        for fault in [
            "ok",
            "primary",
            "edge",
            "orphan",
            "wrong-version",
            "session-zero",
            "session-changed",
            "wrong-target",
            "short",
            "moved",
            "unlisted",
            "wrong-id",
            "changed-key",
        ] {
            tx.execute("SAVEPOINT fault").await.unwrap();
            let wid = match fault {
                "primary" => db.wid,
                "edge" => edge,
                _ => actual,
            };
            let owner = if fault == "primary" {
                "fixture"
            } else {
                "frozen-1"
            };
            sqlx::query(
                "INSERT INTO control.identity(wid,issuer,subject,target_wid,verified_at,version)
                    VALUES($1,'issuer',$2,$3,to_timestamp(0.001),1)",
            )
            .bind(edge)
            .bind(owner)
            .bind(if fault == "moved" { db.wid } else { wid })
            .execute(&mut *tx)
            .await
            .unwrap();
            let digest = match fault {
                "short" => vec![1u8; 31],
                "changed-key" => vec![9u8; 32],
                _ => vec![1u8; 32],
            };
            let inserted = sqlx::query(
                "INSERT INTO control.route(wid,kind,digest,target_wid,target,route_version,session_version,expires_at)
                 VALUES($1,'session',$2,$3,$4,$5,$6,to_timestamp(2000000000))")
                .bind(edge).bind(&digest).bind(wid)
                .bind(if fault=="wrong-target" {"W"} else {"N"})
                .bind(if fault=="wrong-version"{2_i64}else{1})
                .bind(match fault {"session-zero"=>0_i64,"session-changed"=>2,_=>1})
                .execute(&mut *tx).await;
            if fault == "short" {
                let error = inserted.unwrap_err();
                let constraint = error.as_database_error().unwrap();
                assert_eq!(constraint.code().as_deref(), Some("23514"));
                assert_eq!(constraint.constraint(), Some("route_digest_check"));
                tx.execute("ROLLBACK TO SAVEPOINT fault; RELEASE SAVEPOINT fault")
                    .await
                    .unwrap();
                continue;
            }
            assert_eq!(inserted.unwrap().rows_affected(), 1);
            if fault != "orphan" {
                sqlx::query(
                    "INSERT INTO control.legacy_session(wid,kind,digest,session_id,issuer,subject)
                         VALUES($1,'session',$2,$3,'issuer',$4)",
                )
                .bind(edge)
                .bind(&digest)
                .bind(if fault == "wrong-id" {
                    "wrong"
                } else {
                    "old-1"
                })
                .bind(owner)
                .execute(&mut *tx)
                .await
                .unwrap();
            }
            let approved = if fault == "unlisted" {
                vec![]
            } else {
                vec![actual]
            };
            let checked =
                target::verify_frozen_sessions(&mut tx, edge, db.wid, &approved, expected).await;
            if fault == "ok" {
                checked.unwrap();
            } else {
                assert_eq!(checked, Err(Error::Integrity), "{fault}");
            }
            tx.execute("ROLLBACK TO SAVEPOINT fault; RELEASE SAVEPOINT fault")
                .await
                .unwrap();
        }
        tx.rollback().await.unwrap();
        assert_eq!(counts(&db).await, (3, 0, 0, 0));
    }
    controlled(run).await;
}

#[tokio::test]
async fn restart_refuses_one_sided_batches_and_receipts_without_reopening_the_importer() {
    struct ControllerOnly(PgPool);
    impl database::Connector for ControllerOnly {
        async fn open(&self, cluster: &contract::Cluster, login: &str, _: i64) -> Result<PgPool> {
            assert!(login == cluster.role, "retired import login used");
            Ok(self.0.clone())
        }
    }
    controlled(|db, control, _| async move {
        let (edge, system) = scopes(&db).await;
        let dir = Folder::new();
        let [_, public, _] = roster(&dir.0, &db, edge, system, 1);
        provision_frozen(&db, &public).await;
        let dst = Destination {
            control,
            importer: roles::edge_import(&db, edge).await,
        };
        let models = registry();
        let inputs = public.load(Action::Public).unwrap();
        let version = format!("{}:{CHUNK}", public.mapping(Action::Public).unwrap());
        let old = version.replace("legacy-origin-v2", "legacy-origin-v1");
        assert_ne!(version, old);
        let without_devices = version.replace(":frozen-device-v1", "");
        assert_ne!(version, without_devices);
        let stopped = import(&dst, Action::Public, &public, &inputs, &models, None, |r| {
            r.chunks == 0
        })
        .await;
        assert_eq!(stopped, Err(Error::Interrupted));
        let update = "UPDATE control.import_batch SET mapping=$2 WHERE wid=$1";
        for obsolete in [&old, &without_devices] {
            sqlx::query(update)
                .bind(edge)
                .bind(obsolete)
                .execute(&db.admin)
                .await
                .unwrap();
            assert_eq!(
                import(
                    &dst,
                    Action::Public,
                    &public,
                    &inputs,
                    &models,
                    None,
                    |_| panic!()
                )
                .await,
                Err(Error::BatchConflict)
            );
        }
        sqlx::query(update)
            .bind(edge)
            .bind(&version)
            .execute(&db.admin)
            .await
            .unwrap();
        let proof = import(
            &dst,
            Action::Public,
            &public,
            &inputs,
            &models,
            None,
            |_| true,
        )
        .await
        .unwrap();
        let target = ControllerOnly(dst.control.clone());
        let replay = || {
            execute(Action::Public, &public, &models, &target, |_| {
                panic!("unexpected page")
            })
        };
        let receipt = public
            .batch_root
            .join(format!("verified-public-{}.json", proof.batch));
        let original = fs::read(&receipt).unwrap();
        for obsolete in [&old, &without_devices] {
            sqlx::query(update)
                .bind(edge)
                .bind(obsolete)
                .execute(&db.admin)
                .await
                .unwrap();
            assert_eq!(replay().await, Err(Error::BatchConflict));
        }
        sqlx::query(update)
            .bind(edge)
            .bind(&version)
            .execute(&db.admin)
            .await
            .unwrap();
        let mut stale: Json = contract::json_file(&receipt, None).unwrap();
        stale["version"] = json!(
            public
                .mapping(Action::Public)
                .unwrap()
                .replace("legacy-origin-v2", "legacy-origin-v1")
        );
        put(&receipt, &serde_json::to_vec(&stale).unwrap());
        assert_eq!(replay().await, Err(Error::Integrity));
        put(&receipt, &original);
        assert_eq!(
            replay().await.unwrap(),
            serde_json::to_value(proof).unwrap()
        );
    })
    .await;
}
