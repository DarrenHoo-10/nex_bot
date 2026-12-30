use super::*;
use crate::http::{
    Config, RequestAuth,
    jobs::{Phase, Run},
};
use axum::http::request::Parts;
use core_domain::{
    access::{Grant, GrantVerifier, Session, SignedEnvelope, Verification},
    ports::{Authorize, Call},
};
use core_store::{
    domains::{
        memory::{
            LibraryBridge, LibraryGate, LibraryGrant, ModelReceipt, ModelTarget, WorkspaceMemory,
        },
        models::{Receipt, Reservation},
    },
    postgres::fixture::{Database, call, isolated},
};
use core_wire::{
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};
use futures_util::future::BoxFuture;
use std::{
    sync::{Arc, Mutex},
    time::SystemTime,
};
use tokio_util::sync::CancellationToken;

struct TestAuth(Uuid);
impl GrantVerifier for TestAuth {
    async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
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
impl RequestAuth for TestAuth {
    fn authorize<'a>(
        &'a self,
        _: RouteId,
        _: &'a Parts,
        _: &'a Call,
    ) -> BoxFuture<'a, Result<WorkspaceContext>> {
        Box::pin(async { Err(CoreError::Unauthorized) })
    }
}

struct Gate;
impl LibraryGate for Gate {
    fn verify(&self, ctx: &WorkspaceContext) -> Result<LibraryGrant> {
        match ctx.principal() {
            Principal::User(id) if id == "local-owner" && ctx.session().is_some() => {}
            Principal::Job(name) if name == "workspace" => {}
            _ => return Err(CoreError::Forbidden),
        }
        Ok(LibraryGrant {
            owner: "local-owner".into(),
            finance: false,
            public_group: false,
        })
    }
}

#[derive(Clone, Default)]
struct StubRetrieval;
impl Retrieval for StubRetrieval {
    fn lexical(&self, q: &str, fields: &[(&str, &str)], _: u8) -> Vec<usize> {
        fields
            .iter()
            .enumerate()
            .filter_map(|(i, (t, c))| (t.contains(q) || c.contains(q)).then_some(i))
            .collect()
    }
    fn similarity(&self, _: &Vector, _: &[u8]) -> Option<f64> {
        None
    }
    fn embed<'a>(&'a self, _: &'a [String]) -> Reply<'a, Option<Vec<Vector>>> {
        Box::pin(async { Ok(None) })
    }
    fn rerank<'a>(&'a self, _: &'a str, _: &'a [String]) -> Reply<'a, Option<Vec<f64>>> {
        Box::pin(async { Ok(None) })
    }
}

