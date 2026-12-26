use super::*;
use core_store::domains::finance::{PendingEffect, fixture::Local};
use std::collections::VecDeque;
use std::sync::Mutex as SyncMutex;

enum Step {
    Unsent,
    UnsentOffline,
    UnsentTaken,
    Delay,
    OriginalFirst,
    Timeout,
    StillRunning,
    LostReply,
    ChangedBeforeReply,
    Apply,
}

struct StockState {
    version: i64,
    owner: String,
    calls: Vec<(i64, String)>,
    delayed: Option<(i64, String)>,
    steps: VecDeque<Step>,
    offline: bool,
    reads: usize,
    fail_resume: bool,
    resumes: usize,
    stopped: bool,
}
impl StockState {
    fn snapshot(&self) -> Value {
        json!({"managed":true,"appId":"app","version":self.version,"owner":self.owner})
    }
    // The mutex covers the version check and the increment, including
    // transitions to the current owner.
    fn transition(&mut self, expected: i64, owner: &str) -> Result<Value> {
        if expected != self.version {
            return Err(version_conflict());
        }
        self.owner = owner.into();
        self.version += 1;
        Ok(self.snapshot())
    }
    fn late(&mut self) -> Result<Value> {
        let (expected, owner) = self.delayed.take().unwrap();
        self.transition(expected, &owner)
    }
}

struct StockDouble {
    state: SyncMutex<StockState>,
    admin: sqlx::PgPool,
}
impl StockDouble {
    fn state(&self) -> std::sync::MutexGuard<'_, StockState> {
        self.state.lock().unwrap()
    }
}
impl Managed for StockDouble {
    fn ownership<'a>(&'a self, _: &'a str) -> Reply<'a, Value> {
        Box::pin(async move {
            let mut state = self.state();
            state.reads += 1;
            if state.offline {
                Err(CoreError::Timeout)
            } else {
                Ok(state.snapshot())
            }
        })
    }
    fn quiesce<'a>(&'a self, _: &'a str) -> Reply<'a, ()> {
        Box::pin(async move {
            self.state().stopped = true;
            Ok(())
        })
    }
    fn resume<'a>(&'a self, _: &'a str) -> Reply<'a, ()> {
        Box::pin(async move {
            let pending: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.finance_receipts WHERE state='unknown' AND resume_reason IS NOT NULL"
            ).fetch_one(&self.admin).await.unwrap();
            assert_eq!(pending, 1, "the recovery obligation must outlive resume");
            let mut state = self.state();
            assert_eq!(state.owner, "core");
            state.resumes += 1;
            if state.fail_resume {
                return Err(CoreError::Busy);
            }
            state.stopped = false;
            Ok(())
        })
    }
    fn transfer<'a>(&'a self, app: &'a str, expected: i64, owner: &'a str) -> Reply<'a, Value> {
        Box::pin(async move {
            assert_eq!(app, "app");
            let (phase, previous): (String, Option<String>) = sqlx::query_as(
                "SELECT state,previous_owner FROM app.finance_receipts WHERE state IN ('sending','unknown')"
            ).fetch_one(&self.admin).await.unwrap();
            let mut state = self.state();
            if phase == "sending" {
                assert!(state.calls.is_empty());
                assert_eq!(previous.as_deref(), Some(state.owner.as_str()));
            } else {
                assert_eq!(phase, "unknown");
                assert_eq!(owner, previous.as_deref().unwrap_or(&state.owner));
                assert!(state.stopped);
            }
            state.calls.push((expected, owner.into()));
            if state.offline {
                return Err(CoreError::Timeout);
            }
            match state.steps.pop_front().expect("unexpected transfer") {
                Step::Unsent => Err(not_sent(CoreError::Timeout)),
                Step::UnsentOffline => {
                    state.offline = true;
                    Err(not_sent(CoreError::Timeout))
                }
                Step::UnsentTaken => {
                    state.transition(expected, "stock")?;
                    Err(not_sent(CoreError::Timeout))
                }
                Step::Delay => {
                    state.delayed = Some((expected, owner.into()));
                    Err(CoreError::Timeout)
                }
                Step::OriginalFirst => {
                    state.late()?;
                    state.transition(expected, owner)
                }
                Step::Timeout => Err(CoreError::Timeout),
                Step::StillRunning => Err(error(409, "旧接收端尚未退出")),
                Step::LostReply => {
                    state.transition(expected, owner)?;
                    Err(CoreError::Timeout)
                }
                Step::ChangedBeforeReply => {
                    state.transition(expected, owner)?;
                    state.transition(
                        expected + 1,
                        if owner == "paused" { "stock" } else { "paused" },
                    )
                }
                Step::Apply => state.transition(expected, owner),
            }
        })
    }
}

