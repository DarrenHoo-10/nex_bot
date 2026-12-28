use super::*;

#[test]
fn only_assets_and_live_dictation_have_no_business_source() {
    for maps in [
        &[][..],
        &[Mapping::omit("schema_migrations", Disposition::Skip)][..],
    ] {
        let gaps = mappings::missing_domains(&[("D01", maps), ("D05", maps), ("D19", maps)]);
        assert_eq!(gaps.len(), 25);
        assert!(
            !gaps
                .iter()
                .any(|g| g.starts_with("D01/") || g.starts_with("D05/"))
        );
        assert!(gaps.iter().any(|g| g == "D19/feishu"));
    }
}

#[test]
fn verification_rechecks_each_input_and_journal_before_recording_proof() {
    for changed in ["core.db", "runtime.db", "forget-journal.json"] {
        let dir = Folder::new();
        let [_, _, mut raw] = fixture(
            &dir.0,
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            (123, 42),
        );
        let path = parsed(&raw).batch_root.join("primary");
        let file = path.join("manifest.json");
        let mut manifest: Json = contract::json_file(&file, None).unwrap();
        put(&path.join("forget-journal.json"), b"sealed");
        manifest["entries"]["forget-journal.json"] = json!(digest(b"sealed"));
        manifest["sizes"]["forget-journal.json"] = json!(6);
        let encoded = serde_json::to_vec(&manifest).unwrap();
        raw["snapshot"] = json!(digest(&encoded));
        put(&file, &encoded);
        let r = parsed(&raw);
        let inputs = r.load(Action::Primary).unwrap();
        let prepared = Prepared::open(&r, Action::Primary, &inputs, Some(staging::HOOKS)).unwrap();
        let models = registry();
        let layout = &models.primary;
        let mut progress = Progress::new(&r, Action::Primary, layout, &inputs).unwrap();
        let report = Report {
            batch: Uuid::new_v4(),
            tables: (layout.core.len() + layout.companion.len()) as u64,
            verified_tables: layout.targets().unwrap().len() as u64,
            mappings: layout
                .core
                .iter()
                .chain(&layout.companion)
                .map(|m| Audit {
                    domain: "test",
                    filter_reason: "test",
                    inserted_this_run: 0,
                    snapshot: 0,
                    source: m.source,
                    target: m.target,
                    disposition: m.disposition,
                    ignored: &[],
                    defaults: &[],
                    scanned: 0,
                    filtered: 0,
                    missing_parent: 0,
                    absent_ciphertext_rows: 0,
                })
                .collect(),
            ..Report::default()
        };
        put(&path.join(changed), b"replaced");
        progress.measure(&report);
        assert!(progress.saved.is_none());
        assert_eq!(
            progress.before_seal(&report, &prepared),
            Err(Error::Integrity)
        );
        assert!(progress.saved.is_none());
        assert!(
            !r.batch_root
                .join(format!("verified-primary-{}.json", report.batch))
                .exists()
        );
    }
}

#[tokio::test]
async fn session_rebuild_tables_are_also_checked_for_permissions_and_foreign_keys() {
    controlled(|db,control,_|async move{
        let mut models=registry();
        let mapping=crate::mapping::runtime::TABLES.iter().find(|m|m.source=="runtime_sessions").unwrap();
        models.primary.core.push(*mapping);
        let mapped=models.primary.targets().unwrap();
        let full=models.primary.all_targets().unwrap();
        assert_eq!(full.len(),mapped.len()+9);
        for name in ["session_event","session_branch","session_checkpoint","chat_provenance","pending_tool",
            "runtime_handover_proof","conversation_handovers","context_checkpoints","runtime_proposal"]{
            assert!(full.contains(&format!("app.{}",quote(name))));
        }
        assert_eq!(models.public.targets().unwrap(),models.public.all_targets().unwrap());
        let dst=Destination{control,importer:db.import.clone()};
        dst.permissions(db.wid,&models.primary).await.unwrap();
        database::independent(&dst.control,&models).await.unwrap();
        let role:String=sqlx::query_scalar("SELECT session_user::text").fetch_one(&db.import).await.unwrap();
        db.admin.execute(format!("REVOKE INSERT ON app.runtime_proposal FROM {role}").as_str()).await.unwrap();
        assert_eq!(dst.permissions(db.wid,&models.primary).await,Err(Error::Database));
        db.admin.execute("ALTER TABLE app.runtime_proposal ADD CONSTRAINT probe_fk FOREIGN KEY(wid) REFERENCES control.workspace(wid) NOT VALID").await.unwrap();
        assert_eq!(database::independent(&dst.control,&models).await,Err(Error::Integrity));
    }).await;
}

