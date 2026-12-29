use super::*;
use core_domain::{
    access::EffectKey,
    domains::runtime::{TOOL_TIMEOUT, TOOLS},
    ports::Effect,
};
use core_store::{domains::runtime::ToolReceipt, postgres::Attempt};
use tokio::time::Instant;

fn tool_call() -> Call {
    Call {
        deadline: Instant::now() + TOOL_TIMEOUT,
        ..call()
    }
}

async fn tool_attempt(h: &Harness, op: &Operation) -> Attempt {
    let fence = h.job.claim(&h.store, &call()).await.unwrap();
    let key = EffectKey::new(TOOLS, &op.call_id, &op.target, 0).unwrap();
    let mut tx = h.store.write(&h.job, &fence).await.unwrap();
    tx.lock_workflow().await.unwrap();
    tx.enqueue(Effect {
        wid: h.job.wid(),
        kind: TOOLS.into(),
        key: key.clone(),
        payload_ref: op.call_id.clone(),
        due_ms: 1,
    })
    .await
    .unwrap();
    tx.commit().await.unwrap();
    h.seed(&format!(
        "UPDATE app.tool_calls SET effect_key='{}' WHERE id='media'",
        key.as_str()
    ))
    .await;
    let mut tx = h.store.write(&h.job, &fence).await.unwrap();
    tx.lock_workflow().await.unwrap();
    let attempt = tx.claim_due(TOOLS, 1).await.unwrap().pop().unwrap();
    tx.sending_for(&attempt, TOOL_TIMEOUT).await.unwrap();
    tx.commit().await.unwrap();
    attempt
}

async fn record(h: &Harness, op: &Operation, attempt: &Attempt, result: &Dispatch) {
    let fence = h.job.claim(&h.store, &call()).await.unwrap();
    h.store
        .register_result(
            &h.job,
            &fence,
            &ToolReceipt {
                attempt,
                operation: op,
                result,
                mask: &*h.workspace,
            },
        )
        .await
        .unwrap();
}

