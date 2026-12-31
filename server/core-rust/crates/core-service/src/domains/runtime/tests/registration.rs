use super::*;
use core_store::postgres::Attempt;
use std::sync::atomic::{AtomicUsize, Ordering};

pub(super) async fn sending(d: &Driver) -> (Run, Attempt, Operation) {
    let (run, intent) = proposal(d, "device.wake").await;
    let mut tx = d.tx().await;
    tx.propose(&run, &intent, &Fake).await.unwrap();
    tx.commit().await.unwrap();
    let mut tx = d.tx().await;
    let attempt = tx.claim_due(TOOLS, 1).await.unwrap().pop().unwrap();
    let op = tx.begin_effect(&attempt, &Fake).await.unwrap().unwrap();
    tx.commit().await.unwrap();
    (run, attempt, op)
}

fn observed(value: &str) -> Dispatch {
    Dispatch::Delivered(ToolResult {
        call_id: "call".into(),
        outcome: ToolOutcome::Succeeded,
        result: json!({"value":value}),
        media: vec![],
    })
}

// Both observations redact to the same value. Retrying must start with
// the pristine input and must not repeat any committed business change.
struct Filter {
    failures: usize,
    calls: AtomicUsize,
}
impl ToolResultMask<PgWrite> for Filter {
    fn mask_result<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        id: &'a str,
        result: &'a mut ToolResult,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            assert_eq!(result.result["value"], "synthetic");
            result.result = json!({"masked":true});
            tx.audit_run("fixture.mask", "tool_call", id, json!({}))
                .await?;
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n < self.failures {
                return Err(CoreError::Busy);
            }
            Ok(())
        })
    }
}

