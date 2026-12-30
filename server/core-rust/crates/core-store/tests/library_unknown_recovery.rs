#![cfg(feature = "test-support")]

use core_domain::{
    CoreError,
    access::{
        Grant, GrantVerifier, Principal, Session, SignedEnvelope, Verification, WorkspaceContext,
    },
    domains::library::work::{
        Answer, Flight, InputBinding, MAX_UNKNOWN_RECOVERIES, Request, UNKNOWN_RECOVERY_BATCH,
        UNKNOWN_TIMEOUT_MS, UnknownRecovery, recovery_cursor_digest, unknown_recovery_backoff,
    },
    legacy_crypto::WorkspaceCipher,
    legacy_digest::hash,
    ports::{Authorize, Call},
};
use core_store::{
    Store, WriteTx,
    domains::{
        memory::{ModelReceipt, ModelTarget},
        models::{Receipt, Reservation},
    },
    postgres::fixture::{Database, call, isolated},
};
use core_wire::{
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};
use serde_json::{Value, json};
use uuid::Uuid;

struct JobAuth(Uuid);
impl GrantVerifier for JobAuth {
    async fn verify(&self, req: Verification<'_>, _: &Call) -> core_domain::Result<Grant> {
        let (principal, session) = if req.envelope.route == "JOB /recovery" {
            (Principal::Job("workspace".into()), None)
        } else {
            (
                Principal::User("local-owner".into()),
                Some(Session {
                    id: "owner".into(),
                    version: 1,
                }),
            )
        };
        Ok(req.grant(
            RouteTarget {
                wid: self.0,
                target: Target::Workspace,
            },
            principal,
            Default::default(),
            1,
            session,
        ))
    }
}

async fn job_context(wid: Uuid) -> WorkspaceContext {
    let raw = serde_json::to_vec(&RouteEnvelope {
        version: ROUTE_VERSION,
        wid,
        target: Target::Workspace,
        route: "JOB /recovery".into(),
        session_id: None,
        session_version: None,
        cut_epoch: 1,
        request_id: Uuid::new_v4(),
        deadline: i64::MAX,
        nonce: "fixture".into(),
    })
    .expect("envelope");
    JobAuth(wid)
        .check(
            SignedEnvelope {
                raw: &raw,
                signature: b"fixture",
            },
            "JOB",
            RouteId("/recovery"),
            &call(),
        )
        .await
        .expect("job authorized")
}

async fn seed_workspace(
    db: &Database,
    store: &core_store::postgres::PgStore,
    ctx: &WorkspaceContext,
    fence: &core_domain::access::WriteFence,
) {
    db.seed(
        store,
        ctx,
        fence,
        "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
         INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
         INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name,instructions,version)
           VALUES(app.current_wid(),'b','personal','local-owner','active','本地助手','',1),
                 (app.current_wid(),'b-other','personal','local-owner','active','另一助手','',1);
         INSERT INTO app.bot_policies(wid,bot_id,workspace_id,owner_user_id,policy_json,approval_mode,version)
           VALUES(app.current_wid(),'b','personal','local-owner','{}','ask',1),
                 (app.current_wid(),'b-other','personal','local-owner','{}','ask',1);
         INSERT INTO app.workspace_memory_settings(wid,id,enabled,version)
           VALUES(app.current_wid(),1,1,1);
         INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,model,daily_budget,cursor_seq,updated_at)
           VALUES(app.current_wid(),'b',1,'m',50000,0,1),
                 (app.current_wid(),'b-other',1,'m',50000,0,1);",
    )
    .await;
}

fn local_flight(label: &str, started: i64, end_at: i64, end_turn: &str, author: &str) -> Flight {
    Flight {
        key: hash(label),
        external: false,
        started,
        end: (end_at, end_turn.into()),
        source_hash: hash(&format!("src:{label}")),
        binding: Some(InputBinding {
            author: author.into(),
            privacy: 0,
            keys: vec![format!("bot:{author}")],
            versions: hash("versions"),
            digest: hash("material"),
        }),
        ..Default::default()
    }
}