#[derive(Clone)]
struct LocalTestOrganizer {
    cipher: Arc<WorkspaceCipher>,
    folders: Arc<Mutex<Vec<(String, String)>>>,
    turns: Arc<Mutex<HashMap<String, Vec<Value>>>>,
}
impl LocalTestOrganizer {
    fn new(
        cipher: Arc<WorkspaceCipher>,
        folders: Vec<(String, String)>,
        turns: HashMap<String, Vec<Value>>,
    ) -> Self {
        Self {
            cipher,
            folders: Arc::new(Mutex::new(folders)),
            turns: Arc::new(Mutex::new(turns)),
        }
    }
    fn batch_for(&self, c: &Cursor) -> Option<Batch> {
        let map = self.turns.lock().unwrap();
        let rows = map.get(&c.key)?;
        let selected: Vec<Value> = rows
            .iter()
            .filter(|t| {
                let pos = (shelf::number(&t["at"]), string(&t["turnId"]).to_owned());
                pos > c.covered && (c.retry.0 == 0 || pos <= c.retry)
            })
            .take(c.limit)
            .cloned()
            .collect();
        (!selected.is_empty()).then(|| Batch {
            project: c.key.clone(),
            turns: selected,
        })
    }
}
impl Organizer<PgWrite> for LocalTestOrganizer {
    fn organized(&self, _: &str) -> bool {
        false
    }
    fn window(&self, _: &str) -> usize {
        128_000
    }
    fn inbox<'a>(&'a self, _: &'a mut PgWrite, _: Request<'a>) -> Reply<'a, Answer> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
    fn model<'a>(&'a self, tx: &'a mut PgWrite, r: Request<'a>) -> Reply<'a, Answer> {
        Box::pin(tx.queue_library_model(r))
    }
    fn receipt<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: bool) -> Reply<'a, Answer> {
        Box::pin(async { Err(CoreError::Conflict) })
    }
    fn receipt_for<'a>(&'a self, tx: &'a mut PgWrite, f: &'a Flight) -> Reply<'a, Answer> {
        Box::pin(tx.library_model_reply(&self.cipher, f))
    }
    fn turns<'a>(&'a self, _: &'a mut PgWrite, c: &'a Cursor) -> Reply<'a, Option<Batch>> {
        let batch = self.batch_for(c);
        Box::pin(async move { Ok(batch) })
    }
    fn read_turns<'a>(&'a self, _: &'a mut PgRead, c: &'a Cursor) -> Reply<'a, Option<Batch>> {
        let batch = self.batch_for(c);
        Box::pin(async move { Ok(batch) })
    }
    fn folders<'a>(
        &'a self,
        _: &'a mut PgWrite,
        after: &'a str,
        limit: i64,
    ) -> Reply<'a, Vec<(String, String)>> {
        let mut items = self
            .folders
            .lock()
            .unwrap()
            .iter()
            .filter(|(k, _)| k.as_str() > after)
            .cloned()
            .collect::<Vec<_>>();
        items.sort_by(|a, b| a.0.cmp(&b.0));
        items.truncate(limit.clamp(0, 32) as usize);
        Box::pin(async move { Ok(items) })
    }
}

async fn make_context(wid: Uuid, route: &'static str, method: &str) -> WorkspaceContext {
    let raw = serde_json::to_vec(&RouteEnvelope {
        version: ROUTE_VERSION,
        wid,
        target: Target::Workspace,
        route: format!("{method} {route}"),
        session_id: (method != "JOB").then(|| "owner".into()),
        session_version: (method != "JOB").then_some(1),
        cut_epoch: 1,
        request_id: Uuid::new_v4(),
        deadline: i64::MAX,
        nonce: "fixture".into(),
    })
    .unwrap();
    TestAuth(wid)
        .check(
            SignedEnvelope {
                raw: &raw,
                signature: b"fixture",
            },
            method,
            RouteId(route),
            &call(),
        )
        .await
        .unwrap()
}

async fn seed_workspace(
    db: &Database,
    store: &core_store::postgres::PgStore,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
) {
    db.seed(
        store,
        ctx,
        fence,
        "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
         INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
         INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name,instructions,version)
           VALUES(app.current_wid(),'b','personal','local-owner','active','本地助手','',1);
         INSERT INTO app.bot_policies(wid,bot_id,workspace_id,owner_user_id,policy_json,approval_mode,version)
           VALUES(app.current_wid(),'b','personal','local-owner','{}','ask',1);
         INSERT INTO app.workspace_memory_settings(wid,id,enabled,version)
           VALUES(app.current_wid(),1,1,1);
         INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,model,daily_budget,cursor_seq,updated_at)
           VALUES(app.current_wid(),'b',1,'m',50000,0,1);",
    )
    .await;
}

fn app_state(
    wid: Uuid,
    store: core_store::postgres::PgStore,
    cipher: Arc<WorkspaceCipher>,
    organizer: LocalTestOrganizer,
) -> AppState {
    let bridge = LibraryBridge {
        wid,
        gate: Arc::new(Gate),
    };
    AppState::new(
        CancellationToken::new(),
        Config {
            core_id: "test".into(),
            now: SystemTime::now,
        },
        store,
        Arc::new(TestAuth(wid)),
    )
    .with_service(Services {
        reader: Box::new(bridge.clone()),
        memory: Box::new(bridge),
        cipher,
        retrieval: Box::new(StubRetrieval),
        reminders: Box::new(WorkspaceMemory),
        publisher: Box::new(WorkspaceMemory),
    })
    .with_service(Workers(Box::new(organizer)))
}