struct Case {
    store: PgStore,
    ctx: WorkspaceContext,
    fence: WriteFence,
    stock: Arc<StockDouble>,
}
impl Case {
    async fn new(db: &Database, owner: &str, steps: impl Into<VecDeque<Step>>) -> Self {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
        )
        .await;
        let stock = Arc::new(StockDouble {
            state: SyncMutex::new(StockState {
                owner: owner.into(),
                version: 1,
                calls: vec![],
                delayed: None,
                steps: steps.into(),
                offline: false,
                reads: 0,
                fail_resume: false,
                resumes: 0,
                stopped: owner != "core",
            }),
            admin: db.admin.clone(),
        });
        Self {
            store,
            ctx,
            fence,
            stock,
        }
    }
    async fn post(&self, data: Value) -> Result<()> {
        let current = self.stock.state().snapshot();
        apply_transfer(
            &self.store,
            &self.ctx,
            &self.fence,
            self.stock.as_ref(),
            "app",
            current,
            &data,
        )
        .await
        .map(|_| ())
        .map_err(|e| e.0)
    }
    async fn send(&self, owner: &str) -> Result<()> {
        self.post(json!({"appId":"app","expectedVersion":1,"owner":owner}))
            .await
    }
    async fn pending(&self) -> Option<PendingEffect> {
        self.store
            .read(&self.ctx)
            .await
            .unwrap()
            .finance_pending("channel:app")
            .await
            .unwrap()
    }
    // Rebuild the service from the database, with no in-memory operation.
    async fn tick(&self, db: &Database) -> Result<()> {
        let model = Arc::new(FlakyAssistant(AtomicUsize::new(0)));
        let api = Arc::new(Finance {
            stock: Stock::new(
                "https://example.test",
                "x".repeat(32),
                "i".into(),
                "core".into(),
                Some("app".into()),
            )
            .unwrap(),
            key: WorkspaceCipher::from_root(&[3; 32], None).unwrap(),
            identity: model.clone(),
            assistant: model.clone(),
            chat: Arc::new(Local),
            reports: model,
            managed: self.stock.clone(),
            channel: Default::default(),
            renewal: Default::default(),
            history: Default::default(),
            verification: Default::default(),
            report_status: Default::default(),
        });
        let w = Work {
            ctx: &self.ctx,
            fence: &self.fence,
            db: &self.store,
            api,
        };
        db.seed(
            &self.store,
            &self.ctx,
            &self.fence,
            "UPDATE app.finance_receipts SET check_after=0",
        )
        .await;
        recovery::check(&w).await
    }
}

#[tokio::test]
async fn delayed_transfer_wins_before_barrier() {
    isolated(|db| async move {
        let case = Case::new(&db, "core", [Step::Delay, Step::OriginalFirst]).await;
        case.send("paused").await.unwrap();
        assert!(case.pending().await.is_none());
        let state = case.stock.state();
        assert_eq!(state.owner, "paused");
        assert_eq!(state.reads, 1);
        assert_eq!(state.resumes, 0);
        assert!(state.stopped);
    })
    .await;
}