// Run with NEX_CUT_PREFLIGHT_SCALE=1 and --nocapture for the full-size timing.
// Normal test runs retain the same projections with a smaller data set.
#[tokio::test]
async fn time_restored_core_and_runtime_preflight() {
    controlled(|db,control,_|async move{
        let (edge,system)=scopes(&db).await;
        let dir=Folder::new();
        let [mut raw,_,_]=fixture(&dir.0,db.cut,db.wid,edge,system);
        let batch=parsed(&raw).batch_root;
        let core=batch.join("restored/core.db");
        let runtime=batch.join("restored/runtime.db");
        let rows=if std::env::var("NEX_CUT_PREFLIGHT_SCALE").as_deref()==Ok("1"){519_468}else{2048};
        Connection::open(&core).unwrap().execute_batch(&format!("
            CREATE TABLE agent_messages(id TEXT PRIMARY KEY,bot_id TEXT,workspace_id TEXT,owner_user_id TEXT,seq INTEGER,
                role TEXT,kind TEXT,sender_bot_id TEXT,task_id TEXT,content TEXT,source_key TEXT,created_at INTEGER,
                conversation_id TEXT,deleted_at INTEGER);
            WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<{rows})
            INSERT INTO agent_messages SELECT printf('m%06d',i),'assistant','personal','local-owner',i,'user','message',
                NULL,NULL,printf('%0525d',i),'probe-'||i,1780000000000+i,'thread',NULL FROM n;")).unwrap();
        let manifest=batch.join("backup/manifest.json");
        let mut data:Json=contract::json_file(&manifest,None).unwrap();
        let bytes=core.metadata().unwrap().len();
        data["entries"]["core.db"]=json!(contract::hex(&source::fingerprint(&core).unwrap()));
        data["sizes"]["core.db"]=json!(bytes);
        let encoded=serde_json::to_vec(&data).unwrap();
        put(&manifest,&encoded);
        raw["backup_hash"]=json!(digest(&encoded));
        let mut stale=raw.clone();
        stale["backup_hash"]=json!("0".repeat(64));
        assert!(parsed(&stale).load(Action::Preflight).is_err());
        let r=parsed(&raw);
        let model=crate::mapping::conversations::TABLES.iter().find(|m|m.source=="agent_messages").unwrap();
        let mut maps=registry().preflight_core;
        maps.push(*model);
        maps.extend_from_slice(PROJECTIONS);
        let registry=Registry::build(&maps).unwrap();
        db.admin.execute("UPDATE control.authority SET phase='HOLD',cut_epoch=0").await.unwrap();
        let g=Destination{control:control.clone(),importer:roles::edge_import(&db,edge).await};
        let w=Destination{control:control.clone(),importer:db.import.clone()};
            let start=Instant::now();
            let inputs=r.load(Action::Preflight).unwrap();
            let loaded=start.elapsed();
            assert_eq!(database::check(&control,&r,Action::Preflight,&inputs.accounts).await.unwrap(),Batch::Empty);
            database::independent(&control,&registry).await.unwrap();
            g.permissions(edge,&registry.public).await.unwrap();
            w.permissions(r.wid,&registry.primary).await.unwrap();
            let checked=start.elapsed();
            preflight(&r,&inputs,&registry,staging::HOOKS).unwrap();
            eprintln!("cut_preflight rows={} core_bytes={bytes} runtime_bytes={} load_ms={} pg_ms={} scan_and_recheck_ms={} total_ms={}",
                rows+532,runtime.metadata().unwrap().len(),loaded.as_millis(),(checked-loaded).as_millis(),(start.elapsed()-checked).as_millis(),start.elapsed().as_millis());
    }).await;
}

#[test]
fn explicit_frozen_roster_supersedes_the_installation_inventory() {
    let dir = Folder::new();
    let [_, _, mut raw] = fixture(
        &dir.0,
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        (123, 42),
    );
    let wid = Uuid::new_v4();
    raw["accounts"] = json!({wid.to_string():"4".repeat(64)});
    let inputs = parsed(&raw).load(Action::Primary).unwrap();
    assert_eq!(inputs.accounts.len(), 2);
    assert_eq!(inputs.accounts[&wid], "4".repeat(64));
    raw["accounts"] = json!({});
    assert_eq!(
        parsed(&raw).load(Action::Primary).unwrap().accounts.len(),
        1
    );
    raw.as_object_mut().unwrap().remove("accounts");
    assert!(contract::decode::<Request>(raw.to_string().as_bytes()).is_err());
    for invalid in [
        json!({wid.simple().to_string():"1".repeat(64)}),
        json!({wid.to_string():"A".repeat(64)}),
        json!({Uuid::nil().to_string():"1".repeat(64)}),
        json!({wid.to_string():"1".repeat(64),Uuid::new_v4().to_string():"1".repeat(64)}),
    ] {
        raw["accounts"] = invalid;
        assert!(contract::decode::<Request>(raw.to_string().as_bytes()).is_err());
    }
    raw["accounts"] = json!({wid.to_string():"1".repeat(64)});
    let dup = raw.to_string().replace(
        &format!(r#""{wid}":"{}""#, "1".repeat(64)),
        &format!(
            r#""{wid}":"{}","{wid}":"{}""#,
            "1".repeat(64),
            "2".repeat(64)
        ),
    );
    assert!(contract::decode::<Request>(dup.as_bytes()).is_err());
    raw["accounts"] = Json::Null;
    assert!(contract::decode::<Request>(raw.to_string().as_bytes()).is_err());
}

#[test]
fn legacy_probe_counts_only_frozen_session_routes_and_pins_the_file() {
    let dir = Folder::new();
    let [_, raw, _] = fixture(
        &dir.0,
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        (123, 42),
    );
    let r = parsed(&raw);
    let file = r.batch_root.join("public/edge-routes.sqlite");
    let wid = Uuid::new_v4();
    let name = digest(br#"["issuer","older"]"#);
    let expected = BTreeMap::from([(wid, name)]);
    let db = Connection::open(&file).unwrap();
    db.execute(
        "INSERT INTO accounts VALUES('issuer','older',?,1,1)",
        [wid.to_string()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO routes VALUES('session',x'01',?,'N',1,1,2)",
        [wid.to_string()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO routes VALUES('device',x'02',?,'N',1,0,2)",
        [wid.to_string()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO legacy VALUES(x'01','session','s','issuer','older')",
        [],
    )
    .unwrap();
    drop(db);
    let count = || {
        frozen_session_counts(
            &r.batch_root,
            r.cut_id,
            1,
            r.edge,
            r.snapshot.as_deref().unwrap(),
            &expected,
        )
    };
    assert_eq!(count(), Err(Error::Integrity));
    let path = r.batch_root.join("public/inputs.json");
    let mut pin: Json = contract::json_file(&path, None).unwrap();
    pin["routes"] = json!(contract::hex(&source::fingerprint(&file).unwrap()));
    put(&path, &serde_json::to_vec(&pin).unwrap());
    assert_eq!(count().unwrap(), BTreeMap::from([(wid, 1)]));
}

#[test]
fn reopened_file_must_be_the_same_object_even_for_identical_contents() {
    let dir = Folder::new();
    let path = dir.0.join("copy.db");
    put(&path, b"identical bytes");
    let pin = source::Pinned::open(&path).unwrap();
    pin.check(&path).unwrap();
    fs::rename(&path, dir.0.join("prior.db")).unwrap();
    put(&path, b"identical bytes");
    assert_eq!(pin.check(&path), Err(Error::Integrity));
}

#[tokio::test]
async fn inspect_rejects_a_valid_sqlite_replacement_before_opening_any_batch() {
    let dir = Folder::new();
    let [_, raw, _] = fixture(
        &dir.0,
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        (123, 42),
    );
    let req = parsed(&raw);
    let inputs = req.load(Action::Public).unwrap();
    let prepared = Prepared::open(&req, Action::Public, &inputs, None).unwrap();
    let layout = registry().public;
    let mut progress = Progress::new(&req, Action::Public, &layout, &inputs).unwrap();
    let pool = PgPoolOptions::new().connect_lazy_with(Default::default());
    let cut = Cut {
        prepared: &prepared,
        progress: &mut progress,
        control: &pool,
    };
    let version = req.mapping(Action::Public).unwrap();
    let plan = Plan {
        wid: req.edge,
        version: &version,
        chunk_size: CHUNK,
        secrets: Some(&inputs.secrets),
        seal: true,
    };
    let files = layout.files(&prepared.paths);
    assert!(Import::inspect(&plan, &files, Some(&cut)).is_ok());
    Connection::open(&prepared.paths[0])
        .unwrap()
        .execute("UPDATE users SET display_name='unapproved'", [])
        .unwrap();
    assert!(matches!(
        Import::inspect(&plan, &files, Some(&cut)),
        Err(Error::Integrity)
    ));
}