fn turn(at: i64, id: &str, text: &str) -> Value {
    json!({
        "turnId": id,
        "ref": format!("cli:dev:codex:sess:{id}"),
        "at": at,
        "speaker": "user",
        "prompt": text
    })
}

fn matter_reply(slug: &str, title: &str, quote: &str) -> Value {
    json!({
        "pages": [{
            "action": "create",
            "slug": slug,
            "title": title,
            "conclusion": "用户已定",
            "aliases": [],
            "open": "",
            "ongoing": false,
            "facts": [{
                "text": quote,
                "turns": ["T1"],
                "label": "用户定",
                "quote": quote,
                "section": "已定的"
            }]
        }]
    })
}

#[tokio::test]
async fn legacy_backlog_auto_recovers_replans_without_skipping_or_blocking_healthy_folders() {
    isolated(|db: Database| async move {
        let store = db.store().await;
        let ctx = make_context(db.wid, "/recovery", "JOB").await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        seed_workspace(&db, &store, &ctx, &fence).await;

        let cipher = Arc::new(WorkspaceCipher::from_root(&[42; 32], None).unwrap());
        let folders = vec![
            ("repo-unknown".into(), "b".into()),
            ("repo-sending".into(), "b".into()),
            ("repo-healthy".into(), "b".into()),
        ];
        let mut turns = HashMap::new();
        turns.insert(
            "repo-unknown".into(),
            vec![turn(123, "t-unk", "保留未知批次")],
        );
        turns.insert(
            "repo-sending".into(),
            vec![turn(124, "t-snd", "保留发送中批次")],
        );
        turns.insert(
            "repo-healthy".into(),
            vec![turn(125, "t-ok", "正常目录轮转")],
        );
        let organizer = LocalTestOrganizer::new(cipher.clone(), folders, turns);
        let state = app_state(db.wid, store.clone(), cipher.clone(), organizer);
        let scheduler = JOBS
            .iter()
            .find(|j| j.name == "library.matters")
            .unwrap()
            .run;
        let run = |phase| Run {
            state: state.clone(),
            context: ctx.clone(),
            fence: fence.clone(),
            phase,
            stop: CancellationToken::new(),
        };

        // Seed two production-shaped stuck local flights (unknown & sending).
        let now_ms = now(&state).unwrap();
        let make_stuck = |label: &str, end_at: i64, end_turn: &str| {
            let mut f = Flight {
                key: hash(label),
                external: false,
                started: now_ms - UNKNOWN_TIMEOUT_MS - 60_000,
                end: (end_at, end_turn.into()),
                source_hash: hash(&format!("src:{label}")),
                binding: Some(InputBinding {
                    author: "b".into(),
                    privacy: 0,
                    keys: vec!["bot:b".into()],
                    versions: hash("v"),
                    digest: hash("d"),
                }),
                ..Default::default()
            };
            f.park();
            f
        };
        let f_unk = make_stuck("old-unknown", 123, "t-unk");
        let f_snd = make_stuck("old-sending", 124, "t-snd");
        for (folder, flight, status) in [
            ("repo-unknown", &f_unk, "unknown"),
            ("repo-sending", &f_snd, "sending"),
        ] {
            db.seed_queries(
                &store,
                &ctx,
                &fence,
                [
                    sqlx::query(
                        "INSERT INTO app.matter_state
                           (wid,project_key,covered_until,covered_turn,failures,next_at,retry_until,retry_turn,last_error,last_success,inflight)
                         VALUES($1,$2,0,'',0,$3,0,'','整理结果待核实',1,$4)",
                    )
                    .bind(db.wid)
                    .bind(folder)
                    .bind(i64::MAX)
                    .bind(json!(flight)),
                    sqlx::query(
                        "INSERT INTO app.memory_model_results(wid,request,attempt,author,config,privacy,status,reply)
                         VALUES($1,$2,$3,'b',1,0,$4,NULL)",
                    )
                    .bind(db.wid)
                    .bind(&flight.key)
                    .bind(flight.started)
                    .bind(status),
                ],
            )
            .await;
        }

        // Tick 1 (post-deploy Recover): recovers both stuck rows AND dispatches healthy sibling in same pass.
        scheduler(run(Phase::Recover)).await.unwrap();

        let after_recover: Vec<(String, i64, String, i64, Value)> = sqlx::query_as(
            "SELECT project_key,covered_until,covered_turn,next_at,inflight
             FROM app.matter_state WHERE wid=$1 ORDER BY project_key",
        )
        .bind(db.wid)
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert_eq!(after_recover.len(), 3);
        assert_eq!(after_recover[0].0, "repo-healthy");
        assert_ne!(after_recover[0].4, json!({}));
        assert_eq!(after_recover[1].0, "repo-sending");
        assert_eq!((after_recover[1].1, after_recover[1].2.as_str()), (0, ""));
        assert_eq!(after_recover[1].4, json!({}));
        assert!(after_recover[1].3 >= now_ms + 55_000 && after_recover[1].3 < i64::MAX);
        assert_eq!(after_recover[2].0, "repo-unknown");
        assert_eq!((after_recover[2].1, after_recover[2].2.as_str()), (0, ""));
        assert_eq!(after_recover[2].4, json!({}));

        // Simulate backoff elapsed for recovered folders; re-plan from original covered.
        db.seed_queries(
            &store,
            &ctx,
            &fence,
            [sqlx::query(
                "UPDATE app.matter_state SET next_at=0
                 WHERE wid=$1 AND project_key IN ('repo-unknown','repo-sending')",
            )
            .bind(db.wid)],
        )
        .await;
        scheduler(run(Phase::Tick)).await.unwrap();

        let replanned: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT project_key, inflight->>'key', (inflight->>'started')::bigint
             FROM app.matter_state WHERE wid=$1 AND project_key IN ('repo-unknown','repo-sending')
             ORDER BY project_key",
        )
        .bind(db.wid)
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert_eq!(replanned.len(), 2);
        let (snd_new_key, snd_new_started) = (&replanned[0].1, replanned[0].2);
        let (unk_new_key, unk_new_started) = (&replanned[1].1, replanned[1].2);
        assert_ne!(snd_new_key, &f_snd.key);
        assert_ne!(unk_new_key, &f_unk.key);
        assert!(snd_new_started > f_snd.started);
        assert!(unk_new_started > f_unk.started);

        // Late receipt for old sending attempt is dropped without touching new attempt.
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
        let stale_reply = matter_reply("stale", "过期结果", "保留发送中批次");
        store
            .register_result(
                &ctx,
                &fence,
                &ModelReceipt {
                    id: &invoice,
                    bot: "b",
                    target: ModelTarget::Library(&f_snd.key, f_snd.started, &*cipher),
                    usage: Receipt {
                        status: "succeeded",
                        input: Some(5),
                        output: Some(5),
                        read: None,
                        write: None,
                    },
                    answer: Some(&stale_reply),
                },
            )
            .await
            .unwrap();

        // Deliver valid replies for the new replanned attempts.
        for (key, started, slug, title, quote) in [
            (
                unk_new_key,
                unk_new_started,
                "unk-ok",
                "未知已恢复",
                "保留未知批次",
            ),
            (
                snd_new_key,
                snd_new_started,
                "snd-ok",
                "发送已恢复",
                "保留发送中批次",
            ),
        ] {
            let reply = matter_reply(slug, title, quote);
            let encrypted = cipher
                .encrypt_json(
                    &json!({"id": key, "version": started, "author": "b", "result": reply}),
                )
                .unwrap();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            assert!(
                tx.set_library_model(key, started, "sending", None)
                    .await
                    .unwrap()
            );
            assert!(
                tx.set_library_model(key, started, "ready", Some(&encrypted))
                    .await
                    .unwrap()
            );
            tx.commit().await.unwrap();
        }

        scheduler(run(Phase::Tick)).await.unwrap();

        let done: Vec<(String, i64, String, Value)> = sqlx::query_as(
            "SELECT project_key,covered_until,covered_turn,inflight
             FROM app.matter_state WHERE wid=$1 AND project_key IN ('repo-unknown','repo-sending')
             ORDER BY project_key",
        )
        .bind(db.wid)
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert_eq!(
            done,
            vec![
                ("repo-sending".into(), 124, "t-snd".into(), json!({})),
                ("repo-unknown".into(), 123, "t-unk".into(), json!({})),
            ]
        );
        let pages: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.matter_pages WHERE wid=$1 AND project_key IN ('repo-unknown','repo-sending')",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(pages, 2);
    })
    .await;
}