#[tokio::test]
async fn barrier_wins_and_excludes_the_late_transfer_before_resuming() {
    isolated(|db| async move {
        let case = Case::new(&db, "core", [Step::Delay, Step::Apply]).await;
        assert_eq!(case.send("paused").await.unwrap_err().public().status, 409);
        assert!(case.pending().await.is_none());
        let mut state = case.stock.state();
        assert_eq!(state.resumes, 1);
        assert_eq!(state.late(), Err(version_conflict()));
        assert_eq!(state.owner, "core");
        assert_eq!(state.version, 2);
    })
    .await;
}

#[tokio::test]
async fn paused_barrier_timeout_retries_original_version_after_backoff() {
    isolated(|db| async move {
        let case = Case::new(&db, "paused", [Step::Delay, Step::Timeout, Step::Apply]).await;
        assert_eq!(case.send("stock").await, Err(CoreError::Busy));
        let p = case.pending().await.unwrap();
        assert!(p.unknown && !p.due);
        assert_eq!(p.previous_owner.as_deref(), Some("paused"));
        case.tick(&db).await.unwrap();
        assert!(case.pending().await.is_none());
        let mut state = case.stock.state();
        assert_eq!(
            state.calls,
            [
                (1, "stock".into()),
                (1, "paused".into()),
                (1, "paused".into())
            ]
        );
        assert_eq!(state.late(), Err(version_conflict()));
        assert_eq!(state.resumes, 0);
    })
    .await;
}

#[tokio::test]
async fn offline_and_old_receiver_refusal_leave_core_stopped_until_fenced() {
    isolated(|db| async move {
        let case = Case::new(&db, "core", [Step::StillRunning, Step::Apply]).await;
        case.stock.state().offline = true;
        assert_eq!(case.send("paused").await, Err(CoreError::Busy));
        for _ in 0..6 {
            assert_eq!(case.tick(&db).await, Err(CoreError::Busy));
        }
        case.stock.state().offline = false;
        assert_eq!(case.tick(&db).await, Err(CoreError::Busy));
        assert!(case.pending().await.unwrap().unknown);
        assert_eq!(case.stock.state().resumes, 0);
        case.tick(&db).await.unwrap();
        assert!(case.pending().await.is_none());
        let state = case.stock.state();
        assert_eq!(state.resumes, 1);
        assert!(
            state.calls[1..]
                .iter()
                .all(|(v, owner)| *v == 1 && owner == "core")
        );
    })
    .await;
}

#[tokio::test]
async fn unsent_after_quiesce_waits_for_stock_before_it_retries_resume() {
    isolated(|db| async move {
        let case = Case::new(&db, "core", [Step::Unsent]).await;
        case.stock.state().fail_resume = true;
        assert_eq!(case.send("paused").await, Err(CoreError::Busy));
        let p = case.pending().await.unwrap();
        assert_eq!(p.resume, Some(ChannelOutcome::Unsent));
        assert!(!p.due);
        case.stock.state().offline = true;
        case.stock.state().fail_resume = false;
        assert_eq!(case.tick(&db).await, Err(CoreError::Timeout));
        assert!(!case.pending().await.unwrap().due);
        assert_eq!(case.stock.state().resumes, 1);
        case.stock.state().offline = false;
        case.tick(&db).await.unwrap();
        assert!(case.pending().await.is_none());
        let state = case.stock.state();
        assert_eq!(state.resumes, 2);
        assert!(!state.stopped);
        assert_eq!(state.calls.len(), 1);
    })
    .await;
}

#[tokio::test]
async fn successful_move_to_core_waits_for_resume_across_restart() {
    isolated(|db| async move {
        let case = Case::new(&db, "paused", [Step::Apply]).await;
        case.stock.state().fail_resume = true;
        assert_eq!(case.send("core").await, Err(CoreError::Busy));
        assert_eq!(
            case.pending().await.unwrap().resume,
            Some(ChannelOutcome::Applied)
        );
        case.stock.state().fail_resume = false;
        case.tick(&db).await.unwrap();
        assert!(case.pending().await.is_none());
        let state = case.stock.state();
        assert_eq!(state.resumes, 2);
        assert_eq!(state.calls.len(), 1);
    })
    .await;
}

