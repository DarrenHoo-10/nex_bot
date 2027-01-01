//! W owns the admission checks and the actual D26/D27 adapters.
use super::*;
use crate::http::jobs::{Job, Owner, Run, Schedule, Stop};
use core_domain::domains::{
    external_bots::organizer as desk,
    library::{
        self as lib,
        work::{self, Answer},
    },
    memory::{self as mem, MemoryPorts, Reply, Work},
    models::network::Network,
};
use core_store::{
    Store, WriteTx,
    domains::{
        cli_sessions::OrganizerTurns,
        memory::{LibraryBridge, LibraryGate, LibraryGrant, WorkspaceMemory, organizer},
        runtime::bridge::{Organizers, Workspace},
    },
    postgres::{PgRead, PgWrite},
};
use domains::{library, memory};
use serde_json::{Value, json};
use std::sync::{
    RwLock,
    atomic::{AtomicUsize, Ordering},
};
use tokio::time::Instant;

mod dispatch;
use dispatch::Model;
pub(crate) use dispatch::shared as platform_jobs;
const OWNER: &str = "local-owner";
pub(super) const JOBS: &[Job] = &[Job {
    name: "knowledge.model",
    owner: Owner::Workspace,
    schedule: Schedule::LongDue,
    stop: Stop::Drain(http::DRAIN_TIMEOUT),
    wake_topics: &[],
    run: |r| Box::pin(dispatch::pump(r)),
}];

struct Gate;
impl LibraryGate for Gate {
    fn verify(&self, ctx: &WorkspaceContext) -> Result<LibraryGrant> {
        // User authentication is by G's signed grant. LibraryBridge also
        // checks stock_finance_sessions inside each read/write transaction.
        // D24 validates the live socket, generation and group scope before
        // admitting a device; its projection excludes private sources.
        match ctx.principal() {
            Principal::User(id) if id == OWNER && ctx.session().is_some() => {}
            Principal::Job(name) if name == "workspace" => {}
            Principal::Device(id) | Principal::ExternalBot(id) if !id.is_empty() => {}
            _ => return Err(CoreError::Forbidden),
        }
        Ok(LibraryGrant {
            owner: OWNER.into(),
            finance: core_domain::domains::identity::finance_capability_scope(ctx).is_some(),
            public_group: false,
        })
    }
}

