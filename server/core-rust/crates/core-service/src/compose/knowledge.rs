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
const OWNER: &str = "local-owner";
pub(super) const JOBS: &[Job] = &[Job {
    name: "knowledge.model",
    owner: Owner::Workspace,
    schedule: Schedule::Due,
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
}
impl Retrieval {
    async fn load(&self) -> Result<memory::Providers> {
        let mut tx = self.store.read(&self.job).await?;
        memory::Providers::configured(&mut tx, OWNER, &self.cipher, false).await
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
        Box::pin(async move { lib::Retrieval::embed(&self.load().await?, texts).await })
    }
    fn rerank<'a>(&'a self, q: &'a str, texts: &'a [String]) -> lib::Reply<'a, Option<Vec<f64>>> {
        Box::pin(async move { lib::Retrieval::rerank(&self.load().await?, q, texts).await })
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
    async fn refresh(&self, store: &PgStore, ctx: &WorkspaceContext) -> Result<()> {
        let mut tx = store.read(ctx).await?;
        let current = tx.selected_memory_organizer().await?;
        let window = dispatch::window(&mut tx).await?;
        self.window.store(window, Ordering::Release);
        *self.selected.write().map_err(|_| CoreError::Internal)? = current;
        Ok(())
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
    let model = Arc::new(Model::new(
        store,
        job,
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
    Ok(state.with_service(workers).with_service(Dispatch {
        model,
        window,
        sources,
        selected,
    }))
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
    state.service::<Dispatch>()?.refresh(store, ctx).await
}
