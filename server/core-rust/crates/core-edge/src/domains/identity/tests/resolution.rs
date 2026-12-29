use super::*;
use core_domain::domains::{connectors::RouteChange, devices::AuxiliaryPort};

#[tokio::test]
async fn new_link_ticket_closes_only_the_same_owner_and_provider_across_sessions() {
    async fn scenario(db: Database) {
        let f = fixture(&db).await;
        let start = |user: &str, provider: &str, password: &str| {
            req(
                "/api/account/link/start",
                user,
                Some(json!({"provider":provider,"password":password,"phone":"+1234567890"})),
            )
        };
        let confirm = |user: &str, ticket: &Value| {
            req(
                "/api/account/link/confirm",
                user,
                Some(json!({"ticket":ticket,"code":"123456"})),
            )
        };
        let (_, first) = run(&f.public, start("synthetic", "phone", "fixture"), 200).await;
        run(&f.public, confirm("synthetic", &first["ticket"]), 503).await;
        run(&f.public, start("synthetic", "google", "unavailable"), 503).await;
        run(&f.public, start("synthetic", "phone", "unavailable"), 503).await;
        let next = password_login(&f, "dev@example.org", 200).await;
        let token = next["token"].as_str().unwrap();
        let (_, second) = run(&f.public, start(token, "phone", "fixture"), 200).await;
        assert_ne!(first["ticket"], second["ticket"]);
        run(&f.public, confirm(token, &second["ticket"]), 200).await;
        let (closed, pending, scopes): (i64, i64, i64) = sqlx::query_as(
            "SELECT count(*) FILTER(WHERE state='closed' AND resolution LIKE 'superseded:%'),
                 count(*) FILTER(WHERE state='unknown'),count(DISTINCT ref)
                 FROM control.identity_effect WHERE kind LIKE '/v1/nexbot/account/link/%'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!((closed, pending, scopes), (2, 1, 2));
        let stored:Vec<String>=sqlx::query_scalar("SELECT link_ticket_digest FROM control.identity_effect WHERE link_ticket_digest IS NOT NULL")
            .fetch_all(&db.admin).await.unwrap();
        assert_eq!(stored.len(), 2);
        assert!(
            stored
                .iter()
                .all(|t| !t.contains(&"t".repeat(43)) && !t.contains(&"u".repeat(43)))
        );
    }
    isolated(scenario).await
}

#[tokio::test]
async fn client_disconnect_after_dispatch_records_results_and_quarantines_without_waiting_for_recovery()
 {
    async fn scenario(db: Database) {
        let holds = Arc::new(AtomicUsize::new(0));
        let count = holds.clone();
        let node=Router::new().route("/internal/legacy/delete",post(|Json(v):Json<Value>|async move{
            Json(json!({"deletionId":v["deletionId"],"inventoryHash":"a".repeat(64),
               "upstream":{"cookie":format!("nexbot_{}","3".repeat(64)),"csrf":"csrf","subject":"old",
                  "displayName":"Old","expiresAt":now()+MONTH}}))
        })).route("/internal/legacy/quarantine",post(move|h:HeaderMap,Json(v):Json<Value>|{
            let count=count.clone();
            async move{
                assert_eq!(v["hold"],true);
                count.fetch_add(1,SeqCst);
                Json(signed_quarantine_hold(&h,v["deletionId"].as_str().unwrap()))
            }
        }));
        let f = fixture_with_receivers(&db, Arc::new(Dependencies), Some(node)).await;
        for (kind, ok) in [("lost", false), ("ack", true)] {
            let request = call();
            let result =
                f.g.external(kind, "fixture", &request, None, async {
                    request.cancel.cancel();
                    if ok { Ok(()) } else { Err(CoreError::Busy) }
                })
                .await;
            assert_eq!(result.is_ok(), ok);
            let state: String =
                sqlx::query_scalar("SELECT state FROM control.identity_effect WHERE kind=$1")
                    .bind(kind)
                    .fetch_one(&db.admin)
                    .await
                    .unwrap();
            assert_eq!(state, if ok { "done" } else { "unknown" });
        }
        let old = seed_old(&f, "interrupted").await;
        f.counts.delete.store(503, SeqCst);
        f.counts.hold_delete.store(true, SeqCst);
        let request = call();
        let disconnect = async {
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                f.counts.delete_started.notified(),
            )
            .await
            .unwrap();
            request.cancel.cancel();
            f.counts.resume.notify_one();
        };
        let (out, ()) = tokio::join!(f.g.delete(old, "interrupted", None, &request), disconnect);
        assert!(out.is_err());
        let state: String =
            sqlx::query_scalar("SELECT state FROM control.identity_effect WHERE kind='delete'")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(state, "unknown");
        assert_eq!(holds.load(SeqCst), 1);
        assert_eq!(f.counts.delete_sent.load(SeqCst), 1);
    }
    isolated(scenario).await
}

