use core_domain::{
    access::{Grant, GrantVerifier, Principal, SignedEnvelope, Verification, WorkspaceContext},
    ports::{Authorize, Call},
};
use core_store::{
    Store, WriteTx,
    postgres::fixture::{Database, call},
};
use core_wire::{
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};
use serde_json::json;

struct Forget;
impl GrantVerifier for Forget {
    async fn verify(&self, req: Verification<'_>, _: &Call) -> core_domain::Result<Grant> {
        let destination = RouteTarget {
            wid: req.envelope.wid,
            target: Target::Workspace,
        };
        Ok(req.grant(
            destination,
            Principal::Job("forget".into()),
            Default::default(),
            1,
            None,
        ))
    }
}
async fn context(db: &Database) -> WorkspaceContext {
    let raw = serde_json::to_vec(&RouteEnvelope {
        version: ROUTE_VERSION,
        wid: db.wid,
        target: Target::Workspace,
        route: "POST /fixture".into(),
        session_id: None,
        session_version: None,
        cut_epoch: 1,
        request_id: uuid::Uuid::new_v4(),
        deadline: i64::MAX,
        nonce: "fixture".into(),
    })
    .expect("envelope");
    Forget
        .check(
            SignedEnvelope {
                raw: &raw,
                signature: b"fixture",
            },
            "POST",
            RouteId("/fixture"),
            &call(),
        )
        .await
        .expect("forget context")
}

// Inspect all ordinary tables of this isolated database, including import
// metadata, without relying on workspace RLS or a fixed set of table names.
pub(crate) async fn assert_absent(db: &Database, marker: &str) {
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT format('%I.%I',n.nspname,c.relname)
        FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid=c.relnamespace
        WHERE c.relkind IN ('r','m') AND n.nspname !~ '^pg_' AND n.nspname<>'information_schema'",
    )
    .fetch_all(&db.admin)
    .await
    .expect("tables");
    assert!(tables.iter().any(|t| t == "app.routine_tool_receipts"));
    for table in tables {
        let present: bool = sqlx::query_scalar(&format!(
            "SELECT EXISTS(SELECT FROM {table} AS t WHERE strpos(to_jsonb(t)::text, $1)>0)"
        ))
        .bind(marker)
        .fetch_one(&db.admin)
        .await
        .expect("scan");
        assert!(!present, "unexpected historical text in {table}");
    }
}

pub(super) async fn verify_forget(db: &Database) {
    const OLD: &str = "forgotten-prompt-8ba27";
    let receipt = "SELECT argument_hash,result_json,created_at FROM app.routine_tool_receipts WHERE wid=$1 AND call_id=$2";
    let list: (String, String, i64) = sqlx::query_as(receipt)
        .bind(db.wid)
        .bind("other-list")
        .fetch_one(&db.admin)
        .await
        .expect("list");
    assert_eq!(list, ("list-digest".into(), "{}".into(), 2));
    let write: (String, String, i64) = sqlx::query_as(receipt)
        .bind(db.wid)
        .bind("call")
        .fetch_one(&db.admin)
        .await
        .expect("save");
    assert!(write.1.contains(OLD));

    db.phase("RUST_ACTIVE").await;
    let ctx = context(db).await;
    let store = db.store().await;
    let f = ctx.claim(&store, &call()).await.expect("claim");
    db.seed(&store,&ctx,&f,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
        INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
        INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status) VALUES(app.current_wid(),'b','personal','local-owner','active');
        INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES(app.current_wid(),'conv','b','local-owner','open');
        INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at)
            SELECT app.current_wid(),t,'b','local-owner','conv','succeeded',1,10,2 FROM (VALUES ('t'),('other')) AS seed(t);
        INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,
            worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at,ended_at)
            SELECT app.current_wid(),'r:'||id,id,'personal','local-owner','conv','b','session',1,'host','model',1,'m','ended',1,2 FROM app.tasks;
        INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,
            provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at)
            SELECT app.current_wid(),id,t,'r:'||t,'personal','local-owner','conv','b','session','entry',id,op,'1','memory',target,'{}','{}',repeat('a',64),'ready',1
            FROM (VALUES ('call','t','routine.save','r'),('other-list','other','routine.list','')) q(id,t,op,target);").await;
    let mut read = store.read(&ctx).await.expect("snapshot");
    let mut query =
        json!({"id":"other-list","tool_name":"routine.list","argument_hash":"list-digest"});
    let current = read.routine_list_tool(&query).await.expect("recomputed");
    assert_eq!(current["routines"][0]["prompt"], "prompt");
    query["argument_hash"] = json!("changed");
    assert!(read.routine_list_tool(&query).await.is_err());
    drop(read);
    let mut tx = store.write(&ctx, &f).await.expect("write");
    tx.redact_routine_receipts(&["t".to_owned()])
        .await
        .expect("forget save");
    tx.commit().await.expect("forgotten");
    let saved: (String, String, i64) = sqlx::query_as(receipt)
        .bind(db.wid)
        .bind("call")
        .fetch_one(&db.admin)
        .await
        .expect("redacted");
    assert_eq!(saved, ("digest".into(), r#"{"forgotten":true}"#.into(), 1));
    assert_absent(db, OLD).await;
}
