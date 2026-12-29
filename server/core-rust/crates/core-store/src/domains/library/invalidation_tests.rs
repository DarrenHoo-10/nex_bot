use super::*;
use crate::postgres::PgStore;
use core_domain::access::WriteFence;

// Exercise the migrated D27 sources and their real statement triggers.
const ATTACH: &str = "
CREATE FUNCTION app.old_source() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN RAISE EXCEPTION 'old row binding survived'; END $$;
CREATE TRIGGER library_source AFTER INSERT OR UPDATE OR DELETE ON app.workspace_memories
    FOR EACH ROW EXECUTE FUNCTION app.old_source();
SELECT control.attach_library_sources();
SELECT control.attach_library_sources();
DROP FUNCTION app.old_source();
ANALYZE;";

async fn seed(db: &Database, store: &PgStore, ctx: &WorkspaceContext, fence: &WriteFence) {
    db.seed(store,ctx,fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
         INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at)
           SELECT app.current_wid(),k,'w','local-owner',k,'test','','workspace','active',1,1,1 FROM unnest(ARRAY['book','dest']) k;").await;
    // Real sources also update D27 postings. Keep fixture loading below
    // the transaction budget, without changing either measured edit size.
    for from in (1..=10000).step_by(100) {
        db.seed(store,ctx,fence,&format!("INSERT INTO app.memory_documents(wid,id,status,scope,bot_id,book_id,title,access_level,summary,version,content_hash,workspace_id,owner_user_id,storage_key,source_json,created_at,updated_at)
           SELECT app.current_wid(),'d'||i,'active','workspace',NULL,'book','title','L1','summary',1,repeat('a',64),'w','local-owner','d'||i,'{{}}',1,1
           FROM generate_series({from},{end})i;
         INSERT INTO app.memory_content SELECT app.current_wid(),'d'||i,repeat('x',256) FROM generate_series({from},{end})i;
         INSERT INTO app.workspace_memories(wid,id,status,title,content,sensitivity,version,content_hash,updated_at,workspace_id,owner_user_id,scope,kind,created_at)
           SELECT app.current_wid(),'n'||i,'active','title',repeat('n',256),'normal',1,repeat('b',64),1,'w','local-owner','workspace','fact',1
           FROM generate_series({from},{end})i;",end=from+99)).await;
        if (from - 1) % 1000 == 0 {
            store.renew(ctx, fence).await.unwrap();
        }
    }
    // Populate source-side matter metadata before the cutover projections:
    // inserting a matter is itself an invalidation in a fully migrated DB.
    for from in (1..=10000).step_by(250) {
        db.seed(store,ctx,fence,&format!(
            "INSERT INTO app.matter_pages SELECT wid,'d'||i,'k','[]','',false,1,'[]','[]',1,'{{}}',1
             FROM app.sync_head,generate_series({from},{end})i;
             INSERT INTO app.library_reading(wid,chapter_id,book_id,saved) SELECT wid,'ch:d'||i,'book',true
             FROM app.sync_head,generate_series({from},{end})i;",end=from+249)).await;
        if (from - 1) % 1000 == 0 {
            store.renew(ctx, fence).await.unwrap();
        }
    }
    for from in (1..=10000).step_by(500) {
        db.seed(store,ctx,fence,&format!(
            "INSERT INTO app.library_drafts(wid,chapter_id,fingerprint,ciphertext,failures,next_at)
               SELECT app.current_wid(),k||i,'f','test',0,0 FROM generate_series({from},{end})i,unnest(ARRAY['d','n']) k;
             INSERT INTO app.library_inputs SELECT app.current_wid(),CASE WHEN k='n' THEN 'note:' ELSE 'document:' END||k||i,k||i
               FROM generate_series({from},{end})i,unnest(ARRAY['d','n']) k;
             INSERT INTO app.matter_vectors SELECT app.current_wid(),k||i,0,'demo',1,decode('0000803f','hex'),'a'
               FROM generate_series({from},{end})i,unnest(ARRAY['d','n']) k;
             INSERT INTO app.document_chunks SELECT app.current_wid(),'d'||i,0,'',1,1,'test','a',1 FROM generate_series({from},{end})i;
             INSERT INTO app.document_chunk_vectors SELECT app.current_wid(),'d'||i,0,0,'demo',1,decode('0000803f','hex'),'a',1 FROM generate_series({from},{end})i;
             INSERT INTO app.library_page_catalog SELECT wid,id,book_id,scope,version,
               jsonb_build_object('chapters',jsonb_build_array(jsonb_build_object('id','ch:'||id))) FROM app.memory_documents
               WHERE id IN (SELECT 'd'||i FROM generate_series({from},{end})i);
             INSERT INTO app.kb_links SELECT app.current_wid(),'d'||i,'target','book','link','ref' FROM generate_series({from},{end})i;
             INSERT INTO app.library_command_receipts SELECT app.current_wid(),lpad('d'||i,64,'0'),repeat('0',64),1 FROM generate_series({from},{end})i;
             INSERT INTO app.library_command_results SELECT app.current_wid(),lpad('d'||i,64,'0'),'payload' FROM generate_series({from},{end})i;
             INSERT INTO app.library_command_refs SELECT app.current_wid(),lpad('d'||i,64,'0'),'book','d'||i FROM generate_series({from},{end})i;",
             end=from+499)).await;
        store.renew(ctx, fence).await.unwrap();
    }
    db.seed(store,ctx,fence,"
         INSERT INTO app.library_command_receipts SELECT wid,lpad(id,64,'0'),repeat('0',64),1 FROM app.kb_books;
         INSERT INTO app.library_command_results SELECT wid,lpad(id,64,'0'),'payload' FROM app.kb_books;
         INSERT INTO app.library_command_refs SELECT wid,lpad(id,64,'0'),id,'' FROM app.kb_books;
         DELETE FROM app.library_work;").await;
    sqlx::raw_sql(ATTACH).execute(&db.admin).await.unwrap();
    let bindings: (i64, i64) = sqlx::query_as(
        "SELECT count(*),count(*) FILTER(WHERE (tgtype&1)=1) FROM pg_trigger
         WHERE tgrelid='app.workspace_memories'::regclass AND tgname LIKE 'library_source%'",
    )
    .fetch_one(&db.admin)
    .await
    .unwrap();
    assert_eq!(bindings, (3, 0));
}

async fn measured(tx: &mut PgWrite, name: &str, statement: &str, n: i64) {
    let sql = format!("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {statement}");
    let plan: Value = sqlx::query_scalar(&sql)
        .fetch_one(tx.connection())
        .await
        .unwrap();
    let triggers = array(&plan[0]["Triggers"])
        .iter()
        .filter(|v| string(&v["Trigger Name"]).starts_with("library_source"))
        .collect::<Vec<_>>();
    assert_eq!(triggers.len(), 1);
    assert_eq!(triggers[0]["Calls"], 1);
    let ms = triggers[0]["Time"].as_f64().unwrap();
    eprintln!(
        "D26 {name} rows={n} trigger_ms={ms} total_ms={} shared_hits={}",
        plan[0]["Execution Time"], plan[0]["Plan"]["Shared Hit Blocks"]
    );
}

async fn verify(tx: &mut PgWrite, op: &str, prefix: &str, n: i64) {
    let note = prefix == "n";
    let retired = matches!(
        op,
        "withdraw" | "note_withdraw" | "forget" | "delete" | "erase" | "content"
    );
    let mut tables = vec![
        ("library_drafts", "chapter_id", 20000, n),
        ("library_inputs", "chapter_id", 20000, n),
        ("matter_vectors", "document_id", 20000, n),
    ];
    let doc_count = if note { 0 } else { n };
    let gone = if retired && op != "withdraw" {
        doc_count
    } else {
        0
    };
    tables.extend([
        ("document_chunks", "document_id", 10000, doc_count),
        ("document_chunk_vectors", "document_id", 10000, doc_count),
        ("library_page_catalog", "document_id", 10000, doc_count),
        ("matter_pages", "document_id", 10000, gone),
        (
            "kb_links",
            "from_document_id",
            10000,
            if retired { doc_count } else { 0 },
        ),
    ]);
    for (table, col, total, removed) in tables {
        let query = format!(
            "SELECT count(*),count(*) FILTER(WHERE {col} IN (
            SELECT $1::text||i FROM generate_series(1,$2::bigint)i)) FROM app.{table}"
        );
        let counts: (i64, i64) = sqlx::query_as(&query)
            .bind(prefix)
            .bind(n)
            .fetch_one(tx.connection())
            .await
            .unwrap();
        let expected = if note && total == 10000 {
            0
        } else {
            n - removed
        };
        assert_eq!(counts, (total - removed, expected), "{op} {table}");
    }
    let (reading, results, refs, receipts, empty): (i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM app.library_reading),
         (SELECT count(*) FROM app.library_command_results),
         (SELECT count(*) FROM app.library_command_refs),
         (SELECT count(*) FROM app.library_command_receipts),
         (SELECT count(*) FROM app.memory_documents WHERE summary='')",
    )
    .fetch_one(tx.connection())
    .await
    .unwrap();
    // Moving a page invalidates both complete book caches, including
    // references to sibling documents.
    let kept = if op == "move" {
        0
    } else {
        10002 - doc_count - i64::from(!note)
    };
    assert_eq!(
        (reading, results, refs, receipts),
        (
            10000 - if retired { doc_count } else { 0 },
            kept,
            kept,
            10002
        ),
        "{op}"
    );
    assert_eq!(
        empty,
        if matches!(op, "withdraw" | "acl" | "content" | "erase") {
            n
        } else {
            0
        },
        "{op}"
    );
    let jobs: (i64, i64) = sqlx::query_as(
        "SELECT count(*),count(*) FILTER(WHERE kind=$1 AND ref IN (
          SELECT $2::text||i FROM generate_series(1,$3::bigint)i)) FROM app.library_work",
    )
    .bind(if note { "note" } else { "document" })
    .bind(prefix)
    .bind(n)
    .fetch_one(tx.connection())
    .await
    .unwrap();
    let expected = if retired { 0 } else { n };
    assert_eq!(jobs, (expected, expected), "{op}");
}