struct ProofSource(Option<bool>, bool);
impl DeletionChecks for ProofSource {
    fn lookup<'a>(
        &'a self,
        target: Uuid,
        operation: Uuid,
        _: &'a Call,
    ) -> Pending<'a, Option<DeletionReceipt>> {
        Box::pin(async move {
            Ok(self.0.map(|deleted| DeletionReceipt {
                target,
                operation: if self.1 { operation } else { Uuid::new_v4() },
                deleted,
                reference: "confirmed by isolated provider".into(),
            }))
        })
    }
}
async fn due(db: &Database, f: &Fixture) {
    let fence = f.g.ctx.claim(&f.g.store, &call()).await.unwrap();
    db.seed(
        &f.g.store,
        &f.g.ctx,
        &fence,
        "UPDATE control.identity_effect SET due_ms=0",
    )
    .await;
}
#[tokio::test]
async fn shutdown_after_committing_the_tenth_deletion_probe_does_not_waste_it() {
    struct Confirmed;
    impl DeletionChecks for Confirmed {
        fn lookup<'a>(
            &'a self,
            target: Uuid,
            operation: Uuid,
            call: &'a Call,
        ) -> Pending<'a, Option<DeletionReceipt>> {
            Box::pin(async move {
                assert!(!call.cancel.is_cancelled());
                Ok(Some(DeletionReceipt {
                    target,
                    operation,
                    deleted: true,
                    reference: "confirmed".into(),
                }))
            })
        }
    }
    async fn scenario(db: Database) {
        let f = fixture(&db).await;
        let old = seed_old(&f, "delete").await;
        f.counts.delete.store(503, SeqCst);
        run(
            &f.public,
            req(
                "/api/account/delete",
                "delete",
                Some(json!({"confirm":"DELETE"})),
            ),
            503,
        )
        .await;
        let fence = f.g.ctx.claim(&f.g.store, &call()).await.unwrap();
        db.seed(
            &f.g.store,
            &f.g.ctx,
            &fence,
            "UPDATE control.identity_effect SET attempts=9,due_ms=0 WHERE kind='delete'",
        )
        .await;
        let probe = call();
        inject(&f, 20);
        f.g.check_deletion(&Confirmed, &probe).await.unwrap();
        assert!(probe.cancel.is_cancelled());
        let row: (String, i32) = sqlx::query_as(
            "SELECT state,attempts FROM control.identity_effect WHERE kind='delete'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(row, ("done".into(), 10));
        assert!(f.g.bindings.protection.check(&old.wid.to_string()).is_err());
        assert_eq!(f.counts.delete_sent.load(SeqCst), 1);
    }
    isolated(scenario).await
}