#[tokio::test]
async fn newer_owner_in_transfer_or_barrier_response_stops_stale_cas() {
    isolated(|db| async move {
        let case = Case::new(&db, "paused", [Step::ChangedBeforeReply]).await;
        assert_eq!(case.send("core").await, Err(error(409, recovery::REVIEW)));
        let pending = case.pending().await.unwrap();
        assert_eq!(pending.review_version, Some(3));
        case.tick(&db).await.unwrap();
        assert_eq!(case.stock.state().calls.len(), 1);
        case.post(json!({"appId":"app","expectedVersion":3,"closeAttempt":pending.attempt}))
            .await
            .unwrap();
        {
            let mut state = case.stock.state();
            state.calls.clear();
            state.steps.extend([Step::Delay, Step::ChangedBeforeReply]);
        }
        assert_eq!(
            case.post(json!({"appId":"app","expectedVersion":3,"owner":"core"}))
                .await,
            Err(error(409, recovery::REVIEW))
        );
        assert_eq!(case.pending().await.unwrap().review_version, Some(5));
        case.tick(&db).await.unwrap();
        let mut state = case.stock.state();
        assert_eq!(state.calls.len(), 2);
        assert_eq!(state.resumes, 0);
        assert_eq!(state.late(), Err(version_conflict()));
    })
    .await;
}

