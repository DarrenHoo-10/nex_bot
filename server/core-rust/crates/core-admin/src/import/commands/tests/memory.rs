//! The real release, a 143-schema SQLite backup and installed PG roles.
//! Never open a service listener or obtain credentials from the host.
use super::*;
use core_domain::legacy_crypto::WorkspaceCipher;

const JOURNAL: &str = "forget-journal.json";
fn record() -> Json {
    json!({"id":"rule","plan":{"documents":["lost"],"tasks":[],"messages":[],"bots":[],
        "workspaceMemories":["note"],"selectorHash":"s","revision":"r"}})
}

fn encrypted(record: &Json) -> String {
    WorkspaceCipher::from_root(&[42; 32], None)
        .unwrap()
        .encrypt_json(&[record])
        .unwrap()
}

fn snapshot(
    root: &Path,
    cut: Uuid,
    wid: Uuid,
    edge: Uuid,
    system: (i64, i64),
    journal: Option<&str>,
    status: &str,
) -> [Request; 3] {
    snapshot_with(root, cut, wid, edge, system, (journal, status), |_| {})
}

pub(super) fn snapshot_with(
    root: &Path,
    cut: Uuid,
    wid: Uuid,
    edge: Uuid,
    system: (i64, i64),
    (journal, status): (Option<&str>, &str),
    edit: impl FnOnce(&Connection),
) -> [Request; 3] {
    let [mut pre, mut public, mut primary] = fixture(root, cut, wid, edge, system);
    // Match the isolated router test's process-wide frozen selection.
    feishu::choose_app(root, Some(json!("a")));
    let dir = root.join(cut.to_string());
    let main = dir.join("primary");
    let path = main.join("core.db");
    fs::remove_file(&path).unwrap();
    let db = Connection::open(&path).unwrap();
    db.execute_batch(include_str!(
        "../../../../../../fixtures/legacy/schema-143.sql"
    ))
    .unwrap();
    db.execute_batch(r#"
      PRAGMA foreign_keys=ON;
      INSERT INTO sync_state(id,privacy_epoch) VALUES(1,7);
      INSERT INTO sync_events(seq,kind,created_at) VALUES(1,'state',1);
      INSERT INTO users(id,display_name,status,created_at) VALUES('local-owner','fixture','active',1);
      INSERT INTO workspaces(id,core_id,owner_user_id,name,status,created_at) VALUES('personal','personal','local-owner','fixture','active',1);
      INSERT INTO memberships(workspace_id,user_id,status,created_at) VALUES('personal','local-owner','active',1);
      INSERT INTO bots(id,workspace_id,owner_user_id,name,instructions,status,created_at)
        VALUES('bot','personal','local-owner','fixture','','active',1);
      INSERT INTO agent_inboxes(bot_id,workspace_id,owner_user_id,next_seq) VALUES('bot','personal','local-owner',2);
      INSERT INTO agent_messages(id,bot_id,workspace_id,owner_user_id,seq,role,kind,content,source_key,created_at,deleted_at)
        VALUES('withdrawn','bot','personal','local-owner',1,'user','message','[已遗忘]','fixture-m',1,3);
      INSERT INTO assistant_memories(id,bot_id,kind,title,content,refs_json,created_at,updated_at)
        VALUES('derived','bot','fact','old','discarded','[{"id":"withdrawn"}]',1,1);
      INSERT INTO memory_documents(id,workspace_id,owner_user_id,scope,title,storage_key,content_hash,source_json,status,created_at,updated_at)
        SELECT id,'personal','local-owner','workspace','title','key-'||id,printf('%064d',0),'{}','active',1,1
        FROM (SELECT 'lost' id UNION ALL SELECT 'nexagent-a2' UNION ALL SELECT 'kept');
      INSERT INTO memory_content VALUES('lost','discarded'),('kept','kept'),
        ('nexagent-a2','- 2026-12-01 · discarded'||char(10)||'- 2026-12-02 · retained');
      INSERT INTO workspace_memories(id,workspace_id,owner_user_id,scope,kind,content,source_ref,content_hash,created_at,updated_at)
        VALUES('note','personal','local-owner','workspace','decision','discarded','doc:nexagent-a2:v1',printf('%064d',0),1,1);
      INSERT INTO memory_vectors SELECT 'document',document_id,'model',1,x'0000803f','digest',1 FROM memory_content;
      INSERT INTO memory_vectors VALUES('memory','derived','model',1,x'0000803f','digest',1);
      INSERT INTO document_chunks SELECT document_id,0,'',1,1,content,'digest',1 FROM memory_content;
      INSERT INTO document_chunk_vectors SELECT document_id,0,0,'model',1,x'0000803f','digest',1 FROM memory_content;
      INSERT INTO document_chunk_vectors VALUES('kept',99,0,'model',1,x'0000803f','orphan',1);
    "#).unwrap();
    if status.is_empty() {
        // Even with zero rules, existing tombstones and withdrawn messages
        // must still scrub derived data in the private copy.
        db.execute_batch(
            "UPDATE memory_documents SET status='deleted' WHERE id='lost';
            UPDATE workspace_memories SET status='deleted' WHERE id='note'",
        )
        .unwrap();
    } else {
        db.execute("INSERT INTO memory_forget_rules VALUES('rule','s',?1,?2,1,CASE WHEN ?2='completed' THEN 2 END)",
          rusqlite::params![record()["plan"].to_string(),status]).unwrap();
    }
    edit(&db);
    assert!(
        !db.prepare("PRAGMA foreign_key_check")
            .unwrap()
            .exists([])
            .unwrap()
    );
    drop(db);
    let runtime_path = main.join("runtime.db");
    Connection::open(&runtime_path)
        .unwrap()
        .execute_batch(
            "ALTER TABLE projections ADD COLUMN entries TEXT;
         ALTER TABLE projection_entries ADD COLUMN entry_id TEXT;
         ALTER TABLE projection_entries ADD COLUMN json TEXT;
         INSERT INTO projections VALUES('orphan','[]');
         INSERT INTO projection_entries VALUES('orphan',1,'withdrawn','{}');",
        )
        .unwrap();
    let runtime = fs::read(runtime_path).unwrap();
    put(&dir.join("restored/runtime.db"), &runtime);
    let core = fs::read(&path).unwrap();
    for file in [
        path.clone(),
        dir.join("restored/core.db"),
        dir.join("public/edge-primary.sqlite"),
    ] {
        put(&file, &core);
    }
    for (kind, scope, request, identity) in [
        ("primary", "primary", &mut primary, "snapshot"),
        ("backup", "restored", &mut pre, "backup_hash"),
    ] {
        let manifest = dir.join(kind).join("manifest.json");
        let mut pin: Json = contract::json_file(&manifest, None).unwrap();
        pin["entries"]["core.db"] = json!(digest(&core));
        pin["sizes"]["core.db"] = json!(core.len());
        pin["entries"]["runtime.db"] = json!(digest(&runtime));
        pin["sizes"]["runtime.db"] = json!(runtime.len());
        if let Some(bytes) = journal {
            put(&dir.join(scope).join(JOURNAL), bytes.as_bytes());
            pin["entries"][JOURNAL] = json!(digest(bytes.as_bytes()));
            pin["sizes"][JOURNAL] = json!(bytes.len());
        }
        let bytes = serde_json::to_vec(&pin).unwrap();
        put(&manifest, &bytes);
        request[identity] = json!(digest(&bytes));
    }
    let public_pin = dir.join("public/inputs.json");
    let mut pin: Json = contract::json_file(&public_pin, None).unwrap();
    pin["identity"] = json!(digest(&core));
    pin["snapshot"] = primary["snapshot"].clone();
    public["snapshot"] = primary["snapshot"].clone();
    put(&public_pin, &serde_json::to_vec(&pin).unwrap());
    for (request, action) in [
        (&mut primary, Action::Primary),
        (&mut public, Action::Public),
    ] {
        request["source_hash"] = json!(
            contract::source_digest(&parsed(request).paths(action))
                .unwrap()
                .0
        );
    }
    [parsed(&pre), parsed(&public), parsed(&primary)]
}

fn assert_scrubbed(prepared: &Prepared, rules: i64) {
    let db = source::Source::reader(&prepared.paths[0]).unwrap();
    let ok:bool=db.0.query_row("SELECT
        (SELECT content='' FROM memory_content WHERE document_id='lost')
        AND (SELECT content NOT LIKE '%discarded%' AND content LIKE '%retained%' FROM memory_content WHERE document_id='nexagent-a2')
        AND (SELECT status='deleted' AND content='' FROM workspace_memories WHERE id='note')
        AND (SELECT status='deleted' AND content='' FROM assistant_memories WHERE id='derived')
        AND (SELECT deleted_at IS NOT NULL FROM agent_messages WHERE id='withdrawn')
        AND (SELECT group_concat(ref_id)='kept' FROM memory_vectors)
        AND (SELECT group_concat(document_id)='kept' FROM document_chunks)
        AND (SELECT group_concat(document_id)='kept' FROM document_chunk_vectors)
        AND (SELECT count(*)=?1 FROM memory_forget_rules WHERE status='completed')",[rules],|r|r.get(0)).unwrap();
    assert!(ok);
}

#[test]
fn release_rebuilds_the_same_clean_copy_with_and_without_a_journal() {
    let log = encrypted(&record());
    for journal in [None, Some(log.as_str())] {
        let dir = Folder::new();
        let [pre, public, primary] = snapshot(
            &dir.0,
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            (1, 2),
            journal,
            if journal.is_some() { "completed" } else { "" },
        );
        let registry = Registry::production().unwrap();
        let inputs = pre.load(Action::Preflight).unwrap();
        crate::import::preflight::RECEIPT_SCANS.set(0);
        preflight(&pre, &inputs, &registry, preparation::RELEASE.unwrap()).unwrap();
        assert_eq!(crate::import::preflight::RECEIPT_SCANS.get(), 1);
        let gateway = public.load(Action::Public).unwrap();
        let original = Prepared::open(&public, Action::Public, &gateway, None).unwrap();
        assert_eq!(original.paths, gateway.paths);
        assert!(original.journal.is_none());
        let inputs = primary.load(Action::Primary).unwrap();
        let before = contract::source_digest(&inputs.paths).unwrap();
        let open =
            || Prepared::open(&primary, Action::Primary, &inputs, preparation::RELEASE).unwrap();
        let first = open();
        assert_scrubbed(&first, i64::from(journal.is_some()));
        first.verify(&primary).unwrap();
        let hash = first.hash.clone();
        drop(first);
        let scratch = primary.batch_root.join(".primary-stage");
        private_dir(&scratch);
        put(&scratch.join("core.db"), b"interrupted");
        put(&scratch.join("core.db-wal"), b"interrupted");
        let next = open();
        assert_scrubbed(&next, i64::from(journal.is_some()));
        assert_eq!(hash, next.hash);
        assert_eq!(contract::source_digest(&inputs.paths).unwrap(), before);
        let current = fs::read(primary.batch_root.join("primary").join(JOURNAL)).ok();
        assert_eq!(
            current.as_deref().map(digest),
            journal.map(|s| digest(s.as_bytes()))
        );
    }
}

#[test]
fn memory_preparation_never_replays_or_seals_an_unverified_generation() {
    let valid = encrypted(&record());
    let mut changed = record();
    changed["plan"]["documents"] = json!(["kept"]);
    let mismatch = encrypted(&changed);
    for (status, log) in [
        ("completed", mismatch.as_str()),
        ("pending", &valid),
        ("cleaning", &valid),
        ("", &valid),
        ("completed", "damaged"),
    ] {
        let dir = Folder::new();
        let [pre, _, primary] = snapshot(
            &dir.0,
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            (1, 2),
            Some(log),
            status,
        );
        let registry = Registry::production().unwrap();
        let inputs = pre.load(Action::Preflight).unwrap();
        assert!(preflight(&pre, &inputs, &registry, preparation::RELEASE.unwrap()).is_err());
        let inputs = primary.load(Action::Primary).unwrap();
        let before = contract::source_digest(&inputs.paths).unwrap();
        assert!(Prepared::open(&primary, Action::Primary, &inputs, preparation::RELEASE).is_err());
        assert!(!primary.batch_root.join(".primary-stage").exists());
        assert_eq!(contract::source_digest(&inputs.paths).unwrap(), before);
        assert!(!fs::read_dir(&primary.batch_root).unwrap().any(|e| {
            e.unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("verified-")
        }));
    }
}

pub(super) struct Installed {
    pub(super) admin: PgPool,
    pub(super) control: PgPool,
    pub(super) oid: i64,
}

impl database::Connector for Installed {
    async fn open(&self, cluster: &contract::Cluster, login: &str, oid: i64) -> Result<PgPool> {
        assert_eq!(oid, self.oid);
        Ok(if login == cluster.role {
            self.control.clone()
        } else {
            as_login(&self.admin, login)
        })
    }
}

#[tokio::test]
async fn installed_memory_cutover_verifies_interrupts_resumes_and_replays_only_the_same_proof() {
    controlled(|db,control,_|async move {
        let (edge,system)=scopes(&db).await;
        let dir=Folder::new();
        let log=encrypted(&record());
        let [pre,public,primary]=snapshot_with(&dir.0,db.cut,db.wid,edge,system,(Some(&log),"completed"),|legacy|{
            legacy.execute_batch(r#"
              INSERT INTO conversation_episodes VALUES
                ('ep','bot','c','a','b',3,4,'摘要','','待办','[ ]',1,4,'unused','{ "key": 1 }');
              INSERT INTO assistant_memories(id,bot_id,kind,title,content,refs_json,version,created_at,updated_at)
                VALUES('kept-memory','bot','fact','title','text',
                  '[{"id":"episode:ep","hash":"h","botId":"bot"},null,{"id":"episode:ep"}]',2,1,2);
              INSERT INTO assistant_memory_versions VALUES
                ('kept-memory',1,'history','[false,{"id":"episode:ep","hash":"old"}]',1),
                ('derived',1,'discarded','[{"id":"withdrawn"}]',1);
            "#).unwrap();
        });
        let registry=Registry::production().unwrap();
        let targets=registry.primary.all_targets().unwrap();
        assert!(!targets.iter().any(|name|name.contains("assistant_memory_refs")));
        // A trigger-owned projection needs neither direct reads nor writes
        // from the import login, including after a partial batch.
        let login:String=sqlx::query_scalar("SELECT quote_ident(session_user)").fetch_one(&db.import).await.unwrap();
        db.admin.execute(format!("REVOKE SELECT ON app.assistant_memory_refs,
            app.assistant_memory_refs_short,app.assistant_memory_refs_long FROM {login}").as_str()).await.unwrap();
        let connect=Installed{admin:db.admin.clone(),control,oid:system.1};
        db.admin.execute("UPDATE control.authority SET phase='HOLD',cut_epoch=0").await.unwrap();
        assert_eq!(execute(Action::Preflight,&pre,&registry,&connect,|_|true).await.unwrap(),json!(true));
        db.admin.execute("UPDATE control.authority SET phase='IMPORTING',cut_epoch=1").await.unwrap();
        let gateway=execute(Action::Public,&public,&registry,&connect,|_|true).await.unwrap();
        assert_eq!(gateway["sealed"],true);
        assert!(gateway.get("prepared_hash").is_none());
        sqlx::query("UPDATE control.authority SET phase='RUST_ACTIVE' WHERE wid=$1").bind(edge).execute(&db.admin).await.unwrap();

        let paused=execute(Action::Primary,&primary,&registry,&connect,|r|r.chunks==0).await;
        assert_eq!(paused,Err(Error::Interrupted));
        let (batch,mapping,hash):(Uuid,String,String)=sqlx::query_as(
            "SELECT batch_id,mapping,encode(snapshot,'hex') FROM control.import_batch WHERE wid=$1 AND state='loading'")
            .bind(db.wid).fetch_one(&db.admin).await.unwrap();
        let path=primary.batch_root.join(format!("verified-primary-{batch}.json"));
        assert!(!path.exists());
        assert!(mapping.contains(preparation::version()));
        let old=mapping.replace(preparation::version(),&"0".repeat(64));
        let update="UPDATE control.import_batch SET mapping=$2 WHERE batch_id=$1";
        sqlx::query(update).bind(batch).bind(&old).execute(&db.admin).await.unwrap();
        assert_eq!(execute(Action::Primary,&primary,&registry,&connect,|_|panic!()).await,Err(Error::BatchConflict));
        assert!(!path.exists());
        sqlx::query(update).bind(batch).bind(mapping).execute(&db.admin).await.unwrap();
        let proof=execute(Action::Primary,&primary,&registry,&connect,|_|true).await.unwrap();
        assert_eq!(proof["batch"],json!(batch));
        assert_eq!(proof["prepared_hash"],hash);
        assert_eq!(proof["sealed"],true);
        assert!(path.exists());
        assert_eq!(execute(Action::Primary,&primary,&registry,&connect,|_|panic!()).await.unwrap(),proof);
        let clean:bool=sqlx::query_scalar("SELECT
            (SELECT content='' FROM app.memory_content WHERE wid=$1 AND document_id='lost')
            AND (SELECT content NOT LIKE '%discarded%' AND content LIKE '%retained%' FROM app.memory_content WHERE wid=$1 AND document_id='nexagent-a2')
            AND (SELECT status='deleted' AND content='' FROM app.assistant_memories WHERE wid=$1 AND id='derived')
            AND NOT EXISTS(SELECT FROM app.memory_vectors WHERE wid=$1 AND ref_id<>'kept')
            AND NOT EXISTS(SELECT FROM app.message WHERE wid=$1 AND id='withdrawn' AND deleted_ms IS NULL)")
            .bind(db.wid).fetch_one(&db.admin).await.unwrap();
        assert!(clean);
        let hashes:(String,String)=sqlx::query_as("SELECT
            (SELECT content_hash FROM app.message WHERE wid=$1 AND id='withdrawn'),
            (SELECT content_hash FROM app.conversation_episodes WHERE wid=$1 AND id='ep')")
            .bind(db.wid).fetch_one(&db.admin).await.unwrap();
        assert_eq!(hashes,(digest("[已遗忘]".as_bytes()),
            digest("摘要\n\n待办\n[ ]\n{ \"key\": 1 }".as_bytes())));
        let refs:Json=sqlx::query_scalar("SELECT jsonb_agg(jsonb_build_array(memory_id,history_version,
            ord,ref_id,ref_hash,ref_bot_id) ORDER BY history_version NULLS FIRST,ord)
            FROM app.assistant_memory_refs WHERE wid=$1")
            .bind(db.wid).fetch_one(&db.admin).await.unwrap();
        assert_eq!(refs,json!([
            ["kept-memory",null,1,"episode:ep","h","bot"],
            ["kept-memory",null,2,null,null,null],
            ["kept-memory",null,3,"episode:ep",null,null],
            ["kept-memory",1,1,null,null,null],
            ["kept-memory",1,2,"episode:ep","old",null]
        ]));
        let original=primary.paths(Action::Primary);
        assert_eq!(Some(contract::source_digest(&original).unwrap().0),primary.source_hash);
        // Exercise the final proof gate separately from manifest pinning.
        assert_sealed_rejects_uncovered_rules(&primary,&registry,batch,&hash);
        // An installed key changed after sealing must not authenticate a replay.
        let key=dir.0.join("vault-key.bin");
        put(&key,&[39;32]);
        assert_eq!(execute(Action::Primary,&primary,&registry,&connect,|_|panic!()).await,Err(Error::Key));
        put(&key,&[42;32]);
        let journal=primary.batch_root.join("primary").join(JOURNAL);
        fs::remove_file(&journal).unwrap();
        assert!(execute(Action::Primary,&primary,&registry,&connect,|_|panic!()).await.is_err());
        let mut old=record();
        old["id"]=json!("prior");
        put(&journal,encrypted(&old).as_bytes());
        assert_eq!(execute(Action::Primary,&primary,&registry,&connect,|_|panic!()).await,Err(Error::Integrity));
        put(&journal,log.as_bytes());
        assert!(execute(Action::Primary,&primary,&registry,&connect,|_|panic!()).await.unwrap()==proof);
        put(&primary.batch_root.join("primary").join(JOURNAL),b"changed");
        assert_eq!(execute(Action::Primary,&primary,&registry,&connect,|_|panic!()).await,Err(Error::Integrity));
        // Simulate a faulty rebuild that preserved the number of rows.
        let mut tx=db.admin.begin().await.unwrap();
        tx.execute("SET LOCAL session_replication_role='replica'").await.unwrap();
        let changed=sqlx::query("UPDATE app.assistant_memory_refs SET ref_hash='wrong'
            WHERE wid=$1 AND memory_id='kept-memory' AND history_version=1 AND ord=2")
            .bind(db.wid).execute(&mut *tx).await.unwrap();
        assert_eq!(changed.rows_affected(),1);
        tx.commit().await.unwrap();
        assert_eq!(database::verify_memory_refs(&connect.control,db.wid).await,Err(Error::Integrity));
    }).await;
}

fn assert_sealed_rejects_uncovered_rules(
    r: &Request,
    registry: &Registry,
    batch: Uuid,
    hash: &str,
) {
    let mut inputs = r.load(Action::Primary).unwrap();
    let older = Folder::new();
    let empty = WorkspaceCipher::from_root(&[42; 32], None)
        .unwrap()
        .encrypt("[]")
        .unwrap();
    let [_, _, previous] = snapshot(
        &older.0,
        Uuid::new_v4(),
        r.wid,
        r.edge,
        (1, 2),
        Some(&empty),
        "",
    );
    let old_log = previous.load(Action::Primary).unwrap().journal;
    assert!(old_log.is_some());
    for log in [None, old_log] {
        inputs.journal = log;
        let progress = Progress::new(r, Action::Primary, &registry.primary, &inputs).unwrap();
        assert!(matches!(progress.proof(batch, hash), Err(Error::Integrity)));
    }
}

#[tokio::test]
async fn missing_or_stale_generation_stops_primary_before_reservation_and_is_private_to_it() {
    let mut old = record();
    old["id"] = json!("prior");
    let cipher = WorkspaceCipher::from_root(&[42; 32], None).unwrap();
    let truncated = encrypted(&record());
    let swapped = cipher.encrypt_json(&[record(), old]).unwrap();
    for log in [None, Some(truncated), Some(swapped)] {
        controlled(move |db, control, _| async move {
            let (edge, system) = scopes(&db).await;
            let dir = Folder::new();
            let [pre, public, primary] = snapshot_with(
                &dir.0,
                db.cut,
                db.wid,
                edge,
                system,
                (log.as_deref(), "completed"),
                |db| {
                    db.execute_batch(
                        "INSERT INTO memory_forget_rules
                        SELECT 'second',selector_hash,plan_json,status,created_at,completed_at
                        FROM memory_forget_rules WHERE id='rule'",
                    )
                    .unwrap();
                },
            );
            let registry = Registry::production().unwrap();
            let connect = Installed {
                admin: db.admin.clone(),
                control,
                oid: system.1,
            };
            db.admin
                .execute("UPDATE control.authority SET phase='HOLD',cut_epoch=0")
                .await
                .unwrap();
            assert!(matches!(
                execute(Action::Preflight, &pre, &registry, &connect, |_| panic!()).await,
                Err(Error::Integrity)
            ));
            db.admin
                .execute("UPDATE control.authority SET phase='IMPORTING',cut_epoch=1")
                .await
                .unwrap();
            // The public command must not even open a primary journal.
            let path = primary.batch_root.join("primary").join(JOURNAL);
            if log.is_some() {
                fs::remove_file(&path).unwrap();
            }
            let result = execute(Action::Public, &public, &registry, &connect, |_| true)
                .await
                .unwrap();
            assert_eq!(result["sealed"], true);
            if let Some(bytes) = log {
                put(&path, bytes.as_bytes());
            }
            sqlx::query("UPDATE control.authority SET phase='RUST_ACTIVE' WHERE wid=$1")
                .bind(edge)
                .execute(&db.admin)
                .await
                .unwrap();
            assert!(matches!(
                execute(Action::Primary, &primary, &registry, &connect, |_| panic!()).await,
                Err(Error::Integrity)
            ));
            let batches: i64 =
                sqlx::query_scalar("SELECT count(*) FROM control.import_batch WHERE wid=$1")
                    .bind(db.wid)
                    .fetch_one(&db.admin)
                    .await
                    .unwrap();
            assert_eq!(batches, 0);
            assert!(!primary.batch_root.join(".primary-stage").exists());
        })
        .await;
    }
}

#[tokio::test]
async fn sealed_primary_without_journal_authenticates_both_replaced_keys_and_recovers() {
    struct ControllerOnly(PgPool);
    impl database::Connector for ControllerOnly {
        async fn open(&self, cluster: &contract::Cluster, login: &str, _: i64) -> Result<PgPool> {
            assert!(
                login == cluster.role,
                "unexpected access to retired import role"
            );
            Ok(self.0.clone())
        }
    }
    controlled(|db, control, _| async move {
        let (edge, system) = scopes(&db).await;
        let dir = Folder::new();
        let [pre, public, primary] =
            snapshot_with(&dir.0, db.cut, db.wid, edge, system, (None, ""), |src| {
                let cipher = WorkspaceCipher::from_root(&[42; 32], None).unwrap();
                src.execute(
                    "INSERT INTO secrets VALUES('model-key',?)",
                    [cipher.encrypt("synthetic").unwrap()],
                )
                .unwrap();
            });
        let vault = dir.0.join("vault-key.bin");
        let edge_key = dir.0.join("edge-key.bin");
        put(&edge_key, &[42; 32]);
        let ops = dir.0.join("operations.json");
        let site = dir.0.join("site.json");
        let mut operations: Json = contract::json_file(&ops, None).unwrap();
        let mut config: Json = contract::json_file(&site, None).unwrap();
        operations["edge_root"] = json!(edge_key);
        let raw = serde_json::to_vec(&operations).unwrap();
        config["operations_sha256"] = json!(digest(&raw));
        put(&ops, &raw);
        put(&site, &serde_json::to_vec(&config).unwrap());
        let registry = Registry::production().unwrap();
        let replay = ControllerOnly(control.clone());
        let installed = Installed {
            admin: db.admin.clone(),
            control,
            oid: system.1,
        };
        let original = contract::source_digest(&primary.paths(Action::Primary)).unwrap();
        db.admin
            .execute("UPDATE control.authority SET phase='HOLD',cut_epoch=0")
            .await
            .unwrap();
        assert_eq!(
            execute(Action::Preflight, &pre, &registry, &installed, |_| true)
                .await
                .unwrap(),
            json!(true)
        );
        db.admin
            .execute("UPDATE control.authority SET phase='IMPORTING',cut_epoch=1")
            .await
            .unwrap();
        let g = execute(Action::Public, &public, &registry, &installed, |_| true)
            .await
            .unwrap();
        let g_file = public.batch_root.join(format!(
            "verified-public-{}.json",
            g["batch"].as_str().unwrap()
        ));
        let public_receipt: Json = contract::json_file(&g_file, None).unwrap();
        assert!(public_receipt.get("primary_tag").is_none());
        assert!(public_receipt["public_tag"].is_string());
        assert!(g.get("public_tag").is_none() && g.get("primary_tag").is_none());
        let public_bytes = fs::read(&g_file).unwrap();
        let read_public = || {
            execute(Action::Public, &public, &registry, &replay, |_| {
                panic!("public batch was rewritten")
            })
        };
        let private_log = primary.batch_root.join("primary").join(JOURNAL);
        put(&private_log, b"invalid private input");
        assert!(read_public().await.unwrap() == g);
        for file in [&vault, &edge_key] {
            put(file, &[17; 32]);
        }
        assert!(public.load(Action::Public).unwrap().journal.is_none());
        assert!(matches!(read_public().await, Err(Error::Key)));
        assert!(fs::read(&g_file).unwrap() == public_bytes);
        for file in [&vault, &edge_key] {
            put(file, &[42; 32]);
        }
        assert!(read_public().await.unwrap() == g);
        let mut changed = public_receipt.clone();
        changed.as_object_mut().unwrap().remove("public_tag");
        put(&g_file, &serde_json::to_vec(&changed).unwrap());
        assert!(matches!(read_public().await, Err(Error::Integrity)));
        changed["public_tag"] = Json::Null;
        put(&g_file, &serde_json::to_vec(&changed).unwrap());
        assert!(read_public().await.is_err());
        let mut tag = public_receipt["public_tag"].as_str().unwrap().to_owned();
        tag.replace_range(..1, if tag.starts_with('A') { "B" } else { "A" });
        changed["public_tag"] = json!(tag);
        put(&g_file, &serde_json::to_vec(&changed).unwrap());
        assert!(matches!(read_public().await, Err(Error::Key)));
        put(&g_file, &public_bytes);
        assert!(read_public().await.unwrap() == g);
        fs::remove_file(private_log).unwrap();
        sqlx::query("UPDATE control.authority SET phase='RUST_ACTIVE' WHERE wid=$1")
            .bind(edge)
            .execute(&db.admin)
            .await
            .unwrap();
        let proof = execute(Action::Primary, &primary, &registry, &installed, |_| true)
            .await
            .unwrap();
        assert_eq!(proof["sealed"], true);
        assert!(proof.get("primary_tag").is_none());
        let batch = proof["batch"].as_str().unwrap();
        let path = primary
            .batch_root
            .join(format!("verified-primary-{batch}.json"));
        let receipt = fs::read(&path).unwrap();
        let read = || {
            execute(Action::Primary, &primary, &registry, &replay, |_| {
                panic!("sealed batch was rewritten")
            })
        };
        assert!(read().await.unwrap() == proof);
        let mut primary_receipt: Json = serde_json::from_slice(&receipt).unwrap();
        assert!(primary_receipt.get("public_tag").is_none());
        let mut exchanged = public_receipt.clone();
        std::mem::swap(
            &mut exchanged["public_tag"],
            &mut primary_receipt["primary_tag"],
        );
        put(&g_file, &serde_json::to_vec(&exchanged).unwrap());
        put(&path, &serde_json::to_vec(&primary_receipt).unwrap());
        assert!(matches!(read_public().await, Err(Error::Key)));
        assert!(matches!(read().await, Err(Error::Key)));
        put(&g_file, &receipt);
        put(&path, &public_bytes);
        assert!(matches!(read_public().await, Err(Error::Integrity)));
        assert!(matches!(read().await, Err(Error::Integrity)));
        put(&g_file, &public_bytes);
        put(&path, &receipt);
        assert!(read_public().await.unwrap() == g);
        assert!(read().await.unwrap() == proof);
        for file in [&vault, &edge_key] {
            put(file, &[17; 32]);
        }
        // Both paths still agree and contain valid-length keys.
        assert!(primary.load(Action::Primary).unwrap().journal.is_none());
        assert!(matches!(read().await, Err(Error::Key)));
        assert!(fs::read(&path).unwrap() == receipt);
        for file in [&vault, &edge_key] {
            put(file, &[42; 32]);
        }
        assert!(read().await.unwrap() == proof);
        let mut changed: Json = serde_json::from_slice(&receipt).unwrap();
        changed["tables"][0]["elapsed_us"] = json!(u64::MAX);
        put(&path, &serde_json::to_vec(&changed).unwrap());
        assert!(matches!(read().await, Err(Error::Key)));
        assert!(
            changed
                .as_object_mut()
                .unwrap()
                .remove("primary_tag")
                .is_some()
        );
        put(&path, &serde_json::to_vec(&changed).unwrap());
        assert!(matches!(read().await, Err(Error::Integrity)));
        put(&path, &receipt);
        assert!(read().await.unwrap() == proof);
        assert!(contract::source_digest(&primary.paths(Action::Primary)).unwrap() == original);
        assert!(!primary.batch_root.join(".primary-stage").exists());
    })
    .await;
}

#[test]
fn public_and_primary_receipt_keys_cannot_authenticate_each_other() {
    use ring::hmac;
    let dir = Folder::new();
    let [_, public, primary] = fixture(
        &dir.0,
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        (123, 42),
    );
    let (scope, g) = parsed(&public)
        .load(Action::Public)
        .unwrap()
        .receipt_auth
        .unwrap();
    let (other, w) = parsed(&primary)
        .load(Action::Primary)
        .unwrap()
        .receipt_auth
        .unwrap();
    assert_eq!((scope, other), (Action::Public, Action::Primary));
    let body = b"same canonical receipt";
    let tag = hmac::sign(&g, body);
    hmac::verify(&g, body, tag.as_ref()).unwrap();
    assert!(hmac::verify(&w, body, tag.as_ref()).is_err());
    assert!(hmac::verify(&g, body, hmac::sign(&w, body).as_ref()).is_err());
}