#[tokio::test]
async fn recovers_legacy_sending_and_unknown_backlog_with_immutable_audit_and_blocks_replay() {
    isolated(|db: Database| async move {
        let store = db.store().await;
        let ctx = job_context(db.wid).await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        seed_workspace(&db, &store, &ctx, &fence).await;

        let cipher = WorkspaceCipher::from_root(&[42; 32], None).unwrap();
        let mut f_unknown = local_flight("legacy-unknown", 1_000, 150, "t2", "b");
        f_unknown.park();
        let mut f_sending = local_flight("legacy-sending", 2_000, 250, "t3", "b");
        f_sending.park();

        db.seed(
            &store,
            &ctx,
            &fence,
            &format!(
                "INSERT INTO app.matter_state
                   (wid,project_key,covered_until,covered_turn,failures,next_at,retry_until,retry_turn,last_error,last_success,inflight)
                 VALUES
                   (app.current_wid(),'proj-unknown',100,'t1',0,{max},0,'','整理结果待核实',10,'{fu}'),
                   (app.current_wid(),'proj-sending',200,'t2',0,{max},0,'','整理结果待核实',20,'{fs}');
                 INSERT INTO app.memory_model_results(wid,request,attempt,author,config,privacy,status,reply)
                 VALUES
                   (app.current_wid(),'{ku}',1000,'b',1,0,'unknown',NULL),
                   (app.current_wid(),'{ks}',2000,'b',1,0,'sending',NULL);",
                max = i64::MAX,
                fu = json!(f_unknown),
                fs = json!(f_sending),
                ku = f_unknown.key,
                ks = f_sending.key,
            ),
        )
        .await;

        let at = 10_000_000;
        let folders = vec!["proj-unknown".to_owned(), "proj-sending".to_owned()];
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.ensure_library_settings().await.unwrap();
        let recovered = tx
            .library_recover_unknown_matters(&folders, at, UNKNOWN_RECOVERY_BATCH)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            recovered,
            UnknownRecovery {
                recovered: 2,
                more: false
            }
        );

        let rows: Vec<(String, i64, String, i64, i64, Value, Option<String>)> = sqlx::query_as(
            "SELECT project_key,covered_until,covered_turn,failures,next_at,inflight,last_error
             FROM app.matter_state WHERE wid=$1 ORDER BY project_key",
        )
        .bind(db.wid)
        .fetch_all(&db.admin)
        .await
        .unwrap();
        let expected_next = at + unknown_recovery_backoff(0).unwrap();
        assert_eq!(
            rows,
            vec![
                (
                    "proj-sending".into(),
                    200,
                    "t2".into(),
                    0,
                    expected_next,
                    json!({}),
                    Some("整理结果不明，等待重新规划".into())
                ),
                (
                    "proj-unknown".into(),
                    100,
                    "t1".into(),
                    0,
                    expected_next,
                    json!({}),
                    Some("整理结果不明，等待重新规划".into())
                ),
            ]
        );

        let statuses: Vec<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT request,status,reply FROM app.memory_model_results
             WHERE wid=$1 ORDER BY attempt",
        )
        .bind(db.wid)
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert_eq!(
            statuses,
            vec![
                (f_unknown.key.clone(), "dropped".into(), None),
                (f_sending.key.clone(), "dropped".into(), None),
            ]
        );

        let audit: Vec<(String, i64, String, String, String, i64)> = sqlx::query_as(
            "SELECT request_key,started_at,cursor_digest,kind,model_status,recovered_at
             FROM app.library_recoveries WHERE wid=$1 ORDER BY started_at",
        )
        .bind(db.wid)
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert_eq!(
            audit,
            vec![
                (
                    f_unknown.key.clone(),
                    1_000,
                    recovery_cursor_digest("proj-unknown", 100, "t1"),
                    "matters".into(),
                    "unknown".into(),
                    at,
                ),
                (
                    f_sending.key.clone(),
                    2_000,
                    recovery_cursor_digest("proj-sending", 200, "t2"),
                    "matters".into(),
                    "sending".into(),
                    at,
                ),
            ]
        );

        // Audit rows are enforced immutable by trigger even for an authorized writer.
        db.seed(
            &store,
            &ctx,
            &fence,
            "DO $$
             BEGIN
               BEGIN
                 DELETE FROM app.library_recoveries WHERE wid = app.current_wid();
                 RAISE EXCEPTION 'expected immutable failure';
               EXCEPTION WHEN insufficient_privilege THEN
                 IF SQLERRM <> 'immutable' THEN
                   RAISE;
                 END IF;
               END;
             END $$;",
        )
        .await;
        let remaining_audit: i64 =
            sqlx::query_scalar("SELECT count(*) FROM app.library_recoveries WHERE wid=$1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(remaining_audit, 2);

        // Old recovered (request, attempt) cannot be blindly re-enqueued.
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let data = json!({"turns":[]});
        let replay = tx
            .queue_library_model(Request {
                version: f_unknown.started,
                instruction: "inst",
                purpose: "nexagent-matters",
                key: &f_unknown.key,
                bot: "b",
                data: &data,
            })
            .await;
        assert!(matches!(replay, Err(CoreError::Conflict)));
        assert!(matches!(
            tx.library_model_reply(&cipher, &f_unknown).await.unwrap(),
            Answer::Dropped
        ));
        tx.commit().await.unwrap();

        // A late ModelReceipt for the recovered sending attempt must neither store
        // a reply nor wake matter_state.
        let invoice = Uuid::new_v4().to_string();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(
            tx.reserve_usage(Reservation {
                request: &invoice,
                bot: "b",
                task: None,
                conversation: None,
                purpose: "library",
                model: "m",
                tokens: 10,
            })
            .await
            .unwrap()
        );
        tx.commit().await.unwrap();
        let late_answer = json!({"pages":[]});
        store
            .register_result(
                &ctx,
                &fence,
                &ModelReceipt {
                    id: &invoice,
                    bot: "b",
                    target: ModelTarget::Library(&f_sending.key, f_sending.started, &cipher),
                    usage: Receipt {
                        status: "succeeded",
                        input: Some(5),
                        output: Some(5),
                        read: None,
                        write: None,
                    },
                    answer: Some(&late_answer),
                },
            )
            .await
            .unwrap();
        let after_late: (String, Option<String>, i64) = sqlx::query_as(
            "SELECT q.status, q.reply, m.next_at
             FROM app.memory_model_results q
             JOIN app.matter_state m ON m.wid=q.wid AND m.project_key='proj-sending'
             WHERE q.wid=$1 AND q.request=$2 AND q.attempt=$3",
        )
        .bind(db.wid)
        .bind(&f_sending.key)
        .bind(f_sending.started)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(after_late, ("dropped".into(), None, expected_next));

        // After backoff elapses, library_folders returns both cursors ready to re-plan
        // from their original covered positions with recoveries == 1.
        let pairs = vec![
            ("proj-unknown".to_owned(), "b".to_owned()),
            ("proj-sending".to_owned(), "b".to_owned()),
        ];
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let cursors = tx
            .library_folders(&pairs, &(0, String::new()), expected_next)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(cursors.len(), 2);
        for c in cursors {
            assert!(!c.waiting);
            assert!(c.flight.is_none());
            assert_eq!(c.recoveries, 1);
        }
    })
    .await;
}