#[tokio::test]
async fn future_half_hour_unknown_recovers_bounded_three_times_then_parks_without_skipping() {
    isolated(|db: Database| async move {
        let store = db.store().await;
        let ctx = make_context(db.wid, "/recovery", "JOB").await;
        let owner_ctx = make_context(db.wid, "/unknown", "GET").await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        seed_workspace(&db, &store, &ctx, &fence).await;

        let cipher = Arc::new(WorkspaceCipher::from_root(&[42; 32], None).unwrap());
        let mut turns = HashMap::new();
        turns.insert("repo".into(), vec![turn(123, "t1", "不能跳过的批次")]);
        let organizer =
            LocalTestOrganizer::new(cipher.clone(), vec![("repo".into(), "b".into())], turns);
        let state = app_state(db.wid, store.clone(), cipher, organizer);
        let scheduler = JOBS
            .iter()
            .find(|j| j.name == "library.matters")
            .unwrap()
            .run;
        let run = || Run {
            state: state.clone(),
            context: ctx.clone(),
            fence: fence.clone(),
            phase: Phase::Tick,
            stop: CancellationToken::new(),
        };

        let mut seen_keys = Vec::new();
        for round in 0..=MAX_UNKNOWN_RECOVERIES {
            // Dispatch fresh attempt.
            scheduler(run()).await.unwrap();
            let (key, started): (String, i64) = sqlx::query_as(
                "SELECT inflight->>'key', (inflight->>'started')::bigint
                 FROM app.matter_state WHERE wid=$1 AND project_key='repo'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert!(!seen_keys.contains(&key), "each replan must get a fresh key");
            seen_keys.push(key.clone());

            // Mark model attempt stuck in sending/unknown.
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            assert!(
                tx.set_library_model(&key, started, "sending", None)
                    .await
                    .unwrap()
            );
            if round % 2 == 0 {
                assert!(
                    tx.set_library_model(&key, started, "unknown", None)
                        .await
                        .unwrap()
                );
            }
            tx.commit().await.unwrap();

            // 10 seconds before half-hour: must NOT recover early.
            let almost = now(&state).unwrap() - (UNKNOWN_TIMEOUT_MS - 10_000);
            db.seed_queries(
                &store,
                &ctx,
                &fence,
                [
                    sqlx::query(
                        "UPDATE app.matter_state
                         SET next_at=0, inflight=jsonb_set(inflight,'{started}',to_jsonb($2::bigint))
                         WHERE wid=$1 AND project_key='repo'",
                    )
                    .bind(db.wid)
                    .bind(almost),
                    sqlx::query(
                        "UPDATE app.memory_model_results SET attempt=$2
                         WHERE wid=$1 AND request=$3 AND attempt=$4",
                    )
                    .bind(db.wid)
                    .bind(almost)
                    .bind(&key)
                    .bind(started),
                ],
            )
            .await;
            scheduler(run()).await.unwrap();
            let count_before: i64 =
                sqlx::query_scalar("SELECT count(*) FROM app.library_recoveries WHERE wid=$1")
                    .bind(db.wid)
                    .fetch_one(&db.admin)
                    .await
                    .unwrap();
            assert_eq!(count_before, round, "must not recover before 30 minutes");

            // Past half-hour deadline.
            let expired = now(&state).unwrap() - UNKNOWN_TIMEOUT_MS - 5_000;
            db.seed_queries(
                &store,
                &ctx,
                &fence,
                [
                    sqlx::query(
                        "UPDATE app.matter_state
                         SET next_at=0, inflight=jsonb_set(inflight,'{started}',to_jsonb($2::bigint))
                         WHERE wid=$1 AND project_key='repo'",
                    )
                    .bind(db.wid)
                    .bind(expired),
                    sqlx::query(
                        "UPDATE app.memory_model_results SET attempt=$2
                         WHERE wid=$1 AND request=$3 AND attempt=$4",
                    )
                    .bind(db.wid)
                    .bind(expired)
                    .bind(&key)
                    .bind(almost),
                ],
            )
            .await;
            scheduler(run()).await.unwrap();

            let (covered_until, next_at, inflight): (i64, i64, Value) = sqlx::query_as(
                "SELECT covered_until,next_at,inflight FROM app.matter_state
                 WHERE wid=$1 AND project_key='repo'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(covered_until, 0, "must never advance covered on unknown");

            if let Some(backoff) = unknown_recovery_backoff(round) {
                assert_eq!(inflight, json!({}), "round {round} should recover");
                assert!(next_at >= now(&state).unwrap() + backoff - 5_000);
                assert!(next_at < i64::MAX);
                db.seed_queries(
                    &store,
                    &ctx,
                    &fence,
                    [sqlx::query(
                        "UPDATE app.matter_state SET next_at=0 WHERE wid=$1 AND project_key='repo'",
                    )
                    .bind(db.wid)],
                )
                .await;
            } else {
                // Bound exhausted on 4th stuck attempt: parks cleanly for owner inspection.
                assert_eq!(next_at, i64::MAX);
                assert_eq!(inflight["unknown"], true);
                assert_eq!(inflight["key"], key);
            }
        }

        // Subsequent tick keeps exhausted flight parked without spinning.
        scheduler(run()).await.unwrap();
        let (audit_count, next_at, covered_until): (i64, i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM app.library_recoveries WHERE wid=$1), next_at, covered_until
             FROM app.matter_state WHERE wid=$1 AND project_key='repo'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(
            (audit_count, next_at, covered_until),
            (MAX_UNKNOWN_RECOVERIES, i64::MAX, 0)
        );

        // Exposed via /unknown for manual owner review.
        let svc = state.service::<Services>().unwrap();
        let mut read = store.read(&owner_ctx).await.unwrap();
        let source = svc.reader.catalog(&mut read).await.unwrap();
        let items = read
            .library_unknown(&source, now(&state).unwrap(), None)
            .await
            .unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["key"], seen_keys[3]);
    })
    .await;
}

#[tokio::test]
async fn parked_late_ready_reply_is_applied_while_partial_and_external_stay_untouched() {
    isolated(|db: Database| async move {
        let store = db.store().await;
        let ctx = make_context(db.wid, "/recovery", "JOB").await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        seed_workspace(&db, &store, &ctx, &fence).await;

        let cipher = Arc::new(WorkspaceCipher::from_root(&[42; 32], None).unwrap());
        let late_turn = turn(123, "t-late", "迟到回执仍应应用");
        let mut turns = HashMap::new();
        turns.insert("repo-late".into(), vec![late_turn.clone()]);
        turns.insert("repo-partial".into(), vec![turn(124, "t-part", "半写入不动")]);
        turns.insert("repo-ext".into(), vec![turn(125, "t-ext", "外部助手不动")]);
        let folders = vec![
            ("repo-late".into(), "b".into()),
            ("repo-partial".into(), "b".into()),
            ("repo-ext".into(), "b".into()),
        ];
        let organizer = LocalTestOrganizer::new(cipher.clone(), folders, turns);
        let state = app_state(db.wid, store.clone(), cipher.clone(), organizer);
        let scheduler = JOBS
            .iter()
            .find(|j| j.name == "library.matters")
            .unwrap()
            .run;
        let run = || Run {
            state: state.clone(),
            context: ctx.clone(),
            fence: fence.clone(),
            phase: Phase::Recover,
            stop: CancellationToken::new(),
        };

        let now_ms = now(&state).unwrap();
        let batch = Batch {
            project: "repo-late".into(),
            turns: vec![late_turn],
        };
        let mut f_late = Flight {
            key: hash("late-ready"),
            external: false,
            started: now_ms - UNKNOWN_TIMEOUT_MS - 60_000,
            end: (123, "t-late".into()),
            source_hash: source_hash("b", &batch),
            binding: Some(InputBinding {
                author: "b".into(),
                privacy: 0,
                keys: vec!["bot:b".into()],
                versions: hash("v"),
                digest: hash("d"),
            }),
            ..Default::default()
        };
        f_late.park();

        let mut f_partial = Flight {
            key: hash("partial-write"),
            external: false,
            started: now_ms - UNKNOWN_TIMEOUT_MS - 60_000,
            end: (124, "t-part".into()),
            offset: 1,
            result_hash: hash("committed-slice"),
            confirmed_at: Some(now_ms - UNKNOWN_TIMEOUT_MS - 30_000),
            binding: Some(InputBinding {
                author: "b".into(),
                privacy: 0,
                keys: vec!["bot:b".into()],
                versions: hash("v"),
                digest: hash("d"),
            }),
            ..Default::default()
        };
        f_partial.park();

        let mut f_ext = Flight {
            key: hash("external-parked"),
            external: true,
            started: now_ms - UNKNOWN_TIMEOUT_MS - 60_000,
            end: (125, "t-ext".into()),
            binding: Some(InputBinding {
                author: "b".into(),
                privacy: 0,
                keys: vec!["bot:b".into()],
                versions: hash("v"),
                digest: hash("d"),
            }),
            ..Default::default()
        };
        f_ext.park();

        let late_reply = matter_reply("late-ok", "迟到已落地", "迟到回执仍应应用");
        let encrypted = cipher
            .encrypt_json(&json!({
                "id": f_late.key,
                "version": f_late.started,
                "author": "b",
                "result": late_reply
            }))
            .unwrap();

        for (folder, flight, status, reply) in [
            ("repo-late", &f_late, "ready", Some(encrypted.as_str())),
            ("repo-partial", &f_partial, "unknown", None),
            ("repo-ext", &f_ext, "unknown", None),
        ] {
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
                    .bind(folder)
                    .bind(i64::MAX)
                    .bind(json!(flight)),
                    sqlx::query(
                        "INSERT INTO app.memory_model_results(wid,request,attempt,author,config,privacy,status,reply)
                         VALUES($1,$2,$3,'b',1,0,$4,$5)",
                    )
                    .bind(db.wid)
                    .bind(&flight.key)
                    .bind(flight.started)
                    .bind(status)
                    .bind(reply),
                ],
            )
            .await;
        }

        scheduler(run()).await.unwrap();

        let states: Vec<(String, i64, i64, Value)> = sqlx::query_as(
            "SELECT project_key,covered_until,next_at,inflight
             FROM app.matter_state WHERE wid=$1 ORDER BY project_key",
        )
        .bind(db.wid)
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert_eq!(states[0].0, "repo-ext");
        assert_eq!(states[0].1, 0);
        assert_eq!(states[0].2, i64::MAX);
        assert_eq!(states[0].3["key"], f_ext.key);

        assert_eq!(states[1].0, "repo-late");
        assert_eq!(states[1].1, 123);
        assert_eq!(states[1].3, json!({}));

        assert_eq!(states[2].0, "repo-partial");
        assert_eq!(states[2].1, 0);
        assert_eq!(states[2].2, i64::MAX);
        assert_eq!(states[2].3["key"], f_partial.key);

        let (audit_count, late_pages): (i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM app.library_recoveries WHERE wid=$1),
                    (SELECT count(*) FROM app.matter_pages WHERE wid=$1 AND project_key='repo-late')",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!((audit_count, late_pages), (0, 1));
    })
    .await;
}
