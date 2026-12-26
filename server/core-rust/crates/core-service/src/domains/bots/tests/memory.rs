//! D27 supplies the real tables on the combined tree. On the D06 branch
//! install just the columns read by this cross-domain contract.
use super::*;

pub(super) async fn install(db: &Database) {
    let present: bool =
        sqlx::query_scalar("SELECT to_regclass('app.memory_documents') IS NOT NULL")
            .fetch_one(&db.admin)
            .await
            .unwrap();
    if present {
        return;
    }
    sqlx::raw_sql("
        CREATE TABLE app.memory_documents(
          wid uuid, id text, workspace_id text NOT NULL, owner_user_id text NOT NULL,
          scope text NOT NULL, bot_id text, title text NOT NULL, storage_key text NOT NULL,
          content_hash text NOT NULL CHECK(length(content_hash)=64), source_json text NOT NULL CHECK(source_json IS JSON),
          status text NOT NULL, created_at bigint, updated_at bigint, version bigint DEFAULT 1,
          book_id text, page_slug text, page_order bigint DEFAULT 0, summary text, access_level text DEFAULT 'L3',
          PRIMARY KEY(wid,id));
        CREATE TABLE app.memory_write_receipts(
          wid uuid,tool_call_id text,workspace_id text,owner_user_id text,bot_id text,target_kind text DEFAULT 'memory',
          memory_document_id text NOT NULL,expected_version bigint,committed_version bigint,
          content_hash text,storage_key text,result_hash text,committed_at bigint,
          PRIMARY KEY(wid,tool_call_id),FOREIGN KEY(wid,memory_document_id)
          REFERENCES app.memory_documents(wid,id) DEFERRABLE INITIALLY DEFERRED);
        CREATE TABLE app.memory_content(wid uuid,document_id text,content text,PRIMARY KEY(wid,document_id));
        CREATE TABLE app.memory_document_versions(wid uuid,document_id text,version bigint,content text,title text,content_hash text);
        CREATE TABLE app.memory_posting(wid uuid,kind text,gram text,ref text,tf int,PRIMARY KEY(wid,kind,gram,ref));
        CREATE TABLE app.memory_vectors(wid uuid,kind text,ref_id text,model text,dims bigint,vector bytea,content_hash text,updated_at bigint);
        SELECT control.protect(('app.'||t)::regclass),control.guard(('app.'||t)::regclass)
          FROM unnest(ARRAY['memory_documents','memory_write_receipts','memory_content',
              'memory_document_versions','memory_posting','memory_vectors']) t;
        SELECT control.register_bot_table('app.memory_documents','清理','D27 fixture');
        SELECT control.register_bot_table('app.memory_write_receipts','保留','D27 fixture');")
        .execute(&db.admin).await.unwrap();
    let runtime: String = sqlx::query_scalar("SELECT current_user::text")
        .fetch_one(&db.runtime)
        .await
        .unwrap();
    sqlx::query("SELECT control.provision($1,$2::name,'runtime')")
        .bind(db.wid)
        .bind(runtime)
        .execute(&db.admin)
        .await
        .unwrap();
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations");
    use core_store::postgres::{Migration, migrate};
    migrate(&db.admin, Migration::Apply(&dir)).await.unwrap();
}

pub(super) fn seed(bot: &str) -> String {
    format!("
        INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,bot_id,title,storage_key,content_hash,
            source_json,status,created_at,updated_at,summary,page_slug)
        VALUES(app.current_wid(),'anchor-doc','personal','local-owner','bot','{bot}','sensitive title','private-key',
            repeat('a',64),'{{\"source\":\"sensitive origin\"}}','active',1,1,'sensitive summary','private-slug');
        INSERT INTO app.memory_write_receipts(wid,tool_call_id,workspace_id,owner_user_id,bot_id,memory_document_id,
            expected_version,committed_version,content_hash,storage_key,result_hash,committed_at)
        VALUES(app.current_wid(),'tool','personal','local-owner','{bot}','anchor-doc',0,1,repeat('a',64),'opaque',repeat('b',64),1);
        INSERT INTO app.memory_content VALUES(app.current_wid(),'anchor-doc','sensitive body');
        INSERT INTO app.memory_document_versions(wid,document_id,version,content,title,content_hash)
          VALUES(app.current_wid(),'anchor-doc',1,'sensitive history','sensitive old title',repeat('a',64));
        INSERT INTO app.memory_posting(wid,kind,gram,ref,tf) VALUES(app.current_wid(),'document','se','anchor-doc',1) ON CONFLICT DO NOTHING;
        INSERT INTO app.memory_vectors(wid,kind,ref_id,model,dims,vector,content_hash,updated_at)
          VALUES(app.current_wid(),'document','anchor-doc','test',1,decode('00000000','hex'),repeat('a',64),1);")
}

// Check both sides of retirement through the runtime role. An empty
// projection before cleanup would otherwise give a false positive.
pub(super) async fn assert_visible(db: &Database, visible: bool) {
    let mut tx = db.runtime.begin().await.unwrap();
    sqlx::query("SELECT set_config('app.wid',$1,true)")
        .bind(db.wid.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let (listed, indexed, vector, exported): (bool,bool,bool,bool) = sqlx::query_as(
        "SELECT EXISTS(SELECT FROM app.memory_documents WHERE id='anchor-doc' AND status='active'),
           EXISTS(SELECT FROM app.memory_posting WHERE ref='anchor-doc' AND kind IN ('document','body','summary')),
           EXISTS(SELECT FROM app.memory_vectors WHERE ref_id='anchor-doc' AND kind='document'),
           EXISTS(SELECT FROM app.memory_documents d JOIN app.memory_content c ON (c.wid,c.document_id)=(d.wid,d.id)
             WHERE d.id='anchor-doc' AND d.status='active')")
        .fetch_one(&mut *tx).await.unwrap();
    assert_eq!([listed, indexed, vector, exported], [visible; 4]);
    if !visible {
        // Inspect the physical row independently of every read filter.
        // Any new column must first be classified as metadata or erased.
        let remaining: Value = sqlx::query_scalar(
            "SELECT to_jsonb(d) - ARRAY['wid','id','workspace_id','owner_user_id','bot_id','version',
                 'created_at','updated_at','legacy_seq']
             FROM app.memory_write_receipts r JOIN app.memory_documents d
               ON (d.wid,d.id)=(r.wid,r.memory_document_id)
             WHERE r.tool_call_id='tool' AND r.committed_version=1 AND d.id='anchor-doc'
               AND NOT EXISTS(SELECT FROM app.memory_content c WHERE (c.wid,c.document_id)=(d.wid,d.id))
               AND NOT EXISTS(SELECT FROM app.memory_document_versions v WHERE (v.wid,v.document_id)=(d.wid,d.id))")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(
            remaining,
            json!({"scope":"bot","status":"deleted","title":"","summary":"","storage_key":"",
            "content_hash":"0".repeat(64),"source_json":"{}","book_id":null,"page_slug":null,
            "page_order":0,"access_level":"L3"})
        );
    }
}