#[tokio::test]
async fn rejects_external_prepared_partial_actions_wrong_author_queued_and_wakes_ready() {
    isolated(|db: Database| async move {
        let store = db.store().await;
        let ctx = job_context(db.wid).await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        seed_workspace(&db, &store, &ctx, &fence).await;

        let cipher = WorkspaceCipher::from_root(&[42; 32], None).unwrap();

        let mut ext = local_flight("ext-flight", 10, 50, "t1", "b");
        ext.external = true;
        ext.park();

        let mut ext_org = local_flight("ext-organizer", 11, 50, "t1", "b");
        ext_org.organizer = Some("b".into());
        ext_org.park();

        let mut ext_req = local_flight("ext-request-waiting", 20, 50, "t1", "b");
        ext_req.park();

        let mut prepared = local_flight("prepared-flight", 12, 50, "t1", "b");
        prepared.prepared = true;
        prepared.park();

        let mut partial_offset = local_flight("partial-offset", 13, 50, "t1", "b");
        partial_offset.offset = 2;
        partial_offset.park();

        let mut partial_hash = local_flight("partial-hash", 14, 50, "t1", "b");
        partial_hash.result_hash = hash("reply-digest");
        partial_hash.confirmed_at = Some(99);
        partial_hash.park();

        let mut has_actions = local_flight("has-actions", 15, 50, "t1", "b");
        has_actions.park();

        let mut wrong_author = local_flight("wrong-author", 16, 50, "t1", "b");
        wrong_author.park();

        let mut queued_only = local_flight("queued-only", 17, 50, "t1", "b");
        queued_only.park();

        let mut ready_reply = local_flight("ready-reply", 18, 50, "t1", "b");
        ready_reply.park();

        let mut closed_req = local_flight("closed-req", 19, 50, "t1", "b");
        closed_req.park();

        let encrypted_reply = cipher
            .encrypt_json(&json!({
                "id": ready_reply.key,
                "version": ready_reply.started,
                "author": "b",
                "result": {"pages": []}
            }))
            .unwrap();

        let cases: Vec<(&str, &Flight, &str, &str, Option<&str>)> = vec![
            ("ext-flight", &ext, "b", "unknown", None),
            ("ext-organizer", &ext_org, "b", "sending", None),
            ("ext-request-waiting", &ext_req, "b", "unknown", None),
            ("prepared-flight", &prepared, "b", "sending", None),
            ("partial-offset", &partial_offset, "b", "unknown", None),
            ("partial-hash", &partial_hash, "b", "unknown", None),
            ("has-actions", &has_actions, "b", "unknown", None),
            ("wrong-author", &wrong_author, "b-other", "unknown", None),
            ("queued-only", &queued_only, "b", "queued", None),
            (
                "ready-reply",
                &ready_reply,
                "b",
                "ready",
                Some(&encrypted_reply),
            ),
            ("closed-req", &closed_req, "b", "unknown", None),
        ];

        for (folder, flight, author, status, reply) in &cases {
            db.seed_queries(
                &store,
                &ctx,
                &fence,
                [
                    sqlx::query(
                        "INSERT INTO app.matter_state
                           (wid,project_key,covered_until,covered_turn,failures,next_at,retry_until,retry_turn,last_error,inflight)
                         VALUES($1,$2,0,'',0,$3,0,'','整理结果待核实',$4)",
                    )
                    .bind(db.wid)
                    .bind(*folder)
                    .bind(i64::MAX)
                    .bind(json!(flight)),
                    sqlx::query(
                        "INSERT INTO app.memory_model_results(wid,request,attempt,author,config,privacy,status,reply)
                         VALUES($1,$2,$3,$4,1,0,$5,$6)",
                    )
                    .bind(db.wid)
                    .bind(&flight.key)
                    .bind(flight.started)
                    .bind(*author)
                    .bind(*status)
                    .bind(*reply),
                ],
            )
            .await;
        }

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.ensure_library_settings().await.unwrap();
        tx.library_stage_actions(&has_actions, "staged-cipher", &["doc-1".into()])
            .await
            .unwrap();
        tx.commit().await.unwrap();

        db.seed_queries(
            &store,
            &ctx,
            &fence,
            [
                sqlx::query(
                    "INSERT INTO app.library_closed(wid,request_key,kind,actor_digest,closed_at)
                     VALUES($1,$2,'matters',$3,50)",
                )
                .bind(db.wid)
                .bind(&closed_req.key)
                .bind(hash("local-owner")),
                sqlx::query(
                    "INSERT INTO app.organizer_requests
                       (wid,serial,bot_id,domain,source_id,version,material_hash,instruction_hash,parts,tokens,status)
                     VALUES($1,1,'b','library',$2,$3,$4,$5,1,1,'waiting')",
                )
                .bind(db.wid)
                .bind(&ext_req.key)
                .bind(ext_req.started)
                .bind(hash("material"))
                .bind(hash("instruction")),
            ],
        )
        .await;

        let keys: Vec<String> = cases.iter().map(|(k, ..)| (*k).to_owned()).collect();
        let pairs: Vec<(String, String)> = cases
            .iter()
            .map(|(k, ..)| ((*k).to_owned(), "b".to_owned()))
            .collect();
        let at = 5_000_000;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let recovered = tx
            .library_recover_unknown_matters(&keys, at, 16)
            .await
            .unwrap();
        assert_eq!(
            recovered,
            UnknownRecovery {
                recovered: 0,
                more: false
            }
        );

        let cursors = tx
            .library_folders(&pairs, &(0, String::new()), at)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        for c in &cursors {
            if c.key == "ready-reply" {
                assert!(!c.waiting, "settled ready reply should wake for poll()");
            } else {
                assert!(c.waiting, "{} must stay parked/waiting", c.key);
            }
        }
        let audit_count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM app.library_recoveries WHERE wid=$1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(audit_count, 0);
    })
    .await;
}