#[tokio::test]
async fn unknown_deletion_only_accepts_matching_receipts_and_never_resends() {
    isolated(|db|async move{
        let f=fixture(&db).await;
        let old=seed_old(&f,"delete").await;
        f.counts.delete.store(503,SeqCst);
        let delete=||req("/api/account/delete","delete",Some(json!({"confirm":"DELETE"})));
        inject(&f,13);
        run(&f.public,delete(),503).await;
        assert_eq!(f.counts.delete_sent.load(SeqCst),0);
        assert!(alive(&f,"delete").await);
        run(&f.public,delete(),503).await;
        run(&f.public,delete(),503).await;
        assert_eq!(f.counts.delete_sent.load(SeqCst),1);
        let id:String=sqlx::query_scalar("SELECT id FROM control.identity_effect WHERE kind='delete' AND state='unknown'").fetch_one(&db.admin).await.unwrap();
        assert!(f.g.check_deletion(&ProofSource(Some(false),false),&call()).await.is_err());
        for _ in 1..10{
            due(&db,&f).await;
            f.g.check_deletion(&ProofSource(None,true),&call()).await.unwrap();
        }
        due(&db,&f).await;
        f.g.check_deletion(&ProofSource(Some(false),true),&call()).await.unwrap();
        assert!(!alive(&f,"delete").await);
        assert!(alive(&f,"synthetic").await);
        let mut tx=f.g.write(&call()).await.unwrap();
        tx.resume_identity_check(&id).await.unwrap();
        tx.commit().await.unwrap();
        f.g.check_deletion(&ProofSource(Some(false),true),&call()).await.unwrap();
        assert!(alive(&f,"delete").await);
        assert_eq!(f.counts.delete_sent.load(SeqCst),1);
        run(&f.public,delete(),503).await;
        let pool=core_domain::domains::dictation::Permits::default();
        let _active=f.g.subscribe_fixture(&pool,old.wid,"another-session","another");
        let _other=f.g.subscribe_fixture(&pool,db.wid,"another-session","other");
        let slot=pool.acquire(old.wid,"another-session",Uuid::new_v4(),2).unwrap();
        slot.activate().unwrap();
        let other=pool.acquire(db.wid,"another-session",Uuid::new_v4(),2).unwrap();
        other.activate().unwrap();
        f.g.check_deletion(&ProofSource(Some(true),true),&call()).await.unwrap();
        assert!(slot.cancelled.is_cancelled());
        assert!(!other.cancelled.is_cancelled());
        assert!(f.g.bindings.protection.check(&old.wid.to_string()).is_err());
        assert_eq!(f.counts.delete_sent.load(SeqCst),2);
        let confirmed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM control.identity_effect e JOIN control.deleted_subjects d USING(wid)
           WHERE e.kind='delete' AND e.state='done' AND e.resolution LIKE 'confirmed:%' AND d.subject='old'
           AND EXISTS(SELECT FROM control.feishu_cleanup c WHERE (c.wid,c.issuer,c.subject)=(d.wid,d.issuer,d.subject)))").fetch_one(&db.admin).await.unwrap();
        assert!(confirmed);
    }).await
}
#[tokio::test]
async fn interactive_unknown_is_audited_on_explicit_same_object_restart() {
    isolated(|db|async move{
        let f=fixture(&db).await;
        let attempts=AtomicUsize::new(0);
        let action=||async{attempts.fetch_add(1,SeqCst);Err::<(),_>(CoreError::Busy)};
        inject(&f,14);
        assert!(f.g.external("code","a",&call(),None,action()).await.is_err());
        assert_eq!(attempts.load(SeqCst),0);
        for object in ["a","b","a"]{
            assert!(f.g.external("code",object,&call(),None,action()).await.is_err());
        }
        let mut tx=f.g.write(&call()).await.unwrap();
        tx.maintain_identity(true).await.unwrap();
        assert!(tx.claim_identity_change().await.unwrap().is_none());
        tx.commit().await.unwrap();
        let counts:(i64,i64,i64)=sqlx::query_as("SELECT count(*) FILTER(WHERE state='unknown'),count(*) FILTER(WHERE state='closed' AND ref='a' AND resolution LIKE 'superseded:%'),count(*) FILTER(WHERE state='failed' AND resolution='not_dispatched') FROM control.identity_effect WHERE kind='code'").fetch_one(&db.admin).await.unwrap();
        assert_eq!(counts,(2,1,1));
        assert_eq!(attempts.load(SeqCst),3);
    }).await
}
#[tokio::test]
async fn internal_delivery_pauses_per_reference_and_can_resume() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let mut tx = f.g.write(&call()).await.unwrap();
        tx.queue_identity("profile", "bad").await.unwrap();
        tx.commit().await.unwrap();
        for _ in 0..10 {
            due(&db, &f).await;
            let mut tx = f.g.write(&call()).await.unwrap();
            let e = tx.claim_identity_change().await.unwrap().unwrap();
            tx.retry_change(&e.id, Some(Rejection::Invalid))
                .await
                .unwrap();
            assert!(tx.claim_identity_change().await.unwrap().is_none());
            tx.commit().await.unwrap();
        }
        due(&db, &f).await;
        let mut tx = f.g.write(&call()).await.unwrap();
        tx.queue_identity("profile", "good").await.unwrap();
        let e = tx.claim_identity_change().await.unwrap().unwrap();
        assert_eq!(e.reference, "good");
        tx.finish_identity_effect(&e.id, "done").await.unwrap();
        assert!(tx.claim_identity_change().await.unwrap().is_none());
        tx.resume_identity_check("profile:bad").await.unwrap();
        assert_eq!(
            tx.claim_identity_change().await.unwrap().unwrap().reference,
            "bad"
        );
    })
    .await
}
#[tokio::test]
async fn stalled_callback_cannot_starve_another_monitor_or_a_newer_version() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let ctx = core_store::test_support::workspace(f.g.network.primary, 1).0;
        let fence = ctx.claim(&db.other, &call()).await.unwrap();
        let mut tx = db.other.write(&ctx, &fence).await.unwrap();
        tx.queue_callback(RouteChange::Monitor("first", true))
            .await
            .unwrap();
        let held = tx.pending_callback().await.unwrap().unwrap();
        tx.reject_callback(&held, Rejection::Invalid).await.unwrap();
        tx.queue_callback(RouteChange::Monitor("second", true))
            .await
            .unwrap();
        let next = tx.pending_callback().await.unwrap().unwrap();
        assert_eq!(next.principal, "github.hook:second");
        tx.ack_callback(&next).await.unwrap();
        for _ in 1..10 {
            tx.reject_callback(&held, Rejection::Invalid).await.unwrap();
        }
        tx.commit().await.unwrap();
        db.seed(
            &db.other,
            &ctx,
            &fence,
            "UPDATE app.identity_callbacks SET due_ms=0",
        )
        .await;
        let mut tx = db.other.write(&ctx, &fence).await.unwrap();
        assert!(tx.pending_callback().await.unwrap().is_none());
        tx.resume_callback("github", &held.digest).await.unwrap();
        assert_eq!(
            tx.pending_callback().await.unwrap().unwrap().digest,
            held.digest
        );
        tx.queue_callback(RouteChange::Monitor("first", false))
            .await
            .unwrap();
        tx.reject_callback(&held, Rejection::Invalid).await.unwrap();
        tx.ack_callback(&held).await.unwrap();
        let fresh = tx.pending_callback().await.unwrap().unwrap();
        assert!(fresh.version > held.version);
        assert_eq!(fresh.expires, 0);
    })
    .await
}
#[tokio::test]
async fn negative_directory_evidence_waits_for_the_specific_writer_only() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let ctx = core_store::test_support::workspace(f.g.network.primary, 1).0;
        let port = DeviceDirectory {
            gateway: f.g.clone(),
        };
        let guard = f.g.exchange_lock("directory:a").await.lock_owned().await;
        assert_eq!(
            port.directory_applied(&ctx, "a", &call()).await,
            Err(CoreError::Busy)
        );
        assert_eq!(port.directory_applied(&ctx, "b", &call()).await, Ok(false));
        drop(guard);
        assert_eq!(port.directory_applied(&ctx, "a", &call()).await, Ok(false));
    })
    .await
}