#[tokio::test]
async fn ten_thousand_documents_and_notes_invalidate_by_statement() {
    isolated(|db| async move {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        seed(&db, &store, &ctx, &fence).await;
        for (op, prefix, statement) in [
            (
                "note",
                "n",
                "UPDATE app.workspace_memories SET version=version+1",
            ),
            (
                "note_title",
                "n",
                "UPDATE app.workspace_memories SET title='new'",
            ),
            (
                "note_acl",
                "n",
                "UPDATE app.workspace_memories SET sensitivity='restricted'",
            ),
            (
                "note_withdraw",
                "n",
                "UPDATE app.workspace_memories SET status='deleted'",
            ),
            ("forget", "n", "DELETE FROM app.workspace_memories"),
            (
                "withdraw",
                "d",
                "UPDATE app.memory_documents SET status='deleted'",
            ),
            (
                "acl",
                "d",
                "UPDATE app.memory_documents SET access_level='L3'",
            ),
            (
                "move",
                "d",
                "UPDATE app.memory_documents SET book_id='dest'",
            ),
            ("title", "d", "UPDATE app.memory_documents SET title='new'"),
            ("delete", "d", "DELETE FROM app.memory_documents"),
            ("content", "d", "UPDATE app.memory_content SET content=''"),
            ("erase", "d", "DELETE FROM app.memory_content"),
        ] {
            let key = if matches!(op, "content" | "erase") {
                "document_id"
            } else {
                "id"
            };
            for n in [1, 500] {
                store.renew(&ctx, &fence).await.unwrap();
                let sql = format!(
                    "{statement} WHERE {key} IN (SELECT '{prefix}'||i FROM generate_series(1,{n})i)"
                );
                let mut tx = store.write(&ctx, &fence).await.unwrap();
                tx.lock_workflow().await.unwrap();
                measured(&mut tx, op, &sql, n).await;
                verify(&mut tx, op, prefix, n).await;
                // Roll back so both sizes and every operation see the same projection.
                drop(tx);
            }
        }
    })
    .await;
}