#[derive(Clone)]
struct Retrieval {
    store: PgStore,
    job: WorkspaceContext,
    cipher: Arc<WorkspaceCipher>,
    allow_local: bool,
}
impl Retrieval {
    async fn load(&self, source: &'static str) -> Result<memory::Providers> {
        let mut tx = self.store.read(&self.job).await?;
        let providers =
            memory::Providers::configured(&mut tx, OWNER, &self.cipher, self.allow_local).await?;
        drop(tx);
        Ok(providers.measured(&self.store, &self.job, "", source))
    }
}
impl lib::Retrieval for Retrieval {
    fn lexical(&self, q: &str, fields: &[(&str, &str)], weight: u8) -> Vec<usize> {
        mem::lexical(q, fields, weight)
            .into_iter()
            .map(|(i, _)| i)
            .collect()
    }
    fn similarity(&self, q: &lib::Vector, bytes: &[u8]) -> Option<f64> {
        // D26 selects rows with the same model and dimension as this query.
        mem::similarity(&q.values, bytes)
    }
    fn embed<'a>(&'a self, texts: &'a [String]) -> lib::Reply<'a, Option<Vec<lib::Vector>>> {
        Box::pin(async move { lib::Retrieval::embed(&self.load("library").await?, texts).await })
    }
    fn embed_index<'a>(&'a self, texts: &'a [String]) -> lib::Reply<'a, Option<Vec<lib::Vector>>> {
        Box::pin(
            async move { lib::Retrieval::embed(&self.load("library_index").await?, texts).await },
        )
    }
    fn rerank<'a>(&'a self, q: &'a str, texts: &'a [String]) -> lib::Reply<'a, Option<Vec<f64>>> {
        Box::pin(async move {
            lib::Retrieval::rerank(&self.load("library_search").await?, q, texts).await
        })
    }
}
struct Local {
    window: Arc<AtomicUsize>,
    turns: OrganizerTurns,
    cipher: Arc<WorkspaceCipher>,
}
impl work::Organizer<PgWrite> for Local {
    fn organized(&self, _: &str) -> bool {
        false
    }
    fn window(&self, _: &str) -> usize {
        self.window.load(Ordering::Acquire)
    }
    fn inbox<'a>(&'a self, _: &'a mut PgWrite, _: work::Request<'a>) -> lib::Reply<'a, Answer> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
    fn model<'a>(&'a self, tx: &'a mut PgWrite, r: work::Request<'a>) -> lib::Reply<'a, Answer> {
        Box::pin(tx.queue_library_model(r))
    }
    fn receipt<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: bool) -> lib::Reply<'a, Answer> {
        // A key without a flight version cannot authorize a model reply.
        Box::pin(async { Err(CoreError::Conflict) })
    }
    fn receipt_for<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        f: &'a work::Flight,
    ) -> lib::Reply<'a, Answer> {
        Box::pin(tx.library_model_reply(&self.cipher, f))
    }
    fn turns<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        c: &'a work::Cursor,
    ) -> lib::Reply<'a, Option<work::Batch>> {
        self.turns.turns(tx, c)
    }
    fn read_turns<'a>(
        &'a self,
        tx: &'a mut PgRead,
        c: &'a work::Cursor,
    ) -> lib::Reply<'a, Option<work::Batch>> {
        self.turns.read_turns(tx, c)
    }
    fn folders<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        after: &'a str,
        limit: i64,
    ) -> lib::Reply<'a, Vec<(String, String)>> {
        Box::pin(tx.memory_folders(after, limit))
    }
}
pub(super) struct Dispatch {
    window: Arc<AtomicUsize>,
    model: Arc<Model>,
    sources: library::LibrarySources,
    selected: Arc<RwLock<Option<String>>>,
}
impl Dispatch {
    async fn refresh(&self, store: &PgStore, ctx: &WorkspaceContext) -> Result<bool> {
        let mut tx = store.read(ctx).await?;
        let current = tx
            .selected_memory_organizer()
            .await?
            .filter(|bot| !memory_admin::dedicated(ctx.wid(), bot));
        let settings = tx.memory_settings(OWNER).await?;
        let platform = memory_admin::window();
        let paused = settings["memoryModelSource"] == "platform" && platform.is_none();
        let window = dispatch::window(&mut tx, &settings, platform).await?;
        let window = window.min(if settings["memoryModelSource"] == "platform" {
            memory_admin::tuning().0 * 2
        } else {
            24_000
        });
        self.window.store(window, Ordering::Release);
        *self.selected.write().map_err(|_| CoreError::Internal)? = current;
        Ok(!paused && settings["enabled"] == 1)
    }
}