#[tokio::test]
async fn unsent_sms_claim_is_refunded_and_account_queries_never_enqueue() {
    isolated(|db| async move {
        let f = sms_fixture(&db).await;
        let (_, mut sms) = run(
            &f.public,
            req(
                "/api/auth/start",
                "",
                Some(json!({"method":"sms","account":"+1234567890"})),
            ),
            200,
        )
        .await;
        sms["code"] = json!("123456");
        inject(&f, 14);
        run(
            &f.public,
            req("/api/auth/respond", "", Some(sms.clone())),
            503,
        )
        .await;
        let attempts: i64 = sqlx::query_scalar(
            "SELECT attempts FROM control.login_transactions WHERE id=$1 AND status='pending'",
        )
        .bind(sms["transactionId"].as_str().unwrap())
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(attempts, 0);
        assert_eq!(f.counts.code.load(SeqCst), 0);
        f.counts.resume.notify_one();
        run(&f.public, req("/api/auth/respond", "", Some(sms)), 200).await;
        assert_eq!(f.counts.code.load(SeqCst), 1);
        for endpoint in ["methods", "link/poll"] {
            let body = json!({"ticket":"a".repeat(43)});
            run(
                &f.public,
                req(&format!("/api/account/{endpoint}"), "synthetic", Some(body)),
                200,
            )
            .await;
        }
        let effects: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM control.identity_effect WHERE kind LIKE '/v1/nexbot/account/%'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(effects, 0);
    })
    .await
}