#[tokio::test]
async fn mixed_edits_keep_appends_and_withdraw_both_ends_of_changed_sources() {
    isolated(|db|async move {
        let ctx=context(db.wid).await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        sqlx::raw_sql(ATTACH).execute(&db.admin).await.unwrap();
        db.seed(&store,&ctx,&fence,"
            INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at) VALUES(app.current_wid(),'book','w','local-owner','book','title','','workspace','active',1,1,1);
            INSERT INTO app.memory_documents(wid,id,status,scope,bot_id,book_id,title,access_level,summary,version,content_hash,workspace_id,owner_user_id,storage_key,source_json,created_at,updated_at) SELECT app.current_wid(),k,'active','workspace',NULL,'book','title','L1','prior',1,repeat('a',64),'w','local-owner',k,'{}',1,1
              FROM unnest(ARRAY['append','replace','same']) k;
            INSERT INTO app.memory_content SELECT wid,id,'original' FROM app.memory_documents;
            INSERT INTO app.workspace_memories(wid,id,status,title,content,sensitivity,version,content_hash,updated_at,workspace_id,owner_user_id,scope,kind,created_at) SELECT app.current_wid(),k,'active','note','text','normal',1,repeat('b',64),1,'w','local-owner','workspace','fact',1
              FROM unnest(ARRAY['n1','n2']) k;
            INSERT INTO app.assistant_topic_evidence(wid,topic_id,memory_id,added_at) SELECT app.current_wid(),'one',k,1 FROM unnest(ARRAY['a','b']) k;
            INSERT INTO app.library_drafts(wid,chapter_id,fingerprint,failures,next_at)
              SELECT app.current_wid(),k,'ref',0,0 FROM unnest(ARRAY['document:append','document:replace',
              'document:same','note:n1','note:n2','memory:one','memory:two','memory:other']) k;
            INSERT INTO app.library_inputs SELECT wid,chapter_id,chapter_id FROM app.library_drafts;
            UPDATE app.library_work SET step=4,failures=2,due_at=99;
        ").await;
        db.seed(&store,&ctx,&fence,"
            UPDATE app.memory_content SET content=CASE document_id WHEN 'append' THEN 'original extended'
              WHEN 'replace' THEN 'different' ELSE content END;
            UPDATE app.assistant_topic_evidence SET topic_id=CASE WHEN memory_id='b' THEN 'two' ELSE topic_id END;
            UPDATE app.workspace_memories SET updated_at=2;
            UPDATE app.workspace_memories SET sensitivity='restricted' WHERE id='n2';
            UPDATE app.workspace_memories SET version=version+1 WHERE false;
        ").await;
        let drafts:Vec<String>=sqlx::query_scalar("SELECT chapter_id FROM app.library_drafts ORDER BY chapter_id")
            .fetch_all(&db.admin).await.unwrap();
        assert_eq!(drafts,["document:append","document:same","memory:other","note:n1"]);
        let protected:Vec<String>=sqlx::query_scalar("SELECT id FROM app.memory_documents WHERE summary='prior' ORDER BY id")
            .fetch_all(&db.admin).await.unwrap();
        assert_eq!(protected,["append","same"]);
        let rotated:Vec<String>=sqlx::query_scalar("SELECT ref FROM app.library_work
            WHERE step=0 AND failures=0 AND due_at=0 ORDER BY ref")
            .fetch_all(&db.admin).await.unwrap();
        assert_eq!(rotated,["append","n2","replace"]);
        let unchanged:Vec<String>=sqlx::query_scalar("SELECT ref FROM app.library_work
            WHERE step=4 AND failures=2 AND due_at=99 ORDER BY ref").fetch_all(&db.admin).await.unwrap();
        assert_eq!(unchanged,["n1","same"]);
    }).await;
}

#[tokio::test]
async fn nested_d27_chunk_cleanup_preserves_chapter_keys_for_source_withdrawal() {
    isolated(|db|async move {
        let ctx=context(db.wid).await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        sqlx::raw_sql(ATTACH).execute(&db.admin).await.unwrap();
        // D27's row trigger runs before the outer AFTER STATEMENT trigger.
        sqlx::raw_sql("CREATE FUNCTION app.remove_chunks_fixture() RETURNS trigger LANGUAGE plpgsql AS $$
            BEGIN
              DELETE FROM app.document_chunks WHERE wid=OLD.wid AND document_id=OLD.id;
              RETURN NULL;
            END $$;
            CREATE TRIGGER fixture_memory_gone AFTER DELETE ON app.memory_documents
              FOR EACH ROW EXECUTE FUNCTION app.remove_chunks_fixture();
            CREATE FUNCTION app.remove_batch_fixture() RETURNS trigger LANGUAGE plpgsql AS $$
            BEGIN
              DELETE FROM app.document_chunks WHERE document_id IN (SELECT id FROM withdrawn);
              RETURN NULL;
            END $$;
            CREATE TRIGGER before_library AFTER UPDATE ON app.memory_documents
              REFERENCING OLD TABLE AS withdrawn FOR EACH STATEMENT EXECUTE FUNCTION app.remove_batch_fixture()")
            .execute(&db.admin).await.unwrap();
        db.seed(&store,&ctx,&fence,"
            INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at) VALUES(app.current_wid(),'book','w','local-owner','book','title','','workspace','active',1,1,1);
            INSERT INTO app.memory_documents(wid,id,status,scope,bot_id,book_id,title,access_level,summary,version,content_hash,workspace_id,owner_user_id,storage_key,source_json,created_at,updated_at) SELECT app.current_wid(),k,'active','workspace',NULL,'book','title','L1','prior',1,repeat('a',64),'w','local-owner',k,'{}',1,1
              FROM unnest(ARRAY['keep','one','two','hard','archive']) k;
            INSERT INTO app.document_chunks SELECT wid,id,0,'',1,1,'body','h',1 FROM app.memory_documents;
            INSERT INTO app.library_page_catalog SELECT wid,id,book_id,scope,version,
              jsonb_build_object('chapters',jsonb_build_array(jsonb_build_object('id','prev:'||id))) FROM app.memory_documents;
            INSERT INTO app.library_reading(wid,chapter_id,book_id,saved)
              SELECT wid,'prev:'||id,book_id,true FROM app.memory_documents;
            DELETE FROM app.memory_documents WHERE id='hard';
            UPDATE app.memory_documents SET status='deleted' WHERE id='one';
            UPDATE app.memory_documents SET status='deleted'
              WHERE id IN ('two','archive');
        ").await;
        let counts:(i64,i64,i64,String)=sqlx::query_as(
            "SELECT (SELECT count(*) FROM app.library_page_catalog),
              (SELECT count(*) FROM app.document_chunks),count(*),min(chapter_id) FROM app.library_reading")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(counts,(1,1,1,"prev:keep".into()));
        db.seed(&store,&ctx,&fence,"DELETE FROM app.document_chunks WHERE document_id='keep'").await;
        let left:i64=sqlx::query_scalar("SELECT count(*) FROM app.library_page_catalog")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(left,0);
    }).await;
}

#[tokio::test]
async fn title_before_body_withdrawal_cannot_preserve_an_old_summary() {
    isolated(|db|async move {
        let ctx=context(db.wid).await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        sqlx::raw_sql(ATTACH).execute(&db.admin).await.unwrap();
        db.seed(&store,&ctx,&fence,"
            INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at) VALUES(app.current_wid(),'book','w','local-owner','book','title','','workspace','active',1,1,1);
            INSERT INTO app.memory_documents(wid,id,status,scope,bot_id,book_id,title,access_level,summary,version,content_hash,workspace_id,owner_user_id,storage_key,source_json,created_at,updated_at) SELECT app.current_wid(),k,'active','workspace',NULL,'book','title','L1','prior',1,repeat('a',64),'w','local-owner',k,'{}',1,1
              FROM unnest(ARRAY['erase','change','fresh']) k;
            INSERT INTO app.memory_content SELECT wid,id,'original' FROM app.memory_documents;
            UPDATE app.memory_documents SET title='changed';
            UPDATE app.memory_documents SET summary='new',content_hash=encode(sha256(convert_to('replacement','UTF8')),'hex') WHERE id='fresh';
            UPDATE app.memory_content SET content=CASE WHEN document_id='erase' THEN '' ELSE 'replacement' END;
        ").await;
        let summaries:Vec<String>=sqlx::query_scalar("SELECT summary FROM app.memory_documents ORDER BY id")
            .fetch_all(&db.admin).await.unwrap();
        assert_eq!(summaries,["","","new"]);
    }).await;
}

#[tokio::test]
async fn graph_diff_leaves_unchanged_and_unrelated_edges_untouched() {
    isolated(|db|async move{
        let ctx=context(db.wid).await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"
            INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at)
            SELECT app.current_wid(),k,'w','local-owner',k,'test','','workspace','active',1,1,1 FROM unnest(ARRAY['book','other']) k;
            INSERT INTO app.kb_links SELECT app.current_wid(),'z','x','other','preserved','ref';
        ").await;
        let mut book=Book{id:"book".into(),pages:["a","b","c","d"].into_iter().map(|key| Page{
            id:key.into(),slug:key.into(),title:key.into(),..Default::default()
        }).collect(),..Default::default()};
        book.pages[0].content="[[b|old]] [[c]]".into();
        book.pages[1].content="[[d]]".into();
        let persist=|book:Book|{
            let (store,ctx,fence)=(store.clone(),ctx.clone(),fence.clone());
            async move{
                let mut tx=store.write(&ctx,&fence).await.unwrap();
                tx.library_lock().await.unwrap();
                tx.library_links(&book).await.unwrap();
                tx.commit().await.unwrap();
            }
        };
        persist(book.clone()).await;
        let rows=||sqlx::query_as::<_,(String,String,String)>(
            "SELECT from_document_id||to_document_id,link_text,xmin::text FROM app.kb_links ORDER BY 1"
        ).fetch_all(&db.admin);
        let before=rows().await.unwrap();
        assert_eq!(before.len(),4);
        book.pages[0].content="[[b|new]] [[d]]".into();
        persist(book.clone()).await;
        let after=rows().await.unwrap();
        assert_eq!(after.len(),4);
        assert_eq!(after[0].1,"new");
        assert_eq!(after[1].0,"ad");
        assert_eq!(after[2..],before[2..]);
        persist(book).await;
        assert_eq!(rows().await.unwrap(),after);
    }).await;
}

#[tokio::test]
async fn deleted_matter_keeps_only_a_name_reservation_until_content_erasure() {
    isolated(|db| async move {
        let ctx=context(db.wid).await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
            db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at) VALUES(app.current_wid(),'book','w','local-owner','book','title','','workspace','active',1,1,1);
            INSERT INTO app.memory_documents(wid,id,status,scope,bot_id,book_id,title,access_level,summary,version,content_hash,workspace_id,owner_user_id,storage_key,source_json,created_at,updated_at) SELECT app.current_wid(),k,'active','workspace',NULL,'book',
                CASE k WHEN 'b' THEN '[已遗忘]' ELSE 'title' END,'L1','summary',1,repeat('a',64),'w','local-owner',k,'{}',1,1 FROM unnest(ARRAY['a','b','c']) k;
            INSERT INTO app.memory_content SELECT wid,id,CASE id WHEN 'a' THEN '   ' ELSE 'body' END FROM app.memory_documents WHERE id<>'c';
            INSERT INTO app.matter_pages SELECT wid,id,CASE id WHEN 'a' THEN '' ELSE 'repo' END,'[1]','private',true,1,'[2]','[3]',1,'{ \"edits\":1}',1 FROM app.memory_documents").await;
        sqlx::raw_sql(ATTACH).execute(&db.admin).await.unwrap();
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.library_lock().await.unwrap();
        sqlx::query("UPDATE app.memory_documents SET status='deleted'").execute(tx.connection()).await.unwrap();
        tx.library_forget_pages(&["a","b","c"]).await.unwrap();
        let summaries:i64=sqlx::query_scalar("SELECT count(*) FROM app.memory_documents WHERE summary<>''")
            .fetch_one(tx.connection()).await.unwrap();
        assert_eq!(summaries,0);
        let kept:Vec<(String,String)>=sqlx::query_as("SELECT document_id,project_key FROM app.matter_pages
            WHERE aliases_json='[]' AND open='' AND NOT ongoing AND concluded_at=0 AND turns_json='[]' AND absorbed_json='[]'
            AND auto_version=0 AND edits_json='{}' AND updated_at=0 ORDER BY document_id").fetch_all(tx.connection()).await.unwrap();
        assert_eq!(kept,[("a".into(),String::new()),("b".into(),"repo".into()),("c".into(),"repo".into())]);
        sqlx::query("DELETE FROM app.memory_documents WHERE id='c'").execute(tx.connection()).await.unwrap();
        sqlx::query("UPDATE app.memory_content SET content='' WHERE document_id='a'").execute(tx.connection()).await.unwrap();
        sqlx::query("DELETE FROM app.memory_content WHERE document_id='b'").execute(tx.connection()).await.unwrap();
        tx.commit().await.unwrap();
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM app.matter_pages").fetch_one(&db.admin).await.unwrap();
        assert_eq!(count,0);
    }).await
}

#[tokio::test]
async fn forget_topic_and_memory_and_invalidate_both_catalog_books() {
    isolated(|db| async move {
        let ctx=context(db.wid).await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active'); INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'bot','local-owner','active');
            INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,status,created_at,updated_at)
              SELECT app.current_wid(),k,'bot',CASE WHEN k='t' THEN 'topic' ELSE 'fact' END,k,'text','[]','active',1,1 FROM unnest(ARRAY['a','b','t']) k;
            INSERT INTO app.assistant_topics(wid,topic_id,bot_id,summary) VALUES(app.current_wid(),'t','bot','summary');
            INSERT INTO app.library_reading(wid,chapter_id,book_id,saved,source_ref) VALUES
             (app.current_wid(),'memory:a','memory',true,NULL),(app.current_wid(),'saved','memory',true,'memory:b'),
             (app.current_wid(),'topic','memory',true,'memory:t'),(app.current_wid(),'live','memory',true,'memory:c');
            DELETE FROM app.assistant_topics;
            DELETE FROM app.assistant_memories WHERE id='a';
            UPDATE app.assistant_memories SET status='deleted',content='';
            INSERT INTO app.library_page_catalog VALUES(app.current_wid(),'p','a','workspace',1,'{}');
            INSERT INTO app.library_command_receipts SELECT app.current_wid(),repeat(k,64),repeat('0',64),1 FROM unnest(ARRAY['a','b','c']) k;
            INSERT INTO app.library_command_results SELECT wid,receipt,'data' FROM app.library_command_receipts;
            INSERT INTO app.library_command_refs SELECT wid,receipt,left(receipt,1),'' FROM app.library_command_receipts;
            UPDATE app.library_page_catalog SET book_id='b'").await;
        let rows:Vec<String>=sqlx::query_scalar("SELECT chapter_id FROM app.library_reading").fetch_all(&db.admin).await.unwrap();
        assert_eq!(rows,["live"]);
        let books:Vec<String>=sqlx::query_scalar("SELECT left(receipt,1) FROM app.library_command_results").fetch_all(&db.admin).await.unwrap();
        assert_eq!(books,["c"]);
    }).await;
}