pub(super) async fn install(
    state: http::AppState,
    origin: String,
    job: WorkspaceContext,
    auth: Arc<WorkspaceAuth>,
) -> Result<http::AppState> {
    let ws = state.service::<Arc<Workspace>>()?;
    let store = state.store()?.clone();
    let cipher = ws.cipher.clone();
    let protection = state.service::<core_store::domains::identity::protection::ProtectionLog>()?;
    let directory = std::env::var_os("CORE_MEMORY_JOURNAL_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            protection
                .workspace_directory(auth.wid)
                .map(std::path::Path::to_path_buf)
        })
        .filter(|p| p.is_absolute())
        .ok_or(CoreError::Invalid)?;
    let journal = directory.join(format!("forget-{}.json.enc", auth.wid));
    let retrieval = Retrieval {
        store: store.clone(),
        job: job.clone(),
        cipher: cipher.clone(),
        allow_local: false,
    };
    let bridge = LibraryBridge {
        wid: auth.wid,
        gate: Arc::new(Gate),
    };
    let services = |reader: Box<dyn lib::Sources<PgRead>>,
                    memory: Box<dyn lib::MemoryWrite<PgWrite>>| {
        library::Services {
            reader,
            memory,
            retrieval: Box::new(retrieval.clone()),
            cipher: cipher.clone(),
            reminders: Box::new(WorkspaceMemory),
            publisher: Box::new(WorkspaceMemory),
        }
    };
    let state = library::Services::install(
        state,
        Some(services(Box::new(bridge.clone()), Box::new(bridge.clone()))),
    );
    let window = Arc::new(AtomicUsize::new(0));
    let local = Arc::new(library::Workers(Box::new(Local {
        window: window.clone(),
        turns: OrganizerTurns::new(cipher.clone()),
        cipher: cipher.clone(),
    })));
    let selected = Arc::new(RwLock::new(None::<String>));
    let active = selected.clone();
    let pick = Arc::new(move |_: &str| active.read().ok()?.clone());
    let remote =
        organizer::d22::LibraryOrganizer::bind(bridge, pick.clone(), |reader, memory, route| {
            Box::new(library::LibrarySources::new(
                Arc::new(services(reader, memory)),
                local.clone(),
                move |lane| route(lane),
            ))
        })
        .ok_or(CoreError::MissingService)?;
    let sources = library::LibrarySources::new(state.service()?, local, move |lane| pick(lane));
    let organizers = Arc::new(Organizers {
        memory: Box::new(organizer::MemorySource {
            access: Arc::new(WorkspaceMemory),
        }),
        library: Box::new(remote),
    });
    let mut runtime = ws.bridge();
    runtime.organizers = Some(organizers.clone());
    let named = job_context_for(&auth, desk::JOB).await?;
    let state = external::install(
        state.with_service(domains::external_bots::OrganizerAuthorization(named)),
        origin,
        organizers,
    )?;
    let workers = sources.workers(state.service()?);
    let state = state.with_service(memory_admin::Reader(job.clone()));
    let model = Arc::new(Model::new(
        store,
        job,
        state.service::<core_domain::domains::vault::VaultKey>()?,
        cipher.clone(),
        Network::Public {
            exceptions: ws.allowed_private_model_hosts.clone(),
        },
    ));
    let config = memory::Config {
        cipher,
        zone: Arc::new(core_domain::zone::Zone::parse(&ws.zone)?),
        journal_state: Default::default(),
        allow_local: false,
        journal,
        ports: Arc::new(organizer::Organized {
            model: model.clone(),
            queue: Arc::new(organizer::d22::Queue {
                runtime: Arc::new(runtime),
                access: Arc::new(WorkspaceMemory),
            }),
        }),
        erasers: Some(Arc::new(WorkspaceMemory)),
        chat: Some(ws.as_ref().clone()),
    };
    let (state, _) = memory::install(state, config);
    let state = state.with_service(workers).with_service(Dispatch {
        model,
        window,
        sources,
        selected,
    });
    platform_jobs::register(&state.service::<Dispatch>()?);
    Ok(state)
}

