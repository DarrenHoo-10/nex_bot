//! Broker boundary with real authorization, savepoints, claims and receipts.
use super::*;
use core_store::domains::runtime::bridge::Workspace;

async fn fixture(db: &Database) -> (Driver, Workspace) {
    // policy_json from fixtures/D06/import.sql (no inheritDefaults key).
    let seed = format!(
        r#"{}
    INSERT INTO app.bot_policies VALUES(app.current_wid(),'b','personal','local-owner','{{"tools":[]}}','allow_scoped',2);
    INSERT INTO app.memberships VALUES(app.current_wid(),'personal','local-owner','active');
    INSERT INTO app.user_sessions(wid,id,workspace_id,user_id,protocol,expires_at,version)
       VALUES(app.current_wid(),'session','personal','local-owner','native-v1',9999999999999,1);
    INSERT INTO app.client_sessions(wid,session_id,name) VALUES(app.current_wid(),'session','test');
    UPDATE app.tasks SET authorized_session_id='session' WHERE id='t';
    INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version)
      VALUES(app.current_wid(),'d','personal','local-owner','test','linux','1','bound','[]',1,1);
    INSERT INTO app.device_local_grants(wid,device_id,local_grant_id,workspace_id,owner_user_id,policy_version,scope_json,status,reported_at)
      VALUES(app.current_wid(),'d','shared','personal','local-owner',7,'{{}}','active',1);
    "#,
        FIXTURE.replace("'fixture'", "'local-owner'")
    );
    let mut d = seeded_driver(db, &seed).await;
    let (ctx, ports) = crate::compose::tools::fixture_workspace(d.store.clone(), db.wid).await;
    d.ctx = ctx;
    (d, ports)
}

async fn approve(db: &Database, d: &Driver, ports: &Workspace, args: Value) {
    let (run, intent) = proposal_args(d, args).await;
    let mut tx = d.tx().await;
    assert!(matches!(
        tx.propose(&run, &intent, ports).await.unwrap(),
        Reply::Pending(PendingState::Approval)
    ));
    tx.commit().await.unwrap();
    db.seed(&d.store,&d.ctx,&d.fence,"UPDATE app.approvals SET status='approved',decided_at=1,decided_by_session_id='session' WHERE tool_call_id='call'").await;
    let mut tx = d.tx().await;
    tx.lock_workflow().await.unwrap();
    let op = tx.operation("call").await.unwrap();
    tx.decide_tool("call", &op.hash, op.version, true)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}
async fn claim(d: &Driver) -> (PgWrite, core_store::postgres::Attempt) {
    let mut tx = d.tx().await;
    tx.lock_workflow().await.unwrap();
    let a = tx.claim_due(TOOLS, 1).await.unwrap().pop().unwrap();
    (tx, a)
}

#[tokio::test]
async fn remembered_device_rule_rechecks_the_pinned_resource_version() {
    for change in [
        None,
        Some("UPDATE app.device_local_grants SET policy_version=8"),
        Some("UPDATE app.device_local_grants SET status='revoked'"),
        Some("DELETE FROM app.agent_approval_rules"),
    ] {
        isolated(|db| async move {
            let (d, ports) = fixture(&db).await;
            db.seed(&d.store, &d.ctx, &d.fence,
                "INSERT INTO app.agent_approval_rules VALUES(app.current_wid(),'rule','b','device.exec','d','',2,7,1)"
            ).await;
            let (run, intent) = proposal(&d, "device.exec").await;
            let mut tx = d.tx().await;
            assert!(matches!(
                tx.propose(&run, &intent, &ports).await.unwrap(),
                Reply::Pending(PendingState::Executing)
            ));
            tx.commit().await.unwrap();
            if let Some(sql) = change {
                db.seed(&d.store, &d.ctx, &d.fence, sql).await;
            }
            let (mut tx, attempt) = claim(&d).await;
            let send = tx.begin_effect(&attempt, &ports).await.unwrap();
            tx.commit().await.unwrap();
            assert_eq!(send.is_some(), change.is_none());
            let status: String = sqlx::query_scalar("SELECT status FROM app.tool_calls WHERE id='call'")
                .fetch_one(&db.admin).await.unwrap();
            assert_eq!(status, if change.is_none() { "executing" } else { "rejected" });
        }).await;
    }
}