async fn recover(h: &Harness) {
    let fence = h.job.claim(&h.store, &call()).await.unwrap();
    let mut tx = h.store.write(&h.job, &fence).await.unwrap();
    tx.lock_workflow().await.unwrap();
    tx.cli_recover(false, &h.cipher).await.unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn live_registration_crosses_old_sweep_without_losing_the_actual_call() {
    isolated(|db|async move{
        let h=Harness::new(db).await;
        let gate=Arc::new(Barrier::default());
        let resources=Arc::new(LocalImages{before_register:Some(gate.clone()),..Default::default()});
        let op=bridge::setup(&h,resources,"slow",&["pic","second"]).await;
        let attempt=tool_attempt(&h,&op).await;
        h.sender.push(SendBehavior::ConfirmReply(json!({"ok":true,"result":{"started":true,"turn":1,"delivery":"confirmed"}})));
        let ctx=tool_call();
        let (result,())=tokio::join!(h.registry.dispatch(&op,&ctx),async{
            gate.wait().await;
            // Shift both persisted timers by 61s, retaining the original
            // interval. A static 60s watchdog would now discard both copies.
            h.seed("DO $$ BEGIN IF (SELECT count(*) FROM app.cli_bridge_images b
                JOIN app.cli_op_receipts r ON (r.wid,r.op_id,r.socket)=(b.wid,b.op_id,b.socket)
                JOIN app.cli_agent_ops o ON (o.wid,o.id)=(r.wid,r.op_id)
                WHERE b.phase='registering' AND b.next_check=r.deadline AND b.next_check>o.created_at+61000)<>2
                THEN RAISE EXCEPTION 'wrong producer boundary'; END IF; END $$;
                UPDATE app.cli_op_receipts SET deadline=deadline-61000;
                UPDATE app.cli_bridge_images SET next_check=next_check-61000").await;
            recover(&h).await;
            h.seed("DO $$ BEGIN IF (SELECT count(*) FROM app.cli_bridge_images WHERE phase='registering')<>2
                 OR NOT EXISTS(SELECT FROM app.outbox WHERE kind='cli.team' AND state='sending')
                 OR NOT EXISTS(SELECT FROM app.cli_agent_ops WHERE status='sent')
                 THEN RAISE EXCEPTION 'stole live claim'; END IF; END $$").await;
            gate.resume.notify_one();
        });
        let result=result.unwrap();
        assert!(matches!(&result,Dispatch::Delivered(r) if r.outcome==ToolOutcome::Succeeded));
        record(&h,&op,&attempt,&result).await;
        h.seed("DO $$ BEGIN IF NOT EXISTS(SELECT FROM app.tool_calls WHERE id='media' AND status='succeeded')
            OR NOT EXISTS(SELECT FROM app.outbox WHERE kind='cli.team' AND state='sent')
            OR NOT EXISTS(SELECT FROM app.cli_agent_ops WHERE status='succeeded')
            OR (SELECT count(*) FROM app.cli_agent_images WHERE published=1)<>2
            THEN RAISE EXCEPTION 'live delivery did not settle'; END IF; END $$").await;
        assert_eq!(h.sender.frames().len(),1);
    }).await;
}

#[tokio::test]
async fn late_registration_after_not_sent_reuses_the_receipt_and_revokes_without_redispatch() {
    isolated(|db|async move{
        let wid:Uuid=sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1").bind(db.wid).fetch_one(&db.admin).await.unwrap();
        let workspace=db.other.clone();
        let h=Harness::with_store(db,workspace,wid).await;
        let edge=h.db.edge_store().await;
        let auth=core_store::test_support::workspace(h.db.wid,1).0;
        let gate=Arc::new(Barrier::default());
        let resources=Arc::new(LocalImages{edge:Some((edge.clone(),auth.clone())),before_register:Some(gate.clone()),..Default::default()});
        let op=bridge::setup(&h,resources.clone(),"late",&["pic"]).await;
        let attempt=tool_attempt(&h,&op).await;
        let ctx=tool_call();
        let (result,(image,observation))=tokio::join!(h.registry.dispatch(&op,&ctx),async{
            gate.wait().await;
            h.seed("UPDATE app.cli_op_receipts SET deadline=1;
                UPDATE app.cli_bridge_images SET next_check=1").await;
            recover(&h).await;
            let image=bridge::copies(&h).await.pop().unwrap();
            let observation:Uuid=sqlx::query_scalar("SELECT observation_id FROM app.cli_team_result_receipts WHERE wid=$1")
                .bind(wid).fetch_one(&h.db.admin).await.unwrap();
            // G has not accepted this registration yet. The first revoke
            // cannot confirm the route. Its retry must survive that miss.
            assert!(h.hub.retry_image_revocations(None).await.is_err());
            h.seed("DO $$ BEGIN IF NOT EXISTS(SELECT FROM app.cli_bridge_images WHERE phase='revoke' AND next_check>0)
                THEN RAISE EXCEPTION 'missing revoke'; END IF; END $$").await;
            gate.resume.notify_one();
            (image,observation)
        });
        let result=result.unwrap();
        assert!(matches!(&result,Dispatch::Delivered(r) if r.outcome==ToolOutcome::Failed));
        assert!(matches!(h.registry.dispatch(&op,&call()).await.unwrap(),Dispatch::Delivered(r) if r.outcome==ToolOutcome::Failed));
        record(&h,&op,&attempt,&result).await;
        record(&h,&op,&attempt,&result).await;
        recover(&h).await;
        assert_eq!(resources.count.load(Ordering::SeqCst),1);
        assert_eq!(resources.revocations.lock().unwrap().len(),2);
        assert!(matches!(edge.read(&auth).await.unwrap().resource_route("cli_image",&hash(&image)).await,Err(CoreError::Unauthorized)));
        assert!(h.sender.frames().is_empty());
        let same:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.cli_team_result_receipts WHERE wid=$1 AND observation_id=$2)")
            .bind(wid).bind(observation).fetch_one(&h.db.admin).await.unwrap();
        assert!(same);
        h.seed("DO $$ BEGIN IF EXISTS(SELECT FROM app.cli_bridge_images) OR EXISTS(SELECT FROM app.cli_agent_images)
            OR NOT EXISTS(SELECT FROM app.tool_calls WHERE id='media' AND status='failed')
            OR NOT EXISTS(SELECT FROM app.outbox WHERE kind='runtime.tool' AND state='sent')
            OR NOT EXISTS(SELECT FROM app.outbox WHERE kind='cli.team' AND state='failed')
            OR NOT EXISTS(SELECT FROM app.cli_agent_ops WHERE status='failed' AND error_code='not_sent')
            OR NOT EXISTS(SELECT FROM app.cli_agent_outbox WHERE status='withdrawn' AND error_code='not_sent')
            OR EXISTS(SELECT FROM app.tasks WHERE status='needs_reconciliation')
            THEN RAISE EXCEPTION 'non-delivery diverged'; END IF; END $$").await;
    }).await;
}

#[tokio::test]
async fn writer_takeover_stops_a_late_registration_before_any_further_rpc() {
    isolated(|db|async move{
        let h=Harness::new(db).await;
        let gate=Arc::new(Barrier::default());
        let resources=Arc::new(LocalImages{gate:Some(gate.clone()),..Default::default()});
        let op=bridge::setup(&h,resources.clone(),"takeover",&["pic","second"]).await;
        let _attempt=tool_attempt(&h,&op).await;
        let ctx=tool_call();
        let (result,(fresh,next))=tokio::join!(h.registry.dispatch(&op,&ctx),async{
            gate.wait().await;
            sqlx::query("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE boot IS NOT NULL").execute(&h.db.admin).await.unwrap();
            let fresh=h.db.fresh_store().await;
            let next=h.job.claim(&fresh,&call()).await.unwrap();
            let mut tx=fresh.write(&h.job,&next).await.unwrap();
            tx.lock_workflow().await.unwrap();
            tx.recover_effects().await.unwrap();
            tx.cli_recover(true,&h.cipher).await.unwrap();
            tx.commit().await.unwrap();
            gate.resume.notify_one();
            (fresh,next)
        });
        assert!(matches!(result,Err(CoreError::StaleFence)));
        assert_eq!(resources.count.load(Ordering::SeqCst),1);
        assert!(resources.revocations.lock().unwrap().is_empty());
        assert!(h.sender.frames().is_empty());
        h.db.seed(&fresh,&h.job,&next,"DO $$ BEGIN IF (SELECT count(*) FROM app.cli_bridge_images WHERE phase='revoke')<>2
            OR NOT EXISTS(SELECT FROM app.outbox WHERE kind='cli.team' AND state='failed')
            OR NOT EXISTS(SELECT FROM app.outbox WHERE kind='runtime.tool' AND state='unknown')
            OR NOT EXISTS(SELECT FROM app.cli_agent_ops WHERE status='failed' AND error_code='not_sent')
            THEN RAISE EXCEPTION 'unexpected takeover settlement'; END IF; END $$").await;
    }).await;
}

#[tokio::test]
async fn recovered_producer_stops_before_the_next_image_and_selection_is_not_a_revoke_attempt() {
    isolated(|db| async move {
        let h = Harness::new(db).await;
        let gate = Arc::new(Barrier::default());
        let resources = Arc::new(LocalImages {
            before_register: Some(gate.clone()),
            ..Default::default()
        });
        let op = bridge::setup(&h, resources.clone(), "late", &["pic", "second"]).await;
        let ctx = tool_call();
        let (result, ()) = tokio::join!(h.registry.dispatch(&op, &ctx), async {
            gate.wait().await;
            h.seed(
                "UPDATE app.cli_op_receipts SET deadline=1;
                UPDATE app.cli_bridge_images SET next_check=1",
            )
            .await;
            recover(&h).await;
            gate.resume.notify_one();
        });
        assert!(matches!(result.unwrap(),Dispatch::Delivered(r) if r.outcome==ToolOutcome::Failed));
        assert_eq!(resources.count.load(Ordering::SeqCst), 1);
        assert!(h.sender.frames().is_empty());
        let fence = h.job.claim(&h.store, &call()).await.unwrap();
        for _ in 0..2 {
            let mut tx = h.store.write(&h.job, &fence).await.unwrap();
            assert_eq!(tx.cli_bridge_revocations(None).await.unwrap().len(), 2);
            tx.commit().await.unwrap();
        }
        assert!(matches!(
            h.hub.retry_image_revocations(None).await,
            Err(CoreError::MissingService)
        ));
        let attempts = resources.revocations.lock().unwrap().len();
        h.seed("UPDATE app.cli_bridge_images SET expires_at=1 WHERE phase='revoke'")
            .await;
        h.hub.retry_image_revocations(None).await.unwrap();
        assert_eq!(resources.revocations.lock().unwrap().len(), attempts);
        assert!(bridge::copies(&h).await.is_empty());
    })
    .await;
}