// Must finish under the active lease before either the HTTP server or a
// worker can read a database restored from an earlier backup.
pub(super) async fn recover(state: &http::AppState) -> Result<()> {
    let cfg = state.service::<memory::Config>()?;
    let parent = cfg.journal.parent().ok_or(CoreError::Invalid)?;
    let create = std::fs::DirBuilder::new();
    #[cfg(unix)]
    let create = {
        use std::os::unix::fs::DirBuilderExt;
        let mut private = create;
        private.mode(0o700);
        private
    };
    match create.create(parent) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(CoreError::MissingService),
    }
    let private = |meta: &std::fs::Metadata| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            meta.permissions().mode() & 0o077 == 0
        }
        #[cfg(not(unix))]
        {
            let _ = meta;
            true
        }
    };
    let dir = parent
        .symlink_metadata()
        .map_err(|_| CoreError::MissingService)?;
    if !dir.is_dir() || !private(&dir) || dir.permissions().readonly() {
        return Err(CoreError::Forbidden);
    }
    match cfg.journal.symlink_metadata() {
        Ok(meta) if meta.is_file() && private(&meta) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        _ => return Err(CoreError::Forbidden),
    }
    let auth = state.service::<http::jobs::Authorization>()?;
    let store = state.store()?;
    let ctx = &auth.0;
    let fence = ctx
        .claim(
            store,
            &Call {
                deadline: Instant::now() + Duration::from_secs(2),
                cancel: store.revoked(),
            },
        )
        .await?;
    memory::recover(store, ctx, &fence, &cfg).await?;
    store.renew_current().await?;
    state
        .service::<Dispatch>()?
        .refresh(store, ctx)
        .await
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, http::StatusCode, routing::post};
    use core_domain::access::SignedEnvelope;
    use core_store::postgres::fixture::{call, isolated};
    use core_wire::internal::{ROUTE_VERSION, RouteEnvelope};
    use std::sync::atomic::AtomicBool;

    struct JobAuth(Uuid);
    impl GrantVerifier for JobAuth {
        async fn verify(&self, request: Verification<'_>, _: &Call) -> Result<Grant> {
            if request.signed.signature != b"fixture" {
                return Err(CoreError::Unauthorized);
            }
            Ok(request.grant(
                RouteTarget {
                    wid: self.0,
                    target: Target::Workspace,
                },
                Principal::Job("workspace".into()),
                Default::default(),
                1,
                None,
            ))
        }
    }

    async fn job_ctx(wid: Uuid) -> WorkspaceContext {
        let raw = serde_json::to_vec(&RouteEnvelope {
            version: ROUTE_VERSION,
            wid,
            target: Target::Workspace,
            route: "JOB /library".into(),
            session_id: None,
            session_version: None,
            cut_epoch: 1,
            request_id: Uuid::new_v4(),
            deadline: i64::MAX,
            nonce: "fixture".into(),
        })
        .unwrap();
        JobAuth(wid)
            .check(
                SignedEnvelope {
                    raw: &raw,
                    signature: b"fixture",
                },
                "JOB",
                RouteId("/library"),
                &call(),
            )
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn durable_callback_accepts_one_answer_and_rechecks_consent() {
        use core_store::domains::{
            memory::attempts::Claim,
            models::{Receipt, Reservation},
        };
        isolated(|db| async move {
            let store = db.store().await;
            let job = job_ctx(db.wid).await;
            let fence = job.claim(&store, &call()).await.unwrap();
            db.seed(
                &store,
                &job,
                &fence,
                "
              INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
              INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
              INSERT INTO app.workspace_memory_settings(wid,id,enabled,version,memory_model_source)
               VALUES(app.current_wid(),1,1,1,'platform');",
            )
            .await;
            let claim = || Claim {
                id: "sample",
                lane: "memory",
                source: "batch",
                version: 0,
                bot: "bot",
                config: 1,
                fingerprint: "source",
                executor: "muse",
                profile: Some(1),
                worker_key: Some("fixture"),
                estimate: 100,
                due: mem::now() + 60_000,
            };
            let mut tx = store.write(&job, &fence).await.unwrap();
            assert!(matches!(
                tx.claim_knowledge(claim()).await,
                Err(CoreError::Conflict)
            ));
            drop(tx);
            db.seed(
                &store,
                &job,
                &fence,
                "UPDATE app.workspace_memory_settings SET allow_platform_muse=true WHERE id=1",
            )
            .await;
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.claim_knowledge(claim()).await.unwrap();
            assert!(
                tx.reserve_memory_usage(
                    Reservation {
                        request: "sample",
                        bot: "bot",
                        task: None,
                        conversation: None,
                        purpose: "topic",
                        model: "Muse",
                        tokens: 100
                    },
                    Some(("fixture", 1))
                )
                .await
                .unwrap()
            );
            tx.commit().await.unwrap();
            // Restore may win the race with the independent usage sweeper.
            db.seed(
                &store,
                &job,
                &fence,
                "UPDATE app.assistant_usage SET owner_boot=gen_random_uuid() WHERE id='sample'",
            )
            .await;
            // A settings save between dispatch and callback preserves this grant.
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.save_memory_settings(OWNER, &json!({"version":1,"enabled":true}))
                .await
                .unwrap();
            tx.commit().await.unwrap();
            let receipt = || Receipt {
                status: "succeeded",
                input: None,
                output: None,
                read: None,
                write: None,
            };
            let mut tx = store.write(&job, &fence).await.unwrap();
            assert!(
                tx.receive_knowledge("sample", receipt(), "sealed", "same")
                    .await
                    .unwrap()
            );
            tx.commit().await.unwrap();
            let mut tx = store.write(&job, &fence).await.unwrap();
            assert!(
                !tx.receive_knowledge("sample", receipt(), "other ciphertext", "same")
                    .await
                    .unwrap()
            );
            assert!(matches!(
                tx.receive_knowledge("sample", receipt(), "different", "changed")
                    .await,
                Err(CoreError::Conflict)
            ));
            drop(tx);
            let mut read = store.read(&job).await.unwrap();
            let active = read.next_knowledge_attempt().await.unwrap().unwrap();
            assert_eq!(active["envelope"], "sealed");
            let stats = read
                .knowledge_backlog(Some(0), mem::now() + 1)
                .await
                .unwrap();
            assert_eq!(stats["executors"][0]["total"], 1);
            assert_eq!(stats["executors"][0]["callSucceeded"], 1);
            assert_eq!(stats["executors"][0]["completed"], 0);
            assert!(
                read.muse_callback_state("sample", "other-worker")
                    .await
                    .unwrap()
                    .is_none()
            );
            let previous = read
                .muse_callback_state("sample", "fixture")
                .await
                .unwrap()
                .unwrap();
            assert!(previous.get("envelope").is_none());
            assert_eq!(previous["reply_digest"], "same");
            drop(read);
            let mut tx = store.write(&job, &fence).await.unwrap();
            for _ in 0..8 {
                tx.defer_knowledge_commit("sample").await.unwrap();
            }
            tx.commit().await.unwrap();
            let mut tx = store.write(&job, &fence).await.unwrap();
            assert!(tx.next_knowledge_attempt().await.unwrap().is_none());
            assert_eq!(tx.replan_knowledge(mem::now()).await.unwrap(), 1);
            assert_eq!(
                tx.next_knowledge_attempt().await.unwrap().unwrap()["envelope"],
                "sealed"
            );
            tx.commit().await.unwrap();
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.save_memory_settings(
                OWNER,
                &json!({"version":2,"enabled":true,"allowPlatformMuse":false}),
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.save_memory_settings(
                OWNER,
                &json!({"version":3,"enabled":true,"allowPlatformMuse":true}),
            )
            .await
            .unwrap();
            assert!(
                tx.muse_callback_state("sample", "fixture")
                    .await
                    .unwrap()
                    .is_none()
            );
            assert_eq!(
                tx.next_knowledge_attempt().await.unwrap().unwrap()["revoked"],
                true
            );
            tx.settle_revoked_knowledge("sample").await.unwrap();
            tx.commit().await.unwrap();
            assert!(
                store
                    .read(&job)
                    .await
                    .unwrap()
                    .next_knowledge_attempt()
                    .await
                    .unwrap()
                    .is_none()
            );
        })
        .await;
    }

    #[tokio::test]
    async fn memory_authorization_is_scoped_and_does_not_revive_on_reenable() {
        use core_store::domains::{memory::attempts::Claim, models::Receipt};
        isolated(|db| async move {
            let store = db.store().await;
            let job = job_ctx(db.wid).await;
            let fence = job.claim(&store, &call()).await.unwrap();
            db.seed(&store,&job,&fence,"
              INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
              INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
              INSERT INTO app.workspace_memory_settings(wid,id,enabled,version,memory_model_source,allow_platform_muse)
              VALUES(app.current_wid(),1,1,1,'platform',true);").await;
            let mut tx=store.write(&job,&fence).await.unwrap();
            for (id,executor) in [("model","platform"),("desk","muse")] {
                tx.claim_knowledge(Claim {
                    id,lane:"library",source:id,version:1,bot:"bot",config:1,
                    fingerprint:"source",executor,profile:Some(1),
                    worker_key:(executor=="muse").then_some("worker"),
                    estimate:100,due:mem::now()+60000,
                }).await.unwrap();
            }
            tx.save_memory_settings(OWNER,&json!({"version":1,"enabled":true,"allowPlatformMuse":false})).await.unwrap();
            let revoked=tx.next_knowledge_attempt().await.unwrap().unwrap();
            assert_eq!(revoked["id"],"desk");
            assert_eq!(revoked["revoked"],true);
            tx.settle_revoked_knowledge("desk").await.unwrap();
            assert!(tx.next_knowledge_attempt().await.unwrap().is_none());
            for (version,enabled) in [(2,false),(3,true)] {
                tx.save_memory_settings(OWNER,&json!({"version":version,"enabled":enabled})).await.unwrap();
            }
            let revoked=tx.next_knowledge_attempt().await.unwrap().unwrap();
            assert_eq!(revoked["id"],"model");
            assert_eq!(revoked["revoked"],true);
            let reply=Receipt {status:"succeeded",input:None,output:None,read:None,write:None};
            assert!(matches!(tx.receive_knowledge("model",reply,"sealed","hash").await,Err(CoreError::Conflict)));
            tx.commit().await.unwrap();
        }).await;
    }

    #[tokio::test]
    async fn knowledge_retrieval_measures_library_search_and_index_calls() {
        isolated(|db| async move {
            let store = db.store().await;
            let job = job_ctx(db.wid).await;
            let fence = job.claim(&store, &call()).await.unwrap();
            let fail_rerank = Arc::new(AtomicBool::new(false));
            let fail_flag = fail_rerank.clone();

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let app = Router::new()
                .route(
                    "/embeddings",
                    post(|Json(v): Json<Value>| async move {
                        let n = v["input"].as_array().map_or(0, Vec::len);
                        let data: Vec<Value> = (0..n)
                            .map(|i| json!({"index": i, "embedding": [1.0, 0.0]}))
                            .collect();
                        Json(json!({"data": data, "usage": {"prompt_tokens": (n as i64) * 5}}))
                    }),
                )
                .route(
                    "/rerank",
                    post(move |Json(v): Json<Value>| {
                        let fail_flag = fail_flag.clone();
                        async move {
                            if fail_flag.load(Ordering::Acquire) {
                                return (StatusCode::BAD_GATEWAY, Json(json!({"error": "down"})));
                            }
                            let n = v["documents"].as_array().map_or(0, Vec::len);
                            let results: Vec<Value> = (0..n)
                                .map(|i| json!({"index": i, "relevance_score": 0.8}))
                                .collect();
                            (
                                StatusCode::OK,
                                Json(json!({
                                    "results": results,
                                    "usage": {"total_tokens": 23}
                                })),
                            )
                        }
                    }),
                );
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                     INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.memory_retrieval_settings
                       (wid, kind, enabled, format, base_url, model, dimensions, version, updated_at)
                     VALUES
                       (app.current_wid(), 'embedding', 1, NULL, '{url}', 'lib-embed', 2, 1, 1),
                       (app.current_wid(), 'rerank', 1, 'cohere', '{url}', 'lib-rerank', NULL, 1, 1)"
                ),
            )
            .await;

            let cipher = Arc::new(WorkspaceCipher::from_workspace_key(&[11; 32]).unwrap());
            let shared = Retrieval {
                store: store.clone(),
                job: job.clone(),
                cipher: cipher.clone(),
                allow_local: true,
            };

            // 1. Library search embed (1 text) + rerank success + rerank failure.
            let vecs = lib::Retrieval::embed(&shared, &["检索关键词".into()])
                .await
                .unwrap()
                .unwrap();
            assert_eq!(vecs.len(), 1);
            let scores = lib::Retrieval::rerank(&shared, "检索关键词", &["文档一".into()])
                .await
                .unwrap()
                .unwrap();
            assert_eq!(scores.len(), 1);
            fail_rerank.store(true, Ordering::Release);
            assert!(
                lib::Retrieval::rerank(&shared, "检索关键词", &["文档一".into()])
                    .await
                    .is_err()
            );

            // 2. Background indexing embed (10 lines -> 2 chunks of 8 + 2).
            let lines: Vec<String> = (0..10).map(|i| format!("知识库段落 {i}")).collect();
            let indexed = lib::Retrieval::embed_index(&shared, &lines)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(indexed.len(), 10);

            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let count: i64 = sqlx::query_scalar(
                    "SELECT count(*)::bigint FROM app.assistant_usage WHERE wid = $1",
                )
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
                if count >= 5 {
                    break;
                }
                assert!(Instant::now() < deadline, "expected 5 rows, saw {count}");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;

            let rows: Vec<(
                String,
                String,
                String,
                String,
                Option<String>,
                i64,
                bool,
                Option<i64>,
            )> = sqlx::query_as(
                "SELECT bot_id, purpose, provider_source, call_source, task_id, input_tokens, degraded, duration_ms
                 FROM app.assistant_usage
                 WHERE wid = $1
                 ORDER BY purpose, call_source, input_tokens DESC",
            )
            .bind(db.wid)
            .fetch_all(&db.admin)
            .await
            .unwrap();
            assert_eq!(rows.len(), 5);
            // embed / library (1 text = 5 tokens, recall -> task_id IS NOT NULL)
            assert_eq!(rows[0].0, "workspace");
            assert_eq!(rows[0].1, "embed");
            assert_eq!(rows[0].2, "custom");
            assert_eq!(rows[0].3, "library");
            assert!(rows[0].4.as_deref().is_some_and(|t| t.starts_with("library:")));
            assert_eq!(rows[0].5, 5);
            assert!(!rows[0].6);
            assert!(rows[0].7.is_some_and(|d| d >= 0));
            // embed / library_index (2 batches: 8*5=40 and 2*5=10, background -> task_id IS NULL)
            assert_eq!((rows[1].3.as_str(), rows[1].4.as_deref(), rows[1].5, rows[1].6), ("library_index", None, 40, false));
            assert_eq!((rows[2].3.as_str(), rows[2].4.as_deref(), rows[2].5, rows[2].6), ("library_index", None, 10, false));
            // rerank / library_search (1 succeeded 23 tokens + 1 failed 0 tokens degraded=true)
            assert_eq!((rows[3].3.as_str(), rows[3].5, rows[3].6), ("library_search", 23, false));
            assert!(rows[3].4.as_deref().is_some_and(|t| t.starts_with("library_search:")));
            assert_eq!((rows[4].3.as_str(), rows[4].5, rows[4].6), ("library_search", 0, true));
            assert!(rows[4].4.as_deref().is_some_and(|t| t.starts_with("library_search:")));

            // Never persist raw query or page text.
            let leaked: i64 = sqlx::query_scalar(
                "SELECT count(*)::bigint FROM app.assistant_usage u
                 WHERE u.wid = $1
                   AND (to_jsonb(u)::text LIKE '%检索关键词%' OR to_jsonb(u)::text LIKE '%知识库段落%')",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(leaked, 0);

            server.abort();
        })
        .await;
    }
}
