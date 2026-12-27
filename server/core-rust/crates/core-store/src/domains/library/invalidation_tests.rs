use super::*;
use crate::postgres::PgStore;
use core_domain::access::WriteFence;

// D27 owns the source tables and their row triggers. Use its actual
// schema, including book membership, posting lists and privacy checks.
const BOOK: &str = "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
    INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at)
    SELECT app.current_wid(),k,'personal','local-owner',k,'test','','workspace','active',1,1,1 FROM unnest(ARRAY['book','dest']) k;";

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
    db.seed(store, ctx, fence, BOOK).await;
    // Bound the seed transactions, not the measured update or the source set.
    for from in (1..=10000).step_by(50) {
        if (from - 1) % 250 == 0 {
            store.renew(ctx, fence).await.unwrap();
        }
        db.seed(store,ctx,fence,&format!(
            "INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,title,storage_key,content_hash,
                source_json,status,created_at,updated_at,version,book_id,summary,access_level)
             SELECT app.current_wid(),'d'||i,'personal','local-owner','workspace','title','d'||i,repeat('a',64),
                '{{}}','active',1,1,1,'book','summary','L1' FROM generate_series({from},{end})i;
             INSERT INTO app.memory_content SELECT app.current_wid(),'d'||i,repeat('x',256) FROM generate_series({from},{end})i;
             INSERT INTO app.workspace_memories(wid,id,workspace_id,owner_user_id,scope,kind,title,content,content_hash,created_at,updated_at)
             SELECT app.current_wid(),'n'||i,'personal','local-owner','workspace','fact','title',repeat('n',256),repeat('b',64),1,1
             FROM generate_series({from},{end})i;", end=from+49)).await;
    }
    // The reference projection represents a fully processed import. Keep
    // the production bindings enabled and settle only the seed work.
    db.seed(
        store,
        ctx,
        fence,
        "DELETE FROM app.library_work WHERE kind IN ('note','document')",
    )
    .await;
    for sql in [
        "INSERT INTO app.library_drafts(wid,chapter_id,fingerprint,ciphertext,failures,next_at)
           SELECT app.current_wid(),k||i,'f','test',0,0 FROM generate_series(1,10000)i,unnest(ARRAY['d','n']) k;
         INSERT INTO app.library_inputs SELECT wid,CASE WHEN chapter_id LIKE 'n%' THEN 'note:' ELSE 'document:' END||chapter_id,chapter_id FROM app.library_drafts;
         INSERT INTO app.matter_vectors SELECT wid,chapter_id,0,'demo',1,decode('0000803f','hex'),'a' FROM app.library_drafts;",
        "INSERT INTO app.document_chunks SELECT wid,id,0,'',1,1,'test','a',1 FROM app.memory_documents;
         INSERT INTO app.document_chunk_vectors SELECT wid,id,0,0,'demo',1,decode('0000803f','hex'),'a',1 FROM app.memory_documents;
         INSERT INTO app.library_page_catalog SELECT wid,id,book_id,scope,version,
           jsonb_build_object('chapters',jsonb_build_array(jsonb_build_object('id','ch:'||id))) FROM app.memory_documents;
         INSERT INTO app.kb_links SELECT wid,id,'target',book_id,'link','ref' FROM app.memory_documents;",
        "INSERT INTO app.library_command_receipts SELECT wid,lpad(id,64,'0'),repeat('0',64),1 FROM app.memory_documents;
         INSERT INTO app.library_command_results SELECT wid,receipt,'payload' FROM app.library_command_receipts;
         INSERT INTO app.library_command_refs SELECT wid,lpad(id,64,'0'),book_id,id FROM app.memory_documents;
         INSERT INTO app.library_command_receipts SELECT wid,lpad(id,64,'0'),repeat('0',64),1 FROM app.kb_books;
         INSERT INTO app.library_command_results SELECT wid,lpad(id,64,'0'),'payload' FROM app.kb_books;
         INSERT INTO app.library_command_refs SELECT wid,lpad(id,64,'0'),id,'' FROM app.kb_books;",
    ] {
        store.renew(ctx, fence).await.unwrap();
        db.seed(store,ctx,fence,sql).await;
    }
    // The state triggers on these tables also run in the fixture.
    for from in (1..=10000).step_by(1000) {
        db.seed(store,ctx,fence,&format!(
            "INSERT INTO app.matter_pages SELECT wid,'d'||i,'k','[]','',false,1,'[]','[]',1,'{{}}',1
             FROM app.sync_head,generate_series({from},{end})i;
             INSERT INTO app.library_reading(wid,chapter_id,book_id,saved) SELECT wid,'ch:d'||i,'book',true
             FROM app.sync_head,generate_series({from},{end})i;",end=from+999)).await;
    }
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
        "withdraw" | "note_withdraw" | "forget" | "delete" | "erase"
    );
    let mut tables = vec![
        ("library_drafts", "chapter_id", 20000, n),
        ("library_inputs", "chapter_id", 20000, n),
        ("matter_vectors", "document_id", 20000, n),
    ];
    let doc_count = if note { 0 } else { n };
    let gone = if retired { doc_count } else { 0 };
    tables.extend([
        ("document_chunks", "document_id", 10000, doc_count),
        ("document_chunk_vectors", "document_id", 10000, doc_count),
        ("library_page_catalog", "document_id", 10000, doc_count),
        ("matter_pages", "document_id", 10000, gone),
        ("kb_links", "from_document_id", 10000, gone),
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
        (10000 - gone, kept, kept, 10002),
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
                let sql = format!(
                    "{statement} WHERE {key} IN (SELECT '{prefix}'||i FROM generate_series(1,{n})i)"
                );
                store.renew(&ctx, &fence).await.unwrap();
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
        db.seed(&store,&ctx,&fence,BOOK).await;
        sqlx::raw_sql(ATTACH).execute(&db.admin).await.unwrap();
        db.seed(&store,&ctx,&fence,"
            INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,title,storage_key,content_hash,
              source_json,status,created_at,updated_at,version,book_id,summary,access_level)
              SELECT app.current_wid(),k,'personal','local-owner','workspace','title',k,repeat('a',64),
              '{}','active',1,1,1,'book','prior','L1'
              FROM unnest(ARRAY['append','replace','same']) k;
            INSERT INTO app.memory_content SELECT wid,id,'original' FROM app.memory_documents;
            INSERT INTO app.workspace_memories(wid,id,workspace_id,owner_user_id,scope,kind,title,content,content_hash,created_at,updated_at)
              SELECT app.current_wid(),k,'personal','local-owner','workspace','fact','note','text',repeat('b',64),1,1
              FROM unnest(ARRAY['n1','n2']) k;
            INSERT INTO app.assistant_topic_evidence(wid,topic_id,memory_id,added_at) SELECT app.current_wid(),'one',k,1 FROM unnest(ARRAY['a','b']) k;
            INSERT INTO app.library_drafts(wid,chapter_id,fingerprint,failures,next_at)
              SELECT app.current_wid(),k,'ref',0,0 FROM unnest(ARRAY['document:append','document:replace',
              'document:same','note:n1','note:n2','memory:one','memory:two','memory:other']) k;
            INSERT INTO app.library_inputs SELECT wid,chapter_id,chapter_id FROM app.library_drafts;
            UPDATE app.library_work SET step=4,failures=2,due_at=99,embedding=jsonb_build_object('key',ref);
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
            WHERE embedding IS NULL AND step=0 AND failures=0 AND due_at=0 ORDER BY ref")
            .fetch_all(&db.admin).await.unwrap();
        assert_eq!(rotated,["append","n2","replace"]);
        let unchanged:Vec<String>=sqlx::query_scalar("SELECT ref FROM app.library_work
            WHERE embedding->>'key'=ref AND step=4 ORDER BY ref").fetch_all(&db.admin).await.unwrap();
        assert_eq!(unchanged,["n1","same"]);
    }).await;
}

#[tokio::test]
async fn nested_d27_chunk_cleanup_preserves_chapter_keys_for_source_withdrawal() {
    isolated(|db|async move {
        let ctx=context(db.wid).await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BOOK).await;
        sqlx::raw_sql(ATTACH).execute(&db.admin).await.unwrap();
        // The actual D27 memory_gone row trigger deletes chunks before
        // the outer D26 statement trigger processes the chapter references.
        db.seed(&store,&ctx,&fence,"
            INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,title,storage_key,content_hash,
              source_json,status,created_at,updated_at,version,book_id,summary,access_level)
              SELECT app.current_wid(),k,'personal','local-owner','workspace','title',k,repeat('a',64),
              '{}','active',1,1,1,'book','prior','L1'
              FROM unnest(ARRAY['keep','one','two','hard','recoverable']) k;
            INSERT INTO app.memory_content VALUES(app.current_wid(),'recoverable','original body');
            INSERT INTO app.document_chunks SELECT wid,id,0,'',1,1,'body','h',1 FROM app.memory_documents;
            INSERT INTO app.library_page_catalog SELECT wid,id,book_id,scope,version,
              jsonb_build_object('chapters',jsonb_build_array(jsonb_build_object('id','prev:'||id))) FROM app.memory_documents;
            INSERT INTO app.library_reading(wid,chapter_id,book_id,saved)
              SELECT wid,'prev:'||id,book_id,true FROM app.memory_documents;
            DELETE FROM app.memory_documents WHERE id='hard';
            UPDATE app.memory_documents SET status='deleted' WHERE id='one';
            UPDATE app.memory_documents SET status='deleted' WHERE id IN ('two','recoverable');
        ").await;
        let counts:(i64,i64,i64,String)=sqlx::query_as(
            "SELECT (SELECT count(*) FROM app.library_page_catalog),
              (SELECT count(*) FROM app.document_chunks),count(*),min(chapter_id) FROM app.library_reading")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(counts,(1,1,1,"prev:keep".into()));
        // D27 has only active/deleted. Recovery depends on the retained body.
        let original:String=sqlx::query_scalar("SELECT content FROM app.memory_content WHERE document_id='recoverable'")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(original,"original body");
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
        db.seed(&store,&ctx,&fence,BOOK).await;
        sqlx::raw_sql(ATTACH).execute(&db.admin).await.unwrap();
        db.seed(&store,&ctx,&fence,"
            INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,title,storage_key,content_hash,
              source_json,status,created_at,updated_at,version,book_id,summary,access_level)
              SELECT app.current_wid(),k,'personal','local-owner','workspace','title',k,repeat('a',64),
              '{}','active',1,1,1,'book','prior','L1'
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