#[tokio::test]
async fn superseded_resume_waits_for_an_exact_close_and_releases_the_channel() {
    isolated(|db| async move {
        let case = Case::new(&db, "paused", [Step::Apply]).await;
        case.stock.state().fail_resume = true;
        assert_eq!(case.send("core").await, Err(CoreError::Busy));
        let p = case.pending().await.unwrap();
        assert_eq!(p.resume, Some(ChannelOutcome::Applied));
        // A different Stock caller pauses the channel before W restarts.
        case.stock.state().transition(2, "paused").unwrap();
        case.stock.state().fail_resume = false;
        assert_eq!(case.tick(&db).await, Err(error(409, recovery::REVIEW)));
        let held = case.pending().await.unwrap();
        assert_eq!(held.review_version, Some(3));
        assert!(!held.due);
        let reads = case.stock.state().reads;
        case.tick(&db).await.unwrap();
        assert_eq!(case.stock.state().reads, reads);
        for wrong in [
            json!({"expectedVersion":2,"closeAttempt":p.attempt}),
            json!({"expectedVersion":3,"closeAttempt":uuid::Uuid::new_v4()}),
            json!({"expectedVersion":3,"retryAttempt":p.attempt,"owner":"core"}),
        ] {
            let mut data = wrong;
            data["appId"] = json!("app");
            assert!(case.post(data).await.is_err());
            assert_eq!(case.pending().await.unwrap().attempt, p.attempt);
        }
        case.post(json!({"appId":"app","expectedVersion":3,"closeAttempt":p.attempt}))
            .await
            .unwrap();
        assert!(case.pending().await.is_none());
        let audit: (String, String) =
            sqlx::query_as("SELECT reason,prior_state FROM app.finance_closed WHERE attempt=$1")
                .bind(p.attempt)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(audit, ("cancelled".into(), "unknown".into()));
        assert_eq!(case.stock.state().resumes, 1);
        assert_eq!(case.stock.state().calls.len(), 1);
        let mut tx = case.store.write(&case.ctx, &case.fence).await.unwrap();
        tx.finance_start_channel("channel:app", "3:core", None, "paused")
            .await
            .unwrap();
        tx.commit().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn explicit_close_can_observe_the_new_pause_before_the_background_tick() {
    isolated(|db| async move {
        let case = Case::new(&db, "core", [Step::Unsent]).await;
        case.stock.state().fail_resume = true;
        assert_eq!(case.send("paused").await, Err(CoreError::Busy));
        let p = case.pending().await.unwrap();
        assert_eq!(p.resume, Some(ChannelOutcome::Unsent));
        case.stock.state().transition(1, "paused").unwrap();
        case.post(json!({"appId":"app","expectedVersion":2,"closeAttempt":p.attempt}))
            .await
            .unwrap();
        assert!(case.pending().await.is_none());
        assert_eq!(case.stock.state().resumes, 1);
        assert!(case.stock.state().stopped);
    })
    .await;
}

#[tokio::test]
async fn owner_returning_to_core_during_review_must_resume_before_settlement() {
    isolated(|db| async move {
        let case = Case::new(&db, "paused", [Step::Apply]).await;
        case.stock.state().fail_resume = true;
        assert_eq!(case.send("core").await, Err(CoreError::Busy));
        case.stock.state().transition(2, "paused").unwrap();
        assert_eq!(case.tick(&db).await, Err(error(409, recovery::REVIEW)));
        let p = case.pending().await.unwrap();
        case.stock.state().transition(3, "core").unwrap();
        assert_eq!(
            case.post(json!({"appId":"app","expectedVersion":4,"closeAttempt":p.attempt}))
                .await,
            Err(CoreError::Busy)
        );
        let retry = case.pending().await.unwrap();
        assert_eq!(retry.review_version, None);
        assert_eq!(retry.resume, Some(ChannelOutcome::Applied));
        case.stock.state().fail_resume = false;
        case.tick(&db).await.unwrap();
        assert!(case.pending().await.is_none());
        assert_eq!(case.stock.state().resumes, 3);
    })
    .await;
}

#[tokio::test]
async fn lost_barrier_reply_needs_review_and_explicit_close_waits_for_resume() {
    isolated(|db| async move {
        let case = Case::new(&db, "core", [Step::Delay, Step::LostReply, Step::Apply]).await;
        assert_eq!(case.send("paused").await, Err(CoreError::Busy));
        assert_eq!(case.tick(&db).await, Err(error(409, recovery::REVIEW)));
        assert_eq!(case.stock.state().resumes, 0);
        let p = case.pending().await.unwrap();
        assert_eq!(p.review_version, Some(2));
        assert!(!p.due);
        // The test clock makes every delay due. No additional CAS or
        // ownership read is allowed once a newer version was confirmed.
        let reads = case.stock.state().reads;
        for _ in 0..3 {
            case.tick(&db).await.unwrap();
        }
        assert_eq!(case.stock.state().calls.len(), 3);
        assert_eq!(case.stock.state().reads, reads);
        case.stock.state().fail_resume = true;
        assert_eq!(
            case.post(json!({"appId":"app","expectedVersion":2,"closeAttempt":p.attempt}))
                .await,
            Err(CoreError::Busy)
        );
        assert_eq!(
            case.pending().await.unwrap().resume,
            Some(ChannelOutcome::Cancelled)
        );
        assert_eq!(case.pending().await.unwrap().review_version, None);
        case.stock.state().fail_resume = false;
        case.tick(&db).await.unwrap();
        assert!(case.pending().await.is_none());
        assert_eq!(case.stock.state().resumes, 2);
        assert_eq!(case.stock.state().late(), Err(version_conflict()));
    })
    .await;
}

#[tokio::test]
async fn legacy_crash_and_unchanged_snapshot_still_require_a_successful_barrier() {
    isolated(|db| async move {
        let case = Case::new(&db, "core", [Step::Timeout, Step::Apply]).await;
        let mut tx = case.store.write(&case.ctx, &case.fence).await.unwrap();
        // The old schema saved only the target, before quiescing the receiver.
        tx.finance_start("channel:app", "1:paused", None)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        case.stock.state().stopped = true;
        db.seed(
            &case.store,
            &case.ctx,
            &case.fence,
            "UPDATE app.finance_receipts SET created_at=1",
        )
        .await;
        let mut tx = case.store.write(&case.ctx, &case.fence).await.unwrap();
        tx.finance_recover(false).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(case.tick(&db).await, Err(CoreError::Busy));
        let p = case.pending().await.unwrap();
        assert!(p.unknown && !p.due && p.previous_owner.is_none());
        assert_eq!(case.stock.state().resumes, 0);
        case.tick(&db).await.unwrap();
        assert!(case.pending().await.is_none());
        let state = case.stock.state();
        assert_eq!(state.calls, [(1, "core".into()), (1, "core".into())]);
        assert_eq!(state.resumes, 1);
    })
    .await;
}

#[tokio::test]
async fn explicit_close_cannot_bypass_inflight_request_or_failed_resume() {
    isolated(|db| async move {
        let case = Case::new(
            &db,
            "core",
            [Step::Delay, Step::Timeout, Step::StillRunning, Step::Apply],
        )
        .await;
        assert_eq!(case.send("paused").await, Err(CoreError::Busy));
        let p = case.pending().await.unwrap();
        let close = json!({"appId":"app","expectedVersion":1,"closeAttempt":p.attempt});
        assert_eq!(case.post(close.clone()).await, Err(CoreError::Busy));
        assert_eq!(case.stock.state().resumes, 0);
        assert_eq!(case.pending().await.unwrap().attempt, p.attempt);
        case.stock.state().fail_resume = true;
        assert_eq!(case.post(close).await, Err(CoreError::Busy));
        let p = case.pending().await.unwrap();
        assert_eq!(p.resume, Some(ChannelOutcome::NotApplied));
        assert_eq!(case.stock.state().late(), Err(version_conflict()));
        case.stock.state().fail_resume = false;
        case.tick(&db).await.unwrap();
        assert!(case.pending().await.is_none());
        let state = case.stock.state();
        assert_eq!(state.calls.len(), 4);
        assert_eq!(state.resumes, 2);
    })
    .await;
}

#[tokio::test]
async fn unsent_never_resumes_a_channel_that_was_taken_meanwhile() {
    for owner in ["stock", "paused"] {
        isolated(move |db| async move {
            let case = Case::new(&db, "core", [Step::Unsent]).await;
            case.stock.state().fail_resume = true;
            assert_eq!(case.send("paused").await, Err(CoreError::Busy));
            case.stock.state().fail_resume = false;
            case.stock.state().transition(1, owner).unwrap();
            let reads = case.stock.state().reads;
            assert_eq!(case.tick(&db).await, Err(error(409, recovery::REVIEW)));
            assert_eq!(case.stock.state().reads, reads + 1);
            let p = case.pending().await.expect("left for the owner");
            assert_eq!(p.review_version, Some(2));
            assert_eq!(case.stock.state().resumes, 1);
            assert!(case.stock.state().stopped);
            // The owner can still close it, without starting to receive.
            case.post(json!({"appId":"app","expectedVersion":2,"closeAttempt":p.attempt}))
                .await
                .unwrap();
            assert!(case.pending().await.is_none());
            assert_eq!(case.stock.state().resumes, 1);
            assert!(case.stock.state().stopped);
        })
        .await;
    }
}

#[tokio::test]
async fn unsent_move_asks_stock_before_the_first_resume() {
    isolated(|db| async move {
        let case = Case::new(&db, "core", [Step::UnsentOffline]).await;
        assert_eq!(case.send("paused").await, Err(CoreError::Timeout));
        let p = case.pending().await.unwrap();
        assert_eq!(p.resume, Some(ChannelOutcome::Unsent));
        assert_eq!(case.stock.state().resumes, 0);
        case.stock.state().offline = false;
        case.tick(&db).await.unwrap();
        assert!(case.pending().await.is_none());
        assert_eq!(case.stock.state().resumes, 1);
        assert!(!case.stock.state().stopped);
    })
    .await;
    isolated(|db| async move {
        let case = Case::new(&db, "core", [Step::UnsentTaken]).await;
        let taken = Err(error(409, recovery::REVIEW));
        assert_eq!(case.send("paused").await, taken);
        assert_eq!(case.pending().await.unwrap().review_version, Some(2));
        assert_eq!(case.stock.state().resumes, 0);
        assert!(case.stock.state().stopped);
    })
    .await;
}