#[tokio::test]
async fn tool_busy_and_lost_ack_preserve_one_mask_delivery_and_receipt() {
    isolated(|db|async move{
        let d=driver(&db).await;
        let (_,attempt,op)=sending(&d).await;
        let filter=Filter{failures:2,calls:AtomicUsize::new(0)};
        let result=observed("synthetic");
        let receipt=ToolReceipt{attempt:&attempt,operation:&op,result:&result,mask:&filter};
        // Ignore the successful response, then register the same attempt again.
        d.store.register_result(&d.ctx,&d.fence,&receipt).await.unwrap();
        d.store.register_result(&d.ctx,&d.fence,&receipt).await.unwrap();
        let other=observed("changed");
        let changed=ToolReceipt{result:&other,..receipt};
        assert_eq!(d.store.register_result(&d.ctx,&d.fence,&changed).await,Err(CoreError::InputMismatch));
        assert_eq!(filter.calls.load(Ordering::SeqCst),3);
        let ok:bool=sqlx::query_scalar("SELECT (SELECT state='sent' AND attempts=1 AND receipt_ref='call' FROM app.outbox)
            AND (SELECT status='succeeded' AND result_json::jsonb='{\"masked\":true}' FROM app.tool_calls)
            AND (SELECT count(*)=1 FROM app.runtime_deliveries)
            AND (SELECT count(*)=1 FROM app.runtime_receipt WHERE kind='tool')
            AND (SELECT count(*)=1 FROM app.audit_records WHERE action='fixture.mask')
            AND (SELECT count(*)=1 FROM app.audit_records WHERE action='tool.receipt')
            AND (SELECT count(*)=1 FROM app.audit_records WHERE action='tool.dispatch')")
            .fetch_one(&db.admin).await.unwrap();
        assert!(ok);
    }).await;
}

#[tokio::test]
async fn registration_exhaustion_keeps_sending_for_recovery_without_reissuing() {
    isolated(|db|async move{
        let d=driver(&db).await;
        let (_,attempt,op)=sending(&d).await;
        let filter=Filter{failures:4,calls:AtomicUsize::new(0)};
        let result=observed("synthetic");
        let receipt=ToolReceipt{attempt:&attempt,operation:&op,result:&result,mask:&filter};
        assert_eq!(d.store.register_result(&d.ctx,&d.fence,&receipt).await,Err(CoreError::UnknownEffect));
        assert_eq!(filter.calls.load(Ordering::SeqCst),4);
        let pending:bool=sqlx::query_scalar("SELECT (SELECT state='sending' AND attempts=1 FROM app.outbox)
            AND (SELECT status='executing' AND result_json IS NULL FROM app.tool_calls)
            AND NOT EXISTS(SELECT FROM app.runtime_deliveries)
            AND NOT EXISTS(SELECT FROM app.runtime_receipt WHERE kind='tool')
            AND NOT EXISTS(SELECT FROM app.audit_records WHERE action IN ('fixture.mask','tool.receipt'))")
            .fetch_one(&db.admin).await.unwrap();
        assert!(pending);
        // Take over with a new write epoch. The old attempt stays intact
        // until the normal startup transaction classifies it as unknown.
        db.phase("RUST_ACTIVE").await;
        let reopened=db.fresh_store().await;
        let current=d.ctx.claim(&reopened,&call()).await.unwrap();
        assert!(current.epoch()>d.fence.epoch());
        let mut tx=reopened.write(&d.ctx,&current).await.unwrap();
        tx.recover_runs(&Fake).await.unwrap();
        assert!(tx.claim_due(TOOLS,1).await.unwrap().is_empty());
        tx.commit().await.unwrap();
        assert_eq!(d.store.register_result(&d.ctx,&d.fence,&receipt).await,Err(CoreError::StaleFence));
        assert_eq!(reopened.register_result(&d.ctx,&current,&receipt).await,Err(CoreError::StaleFence));
        let unknown:bool=sqlx::query_scalar("SELECT (SELECT state='unknown' AND attempts=1 FROM app.outbox)
            AND (SELECT status='unknown' FROM app.tool_calls)
            AND (SELECT status='needs_reconciliation' FROM app.tasks)").fetch_one(&db.admin).await.unwrap();
        assert!(unknown);
    }).await;
}

#[test]
fn confirmation_jobs_drain_during_shutdown() {
    for name in [TOOLS, DISPATCH, MAINTAIN] {
        let job = JOBS.iter().find(|job| job.name == name).unwrap();
        assert!(matches!(job.stop,jobs::Stop::Drain(t) if t==crate::http::DRAIN_TIMEOUT));
    }
}

#[tokio::test]
async fn exhausted_tool_recovers_in_same_epoch_and_accepts_a_late_device_receipt() {
    use devices::Runtime as _;
    isolated(|db| async move {
        let d = driver(&db).await;
        // Shorten just this fixture's sending lease at the real transition.
        sqlx::raw_sql(
            "CREATE FUNCTION app.fixture_expiry() RETURNS trigger LANGUAGE plpgsql AS $$
            BEGIN NEW.claim_until=clock_timestamp()-interval '1 second'; RETURN NEW; END $$;
            CREATE TRIGGER fixture_expiry BEFORE UPDATE OF state ON app.outbox
            FOR EACH ROW WHEN(NEW.state='sending') EXECUTE FUNCTION app.fixture_expiry()",
        )
        .execute(&db.admin)
        .await
        .unwrap();
        let (run, attempt, op) = sending(&d).await;
        let filter = Filter {
            failures: 4,
            calls: AtomicUsize::new(0),
        };
        let result = observed("synthetic");
        let receipt = ToolReceipt {
            attempt: &attempt,
            operation: &op,
            result: &result,
            mask: &filter,
        };
        assert_eq!(
            d.store.register_result(&d.ctx, &d.fence, &receipt).await,
            Err(CoreError::UnknownEffect)
        );
        assert_eq!(filter.calls.load(Ordering::SeqCst), 4);
        let mut tx = d.tx().await;
        assert_eq!(tx.recover_effects().await.unwrap(), 1);
        assert!(tx.claim_due(TOOLS, 1).await.unwrap().is_empty());
        let before: (String, String) = sqlx::query_as(
            "SELECT state,status FROM app.outbox JOIN app.tool_calls USING(effect_key)",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(before, ("sending".into(), "executing".into()));
        tx.commit().await.unwrap();
        let mut read = d.store.read(&d.ctx).await.unwrap();
        assert!(matches!(
            read.lookup_tool(&run, "call").await.unwrap(),
            Reply::Result(ToolResult {
                outcome: ToolOutcome::Unknown,
                ..
            })
        ));
        drop(read);
        let mut tx = d.tx().await;
        tx.interrupt_run(&run, RunOutcome::UnknownEffect, &Fake)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let proof = devices::ReceiptProof {
            id: &op.call_id,
            device: &op.target,
            digest: &op.hash,
            wire_hash: "late-after-expiry",
            failed: false,
        };
        let mut tx = d.tx().await;
        let body = r#"{"ok":true}"#;
        let digest = core_domain::legacy_digest::hash(body);
        let masked = devices::MaskedResult {
            json: body,
            digest: &digest,
        };
        assert_eq!(
            bridge().settle(&mut tx, &proof, masked).await.unwrap(),
            devices::Settled::InTool
        );
        tx.commit().await.unwrap();
        let done: bool = sqlx::query_scalar(
            "SELECT (SELECT state='sent' AND attempts=1 FROM app.outbox)
            AND (SELECT status='succeeded' FROM app.tool_calls)
            AND (SELECT status='queued' FROM app.tasks)
            AND (SELECT count(*)=1 FROM app.call_reconciliations)
            AND (SELECT count(*)=1 FROM app.audit_records WHERE action='tool.dispatch')",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(done);
    })
    .await;
}

#[tokio::test]
async fn usage_exhaustion_then_expiry_keeps_billing_unknown_without_automatic_replay() {
    isolated(|db|async move {
        let d=driver(&db).await;
        let (run,_)=d.claim(false).await;
        let mut tx=d.tx().await;
        let mut receipts=Vec::new();
        for key in ["accounted","lost"] {
            let Message::ModelPermit{invoke_id,..}=tx.model_permit(&run,key,Purpose::Answer,"mock",128,&Fake).await.unwrap() else {panic!()};
            receipts.push(Usage{invoke_id,purpose:Purpose::Answer,status:ModelStatus::Succeeded,
                input_tokens:21,output_tokens:5,cache_read:9,cache_write:2,estimated_tokens:None,
                first_valid_text_ms:None,context_prep_ms:None,empty_heartbeat_count:None});
        }
        tx.commit().await.unwrap();
        d.store.register_result(&d.ctx,&d.fence,&UsageReceipt{run:&run,usage:&receipts[0]}).await.unwrap();
        sqlx::raw_sql("CREATE FUNCTION app.usage_busy() RETURNS trigger LANGUAGE plpgsql AS $$
            BEGIN RAISE SQLSTATE '55P03'; END $$;
            CREATE TRIGGER usage_busy BEFORE UPDATE ON app.model_invocations
            FOR EACH ROW WHEN(NEW.request_key='lost' AND NEW.status='succeeded') EXECUTE FUNCTION app.usage_busy()")
            .execute(&db.admin).await.unwrap();
        let lost=UsageReceipt{run:&run,usage:&receipts[1]};
        assert_eq!(d.store.register_result(&d.ctx,&d.fence,&lost).await,Err(CoreError::UnknownEffect));
        db.seed(&d.store,&d.ctx,&d.fence,"UPDATE app.run_lease SET deadline_ms=1").await;
        let mut tx=d.tx().await;
        tx.reap_expired_runs(&Fake).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(d.store.register_result(&d.ctx,&d.fence,&lost).await,Err(CoreError::StaleFence));
        let ok:bool=sqlx::query_scalar("SELECT (SELECT status='unknown' AND usage_known=0 AND finished_at IS NOT NULL
            AND reserved_tokens=128 AND input_tokens IS NULL AND output_tokens IS NULL FROM app.model_invocations WHERE request_key='lost')
            AND (SELECT count(*)=1 AND sum(input_tokens+output_tokens)=26 FROM app.model_invocations WHERE usage_known=1)
            AND (SELECT count(*)=1 FROM app.runtime_receipt WHERE kind='usage')
            AND (SELECT status='failed' FROM app.tasks) AND NOT EXISTS(SELECT FROM app.run_lease)")
            .fetch_one(&db.admin).await.unwrap();
        assert!(ok);
        assert!(d.tx().await.claim_run(false,&Fake).await.unwrap().is_none());
    }).await;
}

#[tokio::test]
async fn a_tool_wakes_its_waiter_only_after_the_receipt_commits() {
    isolated(|db| async move {
        let d = driver(&db).await;
        let (run, attempt, op) = sending(&d).await;
        let mut notices = d.store.subscribe_topics();
        let calls = [op.call_id.clone()];
        let mut read = d.store.read(&d.ctx).await.unwrap();
        assert!(
            read.live_tool_dispatch(&attempt, &run.id, &op)
                .await
                .unwrap()
        );
        assert!(
            !read
                .live_tool_dispatch(&attempt, "other", &op)
                .await
                .unwrap()
        );
        assert!(read.ready_tools(&run, &calls).await.unwrap().is_empty());
        drop(read);
        let mut tx = d.tx().await;
        tx.settle_tool_effect(&attempt, &op, observed("answer"), &Fake)
            .await
            .unwrap();
        assert!(notices.try_recv().is_err());
        tx.commit().await.unwrap();
        assert!(
            std::iter::from_fn(|| notices.try_recv().ok())
                .any(|notice| notice.topic == "runtime.result")
        );
        let mut read = d.store.read(&d.ctx).await.unwrap();
        assert!(
            !read
                .live_tool_dispatch(&attempt, &run.id, &op)
                .await
                .unwrap()
        );
        let ready = read.ready_tools(&run, &calls).await.unwrap();
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].call_id, op.call_id);
        assert_eq!(ready[0].result["value"], "answer");
    })
    .await;
}
