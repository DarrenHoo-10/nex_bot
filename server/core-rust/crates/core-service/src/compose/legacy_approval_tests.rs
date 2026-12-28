//! SQLite source shape from cac6ae04 runtime.ts. The production cut
//! command and its independent source authentication live in core-admin.
use super::tools;
use crate::{domains, http};
use crate::{domains::todos::tests::Auth, http::Config};
use axum::{body::Body, http::Request};
use core_domain::{
    domains::runtime::TOOLS,
    legacy_digest::{canonical, hash},
};
use core_store::{
    Store, WriteTx,
    domains::approvals::frozen as legacy,
    postgres::fixture::{Database, call, isolated},
};
use serde_json::{Value, json};
use sqlx::Executor;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

fn frozen(which: &str) -> (String, String, String, String) {
    let args = json!({"action":"device.exec","deviceId":"dev","command":"pwd"});
    let env = canonical(
        &json!({"version":1,"callId":"call","taskId":"task","botId":"b","capability":"device.exec","targetId":"dev","arguments":args}),
    );
    let snap = match which {
        "secret" => r#"{"policyVersion":1,"localPolicyVersion":3,"secretOriginMismatch":true}"#,
        "duplicate" => r#"{"policyVersion":1,"localPolicyVersion":4,"local\u0050olicyVersion":3}"#,
        _ => r#"{"policyVersion":1,"localPolicyVersion":3}"#,
    };
    (canonical(&args), env.clone(), hash(&env), snap.to_owned())
}