#[tokio::test]
async fn bounds_recoveries_per_cursor_and_per_tick_without_starving_fresh_folders() {
    isolated(|db: Database| async move {
        let store = db.store().await;
        let ctx = job_context(db.wid).await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        seed_workspace(&db, &store, &ctx, &fence).await;

        // Exercise 3 escalating recoveries + 4th bound exhaustion on one cursor.
        let mut at = 10_000_000i64;
        for attempt_idx in 0..=MAX_UNKNOWN_RECOVERIES {
            let started = at - UNKNOWN_TIMEOUT_MS;
            let flight = local_flight(&format!("bounded-{attempt_idx}"), started, 99, "t1", "b");
            db.seed_queries(
                &store,
                &ctx,
                &fence,
                [
                    sqlx::query(
                        "INSERT INTO app.matter_state
                           (wid,project_key,covered_until,covered_turn,failures,next_at,retry_until,retry_turn,inflight)
                         VALUES($1,'bounded',0,'',0,$2,0,'',$3)
                         ON CONFLICT(wid,project_key) DO UPDATE SET next_at=excluded.next_at,inflight=excluded.inflight",
                    )
                    .bind(db.wid)
                    .bind(at)
                    .bind(json!(flight)),
                    sqlx::query(
                        "INSERT INTO app.memory_model_results(wid,request,attempt,author,config,privacy,status,reply)
                         VALUES($1,$2,$3,'b',1,0,'unknown',NULL)",
                    )
                    .bind(db.wid)
                    .bind(&flight.key)
                    .bind(flight.started),
                ],
            )
            .await;

            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let res = tx
                .library_recover_unknown_matters(&["bounded".into()], at, UNKNOWN_RECOVERY_BATCH)
                .await
                .unwrap();
            tx.commit().await.unwrap();

            if let Some(expected_backoff) = unknown_recovery_backoff(attempt_idx) {
                assert_eq!(res.recovered, 1, "attempt {attempt_idx}");
                let (next_at, inflight): (i64, Value) = sqlx::query_as(
                    "SELECT next_at,inflight FROM app.matter_state WHERE wid=$1 AND project_key='bounded'",
                )
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
                assert_eq!(next_at, at + expected_backoff);
                assert_eq!(inflight, json!({}));
                at += expected_backoff + UNKNOWN_TIMEOUT_MS;
            } else {
                assert_eq!(res.recovered, 0, "4th attempt must hit recovery bound");
                let inflight: Value = sqlx::query_scalar(
                    "SELECT inflight FROM app.matter_state WHERE wid=$1 AND project_key='bounded'",
                )
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
                assert_eq!(inflight["key"], flight.key);
            }
        }

        // Seed 6 more parked folders (with larger last_success than exhausted 'bounded')
        // and confirm exhausted 'bounded' does not starve fresh folders and batch cap applies.
        let mut all = vec!["bounded".to_owned()];
        for i in 0..(UNKNOWN_RECOVERY_BATCH + 2) {
            let folder = format!("batch-{i}");
            let mut f = local_flight(&folder, 1_000 + i as i64, 99, "t1", "b");
            f.park();
            db.seed_queries(
                &store,
                &ctx,
                &fence,
                [
                    sqlx::query(
                        "INSERT INTO app.matter_state
                           (wid,project_key,covered_until,covered_turn,failures,next_at,retry_until,retry_turn,last_success,inflight)
                         VALUES($1,$2,0,'',0,$3,0,'',$4,$5)",
                    )
                    .bind(db.wid)
                    .bind(&folder)
                    .bind(i64::MAX)
                    .bind(100 + i as i64)
                    .bind(json!(f)),
                    sqlx::query(
                        "INSERT INTO app.memory_model_results(wid,request,attempt,author,config,privacy,status,reply)
                         VALUES($1,$2,$3,'b',1,0,'sending',NULL)",
                    )
                    .bind(db.wid)
                    .bind(&f.key)
                    .bind(f.started),
                ],
            )
            .await;
            all.push(folder);
        }

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let first = tx
            .library_recover_unknown_matters(&all, at, UNKNOWN_RECOVERY_BATCH)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            first,
            UnknownRecovery {
                recovered: UNKNOWN_RECOVERY_BATCH,
                more: true
            }
        );

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let second = tx
            .library_recover_unknown_matters(&all, at + 5_000, UNKNOWN_RECOVERY_BATCH)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            second,
            UnknownRecovery {
                recovered: 2,
                more: false
            }
        );
    })
    .await;
}