#[tokio::test]
async fn legacy_accept_ack_and_directory_are_atomic() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let mut tx = f.g.write(&call()).await.unwrap();
        tx.begin_interactive("accept-rollback", "accept", "pending")
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let target = *f.g.network.legacy.iter().next().unwrap();
        let locator = Locator {
            session: Session {
                id: "confirm".into(),
                version: 1,
            },
            wid: target,
            issuer: f.g.provider.base.clone(),
            subject: "old".into(),
        };
        for commit in [false, true] {
            let mut tx = f.g.write(&call()).await.unwrap();
            tx.record_legacy(&locator, &sha(b"fresh"), now() + MONTH)
                .await
                .unwrap();
            tx.finish_identity_effect("accept-rollback", "done")
                .await
                .unwrap();
            if commit {
                tx.commit().await.unwrap();
            } else {
                drop(tx)
            }
            let mut read = f.g.read().await.unwrap();
            assert_eq!(read.legacy(&sha(b"fresh")).await.unwrap().is_some(), commit);
            let state: String = sqlx::query_scalar(
                "SELECT state FROM control.identity_effect WHERE id='accept-rollback'",
            )
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(state, if commit { "done" } else { "sending" });
        }
    })
    .await
}

#[tokio::test]
async fn legacy_logout_cancels_only_the_corresponding_live_speech_session() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let old = seed_old(&f, "speech").await;
        let pool = core_domain::domains::dictation::Permits::default();
        let _active =
            f.g.subscribe_fixture(&pool, old.wid, &old.session.id, "speech");
        let _other = f.g.subscribe_fixture(&pool, old.wid, "other", "other");
        let slot = pool
            .acquire(old.wid, &old.session.id, Uuid::new_v4(), 2)
            .unwrap();
        slot.activate().unwrap();
        let other = pool.acquire(old.wid, "other", Uuid::new_v4(), 2).unwrap();
        other.activate().unwrap();
        f.g.logout_local("speech", &call()).await.unwrap();
        assert!(slot.cancelled.is_cancelled());
        assert!(!other.cancelled.is_cancelled());
    })
    .await
}