async fn load(db: &Database, case: &str) -> (String, uuid::Uuid) {
    let (args, env, digest, snap) = frozen(case);
    db.phase("IMPORTING").await;
    let mut tx = db.import.begin().await.unwrap();
    sqlx::query("SELECT set_config('app.wid',$1,true)")
        .bind(db.wid.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let batch: uuid::Uuid =
        sqlx::query_scalar("SELECT control.start_batch(decode(repeat('aa',32),'hex'),$1)")
            .bind(format!("fixture:{}", legacy::VERSION))
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    sqlx::query("SELECT control.bind_batch($1)")
        .bind(batch)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.execute(include_str!("../../../../fixtures/D09/legacy-primary.sql"))
        .await
        .unwrap();
    sqlx::query("INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,
        assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,
        argument_hash,status,authorization_snapshot_json,created_at,legacy_seq,interrupted)
        VALUES(app.current_wid(),'call','task','run','personal','local-owner','conv','b','session','entry','p','device.exec','1',
            'device','dev',$1,$2,$3,'awaiting_approval',$4,2,1,$5)").bind(&args).bind(&env).bind(&digest).bind(&snap).bind(case=="unknown").execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO app.approvals(wid,id,tool_call_id,workspace_id,owner_user_id,argument_hash,bot_policy_version,status,created_at,expires_at,legacy_seq)
        VALUES(app.current_wid(),'card','call','personal','local-owner',$1,1,'pending',2,9007199254740991,1)")
        .bind(&digest).execute(&mut *tx).await.unwrap();
    if case == "unproved_channel" {
        tx.execute("INSERT INTO app.agent_topics(wid,conversation_id,bot_id,audience,source_context,created_at)
         VALUES(app.current_wid(),'conv','b','private','{\"channel\":\"feishu\"}',1)").await.unwrap();
    }
    if case != "unproved" {
        // The real SQLite -> import page adapter is exercised in core-admin.
        // Use the same frozen facts in the W consumer tests.
        let query = format!(
            "WITH cards AS (SELECT * FROM app.approvals WHERE wid=app.current_wid() AND id='card') {}",
            legacy::FACTS_SQL
        );
        let (row, fp): (Value, Vec<u8>) = sqlx::query_as(&query).fetch_one(&mut *tx).await.unwrap();
        let decision = legacy::disposition(&row).unwrap();
        assert_eq!(
            decision,
            if case == "unknown" {
                "reconcile"
            } else if matches!(case, "unproved_channel" | "secret" | "duplicate") {
                "reissue"
            } else {
                "resume"
            }
        );
        sqlx::query("INSERT INTO app.legacy_approval_proof(wid,batch_id,cut_id,cut_epoch,approval_id,tool_call_id,task_id,fingerprint,disposition,mode_version)
            VALUES(app.current_wid(),$1,$2,1,'card','call','task',$3,$4,0)")
            .bind(batch).bind(db.cut).bind(fp).bind(decision).execute(&mut *tx).await.unwrap();
    }
    tx.commit().await.unwrap();
    let mut seal = db.import.begin().await.unwrap();
    sqlx::query("SELECT set_config('app.wid',$1,true)")
        .bind(db.wid.to_string())
        .execute(&mut *seal)
        .await
        .unwrap();
    sqlx::query("SELECT control.bind_batch($1)")
        .bind(batch)
        .execute(&mut *seal)
        .await
        .unwrap();
    sqlx::query("SELECT control.finish_batch($1)")
        .bind(batch)
        .execute(&mut *seal)
        .await
        .unwrap();
    seal.commit().await.unwrap();
    db.phase("RUST_ACTIVE").await;
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT authorization_snapshot_json FROM app.tool_calls WHERE wid=$1 AND id='call'"
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap(),
        snap
    );
    (digest, batch)
}

async fn decide(router: &axum::Router, body: &Value) -> u16 {
    let req = Request::post("/api/approvals")
        .header("authorization", "owner")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    router.clone().oneshot(req).await.unwrap().status().as_u16()
}

async fn proof_is_live(db: &Database, boot: uuid::Uuid, epoch: u64) {
    let mut raw = db.runtime.begin().await.unwrap();
    sqlx::query("SELECT set_config('app.wid',$1,true)")
        .bind(db.wid.to_string())
        .execute(&mut *raw)
        .await
        .unwrap();
    sqlx::query("SELECT control.bind_writer($1,1,$2,$3)")
        .bind(db.cut)
        .bind(boot)
        .bind(epoch as i64)
        .execute(&mut *raw)
        .await
        .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM app.legacy_approval_proof")
            .fetch_one(&mut *raw)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        sqlx::query("DELETE FROM app.legacy_approval_proof WHERE approval_id='card'")
            .execute(&mut *raw)
            .await
            .unwrap()
            .rows_affected(),
        0
    );
    let err = sqlx::query("UPDATE app.legacy_approval_proof SET disposition='reissue'")
        .execute(&mut *raw)
        .await
        .unwrap_err();
    assert_eq!(
        err.as_database_error().and_then(|e| e.code()).as_deref(),
        Some("42501")
    );
    raw.rollback().await.unwrap();
}

async fn run_case(db: Database, case: &str) {
    let (digest, batch) = load(&db, case).await;
    let store = db.fresh_store().await;
    let (ctx, ws) = tools::fixture_workspace(store.clone(), db.wid).await;
    let f = ctx.claim(&store, &call()).await.unwrap();
    if case == "approve" || case == "unknown" {
        proof_is_live(&db, f.owner_boot(), f.epoch()).await;
    }
    let state = http::AppState::new(
        CancellationToken::new(),
        Config {
            core_id: "fixture".into(),
            now: std::time::SystemTime::now,
        },
        store.clone(),
        Arc::new(Auth(db.wid)),
    )
    .with_service(domains::approvals::Execution(Box::new(ws.bridge())));
    let app = crate::router(state);
    let mut input = json!({"id":"card","hash":digest,"allow":case!="deny"});
    if case == "secret" || case == "unknown" {
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.expire_approvals(&ws.bridge()).await.unwrap();
        tx.commit().await.unwrap();
        let (status,tool,actionable,events):(String,String,bool,i64)=sqlx::query_as("SELECT a.status,c.status,
            coalesce(c.result_json LIKE '%重新发起%',false),(SELECT count(*) FROM app.audit_records WHERE wid=$1 AND action='approval.reissue')
            FROM app.approvals a JOIN app.tool_calls c ON (a.wid,a.tool_call_id)=(c.wid,c.id) WHERE a.wid=$1")
          .bind(db.wid).fetch_one(&db.admin).await.unwrap();
        if case == "unknown" {
            assert_eq!(
                (status.as_str(), tool.as_str(), actionable, events),
                ("pending", "awaiting_approval", false, 0)
            );
        } else {
            assert_eq!(
                (status.as_str(), tool.as_str(), actionable, events),
                ("cancelled", "rejected", true, 1)
            );
        }
        return;
    }
    if case == "unproved" {
        // Even a real runtime writer with a copied batch GUC cannot insert evidence.
        let mut raw = db.runtime.begin().await.unwrap();
        sqlx::query("SELECT set_config('app.wid',$1,true),set_config('app.batch',$2,true)")
            .bind(db.wid.to_string())
            .bind(batch.to_string())
            .execute(&mut *raw)
            .await
            .unwrap();
        sqlx::query("SELECT control.bind_writer($1,1,$2,$3)")
            .bind(db.cut)
            .bind(f.owner_boot())
            .bind(f.epoch() as i64)
            .execute(&mut *raw)
            .await
            .unwrap();
        let err=sqlx::query("INSERT INTO app.legacy_approval_proof(wid,batch_id,cut_id,cut_epoch,approval_id,tool_call_id,task_id,fingerprint,disposition,mode_version)
          VALUES(app.current_wid(),$1,gen_random_uuid(),1,'card','call','task',decode(repeat('01',32),'hex'),'resume',0)").bind(batch).execute(&mut *raw).await.unwrap_err();
        assert_eq!(
            err.as_database_error().and_then(|e| e.code()).as_deref(),
            Some("42501")
        );
        raw.rollback().await.unwrap();
        assert_eq!(decide(&app, &input).await, 403);
    } else if matches!(
        case,
        "unproved_channel" | "secret" | "duplicate" | "rotated"
    ) {
        if case == "rotated" {
            db.seed(
                &store,
                &ctx,
                &f,
                "UPDATE app.user_sessions SET version=2 WHERE id='owner'",
            )
            .await;
        }
        assert_eq!(decide(&app, &input).await, 400);
    } else {
        input["remember"] = json!(true);
        // Rejection cannot remember any rule (invalid request). Allowing a
        // legacy approval can never create a rule either (forbidden).
        assert_eq!(
            decide(&app, &input).await,
            if case == "deny" { 400 } else { 403 }
        );
        input["remember"] = json!(false);
        let (a, b) = tokio::join!(decide(&app, &input), decide(&app, &input));
        assert!(matches!((a, b), (200, 400) | (400, 200)), "{case} {a} {b}");
    }
    let (status,tool,task,proof,n):(String,String,String,i64,i64)=sqlx::query_as("SELECT a.status,c.status,t.status,
        (SELECT count(*) FROM app.legacy_approval_proof WHERE wid=$1),
        (SELECT count(*) FROM app.outbox WHERE wid=$1 AND kind='runtime.tool')
        FROM app.approvals a JOIN app.tool_calls c ON (a.wid,a.tool_call_id)=(c.wid,c.id) JOIN app.tasks t ON (c.wid,c.task_id)=(t.wid,t.id) WHERE a.wid=$1")
        .bind(db.wid).fetch_one(&db.admin).await.unwrap();
    if case == "unproved" {
        assert_eq!(
            (status.as_str(), tool.as_str(), n),
            ("pending", "awaiting_approval", 0)
        );
        return;
    }
    assert_eq!(task, "queued", "{case}");
    if !matches!(case, "approve" | "revoke" | "forget") {
        assert_eq!(
            status,
            if case == "deny" {
                "rejected"
            } else {
                "cancelled"
            }
        );
        assert_eq!((tool.as_str(), proof, n), ("rejected", 0, 0));
        return;
    }
    assert_eq!(
        (status.as_str(), tool.as_str(), proof, n),
        ("approved", "ready", 1, 1)
    );
    proof_is_live(&db, f.owner_boot(), f.epoch()).await;
    if case == "forget" {
        db.seed(
            &store,
            &ctx,
            &f,
            "INSERT INTO app.memory_forgotten_tasks VALUES(app.current_wid(),'task')",
        )
        .await;
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM app.legacy_approval_proof WHERE wid=$1"
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap(),
            0
        );
        return;
    }
    db.seed(&store,&ctx,&f,&format!("UPDATE app.tasks SET status='running',run_generation=1 WHERE id='task';
        INSERT INTO app.run_lease VALUES(app.current_wid(),'conv','run',1,'task','session',{},'cp',0,9007199254740991,1);",f.epoch())).await;
    if case == "revoke" {
        db.seed(
            &store,
            &ctx,
            &f,
            "UPDATE app.device_local_grants SET status='revoked' WHERE device_id='dev'",
        )
        .await;
    }
    let mut tx = store.write(&ctx, &f).await.unwrap();
    tx.lock_workflow().await.unwrap();
    let attempt = tx.claim_due(TOOLS, 1).await.unwrap().pop().unwrap();
    let op = tx.begin_effect(&attempt, &ws).await.unwrap();
    assert_eq!(op.is_some(), case == "approve");
    tx.commit().await.unwrap();
    if case == "approve" {
        proof_is_live(&db, f.owner_boot(), f.epoch()).await;
    }
    let final_state: String = sqlx::query_scalar("SELECT status FROM app.approvals WHERE wid=$1")
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
    assert_eq!(
        final_state,
        if case == "approve" {
            "consumed"
        } else {
            "cancelled"
        }
    );
    let mut tx = store.write(&ctx, &f).await.unwrap();
    tx.lock_workflow().await.unwrap();
    assert!(tx.claim_due(TOOLS, 1).await.unwrap().is_empty());
    tx.commit().await.unwrap();
    if let Some(op) = op {
        use core_domain::domains::runtime::Dispatch;
        use core_wire::runner::v1::{ToolOutcome, ToolResult};
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        tx.settle_tool_effect(
            &attempt,
            &op,
            Dispatch::Delivered(ToolResult {
                call_id: op.call_id.clone(),
                outcome: ToolOutcome::Succeeded,
                result: json!({"ok":true}),
                media: vec![],
            }),
            &ws,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let terminal:(String,i64)=sqlx::query_as("SELECT status,(SELECT count(*) FROM app.legacy_approval_proof WHERE wid=$1) FROM app.tool_calls WHERE wid=$1 AND id='call'")
            .bind(db.wid).fetch_one(&db.admin).await.unwrap();
        assert_eq!(terminal, ("succeeded".into(), 0));
    }
}

#[tokio::test]
async fn frozen_owner_retries_once_and_rechecks_permissions_before_consuming() {
    for case in ["approve", "deny", "revoke", "forget"] {
        isolated(move |db| run_case(db, case)).await;
    }
}
#[tokio::test]
async fn malformed_modern_and_unproven_channel_cards_cannot_recover_rights() {
    for case in [
        "unknown",
        "unproved",
        "unproved_channel",
        "secret",
        "duplicate",
        "rotated",
    ] {
        isolated(move |db| run_case(db, case)).await;
    }
}