#[tokio::test]
async fn approved_attempt_binds_device_retries_only_proven_reads_and_consumes_failed_local() {
    for args in [
        json!({"action":"device.exec","deviceId":"d","command":"fixture"}),
        json!({"action":"web.fetch","url":"https://example.org/","method":"GET"}),
        json!({"action":"skill.delete","skillId":"absent","expectedVersion":1}),
    ] {
        isolated(|db| async move {
            let (d,ports)=fixture(&db).await;
            let action=args["action"].as_str().unwrap().to_owned();
            approve(&db,&d,&ports,args).await;
            let (mut tx,attempt)=claim(&d).await;
            let op=tx.begin_effect(&attempt,&ports).await.unwrap();
            tx.commit().await.unwrap();
            let (status,key,call):(String,Option<String>,String)=sqlx::query_as(
                "SELECT a.status,a.effect_key,c.status FROM app.approvals a JOIN app.tool_calls c ON c.id=a.tool_call_id").fetch_one(&db.admin).await.unwrap();
            assert_eq!(status,"consumed");
            if action=="skill.delete" {
                assert!(op.is_none());
                assert_eq!(call,"failed");
                return;
            }
            assert_eq!(key.as_deref(),Some(attempt.key.as_str()));
            let mut tx=d.tx().await;
            tx.settle_tool_effect(&attempt,&op.unwrap(),Dispatch::NotExecuted,&ports).await.unwrap();
            tx.commit().await.unwrap();
            if action=="web.fetch" {
                db.seed(&d.store,&d.ctx,&d.fence,"UPDATE app.outbox SET due_at=clock_timestamp() WHERE kind='runtime.tool'").await;
                let (mut tx,again)=claim(&d).await;
                assert_eq!(attempt.key.as_str(),again.key.as_str());
                assert!(tx.begin_effect(&again,&ports).await.unwrap().is_some());
                tx.commit().await.unwrap();
            }
        }).await;
    }
}

#[tokio::test]
async fn imported_policy_preserves_actions_and_rechecks_phone_client() {
    isolated(|db| async move {
        let (d, ports) = fixture(&db).await;
        let (run, intent) = proposal_args(&d, json!({"action":"tool.search"})).await;
        for live in [true, false] {
            if !live {
                db.seed(
                    &d.store,
                    &d.ctx,
                    &d.fence,
                    "DELETE FROM app.client_sessions",
                )
                .await;
            }
            let mut tx = d.tx().await;
            let grants = ports
                .authorize(&mut tx, &run, &intent)
                .await
                .unwrap()
                .grants;
            for name in ["tool.search", "ask.connect", "plan.propose", "todo.save"] {
                assert!(grants.permits(name).unwrap(), "{name}");
            }
            assert_eq!(grants.permits("device.phone").unwrap(), live);
        }
    })
    .await;
}

#[tokio::test]
async fn invalid_prepared_header_fails_once_before_network_io() {
    isolated(|db|async move{
        let (d,ports)=fixture(&db).await;
        let mut tx=d.tx().await;
        let field=json!({"key":"lines","label":"Text","type":"multiline"});
        let body=json!({"scene":"test","form":{"fields":[field]},"values":{"lines":"line\r\nbreak"}});
        let item=tx.vault_create(&ports.vault,&body,"user",&core_store::domains::vault::Audit::app("user",None)).await.unwrap();
        tx.commit().await.unwrap();
        let header=format!("{{{{secret:{}.lines}}}}",item["id"].as_str().unwrap());
        approve(&db,&d,&ports,json!({"action":"web.fetch","url":"https://example.org/","headers":{"X-Test":header}})).await;
        let (mut tx,a)=claim(&d).await;
        let op=tx.begin_effect(&a,&ports).await.unwrap().unwrap();
        assert!(prepare_outbound(&mut tx,&a,&op,&ports).await.unwrap().is_none());
        tx.commit().await.unwrap();
        let terminal:bool=sqlx::query_scalar("SELECT c.status='failed' AND o.attempts=1 AND o.state NOT IN ('claimed','ready','sending') FROM app.tool_calls c JOIN app.outbox o ON o.effect_key=c.effect_key").fetch_one(&db.admin).await.unwrap();
        assert!(terminal);
    }).await;
}
