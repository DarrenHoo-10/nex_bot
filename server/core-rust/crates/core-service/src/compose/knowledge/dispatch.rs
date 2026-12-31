use super::super::summary::knowledge;
use super::*;
use core_domain::{
    access::WriteFence,
    domains::models::{Bot, ModelConfig},
    legacy_digest::canonical,
};
use core_store::{
    ReadTx,
    domains::{
        memory::{ModelReceipt, ModelTarget},
        models::Reservation,
    },
    postgres::PgTx,
};
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) struct Model {
    store: PgStore,
    job: WorkspaceContext,
    cipher: Arc<WorkspaceCipher>,
    network: Network,
    library_first: AtomicBool,
}
enum Target {
    Memory(Work),
    Library(String, i64),
    Reflect(Vec<Value>),
}
struct Request {
    bot: String,
    target: Target,
    purpose: String,
    instruction: String,
    content: String,
    settings: Value,
}

fn selections(settings: &Value) -> impl Iterator<Item = Value> + '_ {
    [
        ("model", "modelConnectionId"),
        ("fallbackModel", "fallbackConnectionId"),
    ]
    .into_iter()
    .filter_map(move |(field, link)| {
        let name = mem::string(settings, field);
        if name.is_empty() {
            return (field == "model").then(|| json!({}));
        }
        let mut input = json!({"model":name});
        if settings[link].is_string() {
            input["connectionId"] = settings[link].clone();
        }
        Some(input)
    })
}

// A sizing hint only. Resolve version, permissions and actual limits again
// in the write transaction before any paid call. No API key needs opening here.
pub(super) async fn window(
    tx: &mut PgRead,
    settings: &Value,
    platform: Option<usize>,
) -> Result<usize> {
    use core_domain::domains::models::{Use, limits::Scope};
    if settings["enabled"] != 1 {
        return Ok(0);
    }
    if settings["memoryModelSource"] == "platform" {
        return Ok(platform.unwrap_or_else(|| {
            if settings["organizerBotId"].is_string() {
                8192
            } else {
                0
            }
        }));
    }
    let book = tx.selection_book(None).await?;
    let mut available = None::<usize>;
    for input in selections(settings) {
        let Ok(entry) = book.resolve(
            &Bot {
                id: "",
                connection: None,
                external: false,
            },
            Use::Input(&input),
        ) else {
            continue;
        };
        let s = entry.selection;
        let limits = tx
            .model_limits(
                &Scope {
                    provider: s.provider,
                    endpoint: s.endpoint,
                    model: s.model,
                },
                None,
            )
            .await?;
        if let Some(n) = limits["contextWindow"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
        {
            available = Some(available.map_or(n, |old| old.min(n)));
        }
    }
    // A selected external organizer can still work without a model.
    Ok(
        available.unwrap_or(if settings["organizerBotId"].is_string() {
            8192
        } else {
            0
        }),
    )
}

impl Model {
    pub(super) fn new(
        store: PgStore,
        job: WorkspaceContext,
        cipher: Arc<WorkspaceCipher>,
        network: Network,
    ) -> Self {
        Self {
            store,
            job,
            cipher,
            network,
            library_first: AtomicBool::new(false),
        }
    }
    async fn config<M: Send>(&self, tx: &mut PgTx<M>, req: &Request) -> Result<ModelConfig> {
        if !tx.memory_search_allowed(&req.bot).await?
            || tx.memory_settings(OWNER).await? != req.settings
        {
            return Err(CoreError::Forbidden);
        }
        if req.settings["memoryModelSource"] == "platform" {
            // Never fall through to the user's chat credentials on a platform outage.
            return memory_admin::model().map_err(|_| CoreError::Busy);
        }
        // The memory model belongs to the workspace. Do not silently pick
        // an assistant's per-chat override with a matching model name.
        let bot = Bot {
            id: "",
            connection: None,
            external: false,
        };
        let mut failure = CoreError::MissingService;
        for input in selections(&req.settings) {
            match tx.task_model(&self.cipher, &bot, None, Some(&input)).await {
                Ok(c) => return Ok(c),
                Err(e @ CoreError::Legacy { status: 400, .. }) => failure = e,
                Err(e) => return Err(e),
            }
        }
        Err(failure)
    }
    async fn valid(&self, tx: &mut PgWrite, req: &Request) -> Result<bool> {
        if !tx.memory_search_allowed(&req.bot).await?
            || tx.memory_settings(OWNER).await? != req.settings
        {
            return Ok(false);
        }
        match &req.target {
            Target::Memory(work) => {
                Ok(tx
                    .memory_model_input(&work.id, false)
                    .await?
                    .is_some_and(|live| {
                        live.bot == work.bot && live.kind == work.kind && live.input == work.input
                    }))
            }
            Target::Library(key, version) => Ok(tx
                .library_model_attempt(&req.bot, key, *version)
                .await?
                .is_some()),
            Target::Reflect(facts) => {
                let ids: Vec<String> = facts
                    .iter()
                    .filter_map(|v| {
                        v["ref"]
                            .as_str()?
                            .strip_prefix("personal:")
                            .map(str::to_owned)
                    })
                    .collect();
                if ids.is_empty() || ids.len() != facts.len() {
                    return Ok(false);
                }
                let reader = mem::Reader {
                    owner: OWNER,
                    bot: &req.bot,
                    public: false,
                    search_allowed: true,
                };
                let rows = tx
                    .memory_rows(
                        &reader,
                        mem::Pool::Memory,
                        &mem::Filter {
                            ids: &ids,
                            exact: true,
                            ..Default::default()
                        },
                        20,
                    )
                    .await?;
                Ok(facts.iter().all(|v| {
                    rows.iter().any(|r| {
                        r.reference() == v["ref"]
                            && v["text"] == r.content
                            && v["updatedAt"] == r.updated
                    })
                }))
            }
        }
    }
    async fn prepare(&self, req: &Request) -> Result<(ModelConfig, knowledge::Prepared)> {
        let data: Value = serde_json::from_str(&req.content).map_err(|_| CoreError::Invalid)?;
        mem::validate_outbound(&data)?;
        let cfg = self
            .config(&mut self.store.read(&self.job).await?, req)
            .await?;
        let public = Network::Public {
            exceptions: Vec::new(),
        };
        let network = if req.settings["memoryModelSource"] == "platform" {
            &public
        } else {
            &self.network
        };
        let send = knowledge::prepare(&cfg, network, &req.instruction, &req.content).await?;
        Ok((cfg, send))
    }
    async fn execute(
        &self,
        req: Request,
        fence: &WriteFence,
        run: Option<&Run>,
    ) -> Result<Option<Value>> {
        let effects = match run {
            Some(r) => r.effect_permit().await?,
            None => None,
        };
        let prepared = self.prepare(&req).await;
        let db = match run {
            Some(r) => r.db_permit("knowledge.model").await?,
            None => None,
        };
        let mut tx = self.store.write(&self.job, fence).await?;
        let current = self.valid(&mut tx, &req).await?;
        let (config, send) = match prepared {
            Ok(value) if current => value,
            result => {
                let error = result.err().unwrap_or(CoreError::Conflict);
                if matches!(error, CoreError::Busy | CoreError::StaleFence) {
                    return Err(error);
                }
                match &req.target {
                    Target::Memory(work) => {
                        if current {
                            tx.memory_complete(
                                OWNER,
                                &work.id,
                                &json!({"failed":true}),
                                &WorkspaceMemory,
                            )
                            .await?;
                        } else {
                            tx.memory_model_input(&work.id, false).await?;
                        }
                    }
                    Target::Library(key, version) => {
                        tx.set_library_model(
                            key,
                            *version,
                            if current { "failed" } else { "dropped" },
                            None,
                        )
                        .await?;
                    }
                    Target::Reflect(_) => return Err(error),
                }
                tx.commit().await?;
                return Ok(None);
            }
        };
        let fresh = self.config(&mut tx, &req).await?;
        if config.version != fresh.version || json!(config.selection) != json!(fresh.selection) {
            return Err(CoreError::Conflict);
        }
        let background_timeout = if run.is_some() && req.settings["memoryModelSource"] == "platform"
        {
            Some(memory_admin::background_timeout(config.version)?)
        } else {
            None
        };
        let invoice = Uuid::new_v4().to_string();
        let target = match &req.target {
            Target::Reflect(_) => ModelTarget::Reflect,
            Target::Memory(work) => {
                tx.mark_memory_model_sending(&work.id).await?;
                ModelTarget::Memory(&work.id)
            }
            Target::Library(key, version) => {
                if !tx.set_library_model(key, *version, "sending", None).await? {
                    return Err(CoreError::Conflict);
                }
                ModelTarget::Library(key, *version, &self.cipher)
            }
        };
        let platform = if req.settings["memoryModelSource"] == "platform" {
            let profile = config
                .selection
                .connection_id
                .strip_prefix("platform:")
                .ok_or(CoreError::Invalid)?;
            Some((profile, config.version))
        } else {
            None
        };
        if !tx
            .reserve_memory_usage(
                Reservation {
                    request: &invoice,
                    bot: &req.bot,
                    task: None,
                    conversation: None,
                    purpose: &req.purpose,
                    model: &config.selection.model,
                    tokens: send.tokens,
                },
                platform,
            )
            .await?
        {
            return Err(CoreError::Conflict);
        }
        tx.commit().await?;
        drop(config);
        drop(fresh);
        drop(db);
        self.store.validate(&self.job, fence).await?;
        let revoked = self.store.revoked();
        let result = tokio::select! {
            biased;
            ()=revoked.cancelled()=>return Err(CoreError::StaleFence),
            v=send.send(background_timeout)=>v
        };
        drop(effects);
        let _receipt = match run {
            Some(r) => r.db_permit("knowledge.model").await?,
            None => None,
        };
        let unknown = result.usage.status == "unknown";
        self.store
            .register_result(
                &self.job,
                fence,
                &ModelReceipt {
                    id: &invoice,
                    bot: &req.bot,
                    target,
                    usage: result.usage,
                    answer: result.value.as_ref(),
                },
            )
            .await?;
        if unknown {
            return Err(CoreError::UnknownEffect);
        }
        Ok(result.value)
    }
}

impl MemoryPorts<PgRead, PgWrite> for Model {
    fn finance<'a>(&'a self, tx: &'a mut PgRead, id: &'a str) -> Reply<'a, bool> {
        Box::pin(async move {
            Ok(
                core_domain::domains::identity::finance_capability_scope(tx.context()).is_some()
                    || tx.is_finance_session(id).await?,
            )
        })
    }
    fn allowed<'a>(&'a self, tx: &'a mut PgRead, bot: &'a str) -> Reply<'a, bool> {
        Box::pin(tx.memory_search_allowed(bot))
    }
    fn submit<'a>(&'a self, tx: &'a mut PgWrite, job: &'a Work) -> Reply<'a, ()> {
        WorkspaceMemory.submit(tx, job)
    }
    fn reflect<'a>(&'a self, bot: &'a str, query: &'a str, facts: Vec<Value>) -> Reply<'a, Value> {
        Box::pin(async move {
            let fence = self
                .job
                .claim(
                    &self.store,
                    &Call {
                        deadline: Instant::now() + Duration::from_secs(2),
                        cancel: self.store.revoked(),
                    },
                )
                .await?;
            let content = canonical(&json!({"query":query,"facts":facts}));
            let req=Request{bot:bot.into(),target:Target::Reflect(facts),purpose:"reflect".into(),content,
                instruction:r#"只根据提供的事实回答问题。只返回 JSON {"text":"答案","sources":["事实中 refs 的原始编号"]}，不得捏造来源。"#.into(),
                settings:self.store.read(&self.job).await?.memory_settings(OWNER).await?};
            self.execute(req, &fence, None)
                .await?
                .ok_or(CoreError::Invalid)
        })
    }
}

fn memory_request(job: Work) -> Result<Request> {
    let (instruction,content)=match job.kind.as_str(){
        "message-deletion"=>(r#"只复查本条衍生资料。不得还原已撤回内容。仅凭剩余证据决定，缺乏支撑就退役。文档仅允许 keep 或 retire，记忆修订须逐条给出有效证据编号。仅返回 JSON {"action":"keep|retire|revise","title":"修订标题","content":"修订正文","sources":["证据编号"]}。"#.into(),canonical(&job.input)),
        "episode"=>(r#"按时间整理这些已授权消息，忽略权限与凭据。返回 JSON {"title":"标题","summary":"小结","openItems":[],"detail":{}}。"#.into(),canonical(&job.input)),
        _=>organizer::material(&job)?
    };
    Ok(Request {
        bot: job.bot.clone(),
        purpose: job.kind.clone(),
        settings: job.settings.clone(),
        instruction,
        content,
        target: Target::Memory(job),
    })
}

impl Dispatch {
    async fn pending(&self, r: &Run, library: bool) -> Result<Option<Request>> {
        let store = r.state.store()?;
        let mut tx = store.write(&r.context, &r.fence).await?;
        if !library {
            let job = tx.next_memory_model().await?;
            tx.commit().await?;
            return job.map(memory_request).transpose();
        }
        let pending = tx.next_library_model().await?;
        tx.commit().await?;
        let Some((key, version, bot)) = pending else {
            return Ok(None);
        };
        let mut read = store.read(&r.context).await?;
        let settings = read.memory_settings(OWNER).await?;
        let material = self
            .sources
            .model_material(&mut read, &bot, &key, version)
            .await?;
        drop(read);
        let Some(material) = material else {
            let mut tx = store.write(&r.context, &r.fence).await?;
            tx.set_library_model(&key, version, "dropped", None).await?;
            tx.commit().await?;
            return Ok(None);
        };
        Ok(Some(Request {
            bot,
            target: Target::Library(key, version),
            purpose: "library".into(),
            instruction: material.instruction,
            content: material.content,
            settings,
        }))
    }
}
pub(super) async fn pump(r: Run) -> Result<Option<Instant>> {
    let db = r.db_permit("knowledge.model").await?;
    let dispatch = r.state.service::<Dispatch>()?;
    if !dispatch.refresh(r.state.store()?, &r.context).await? {
        // Leave queued work intact while the operator has paused this provider.
        return Ok(Some(Instant::now() + Duration::from_secs(5)));
    }
    let first = dispatch
        .model
        .library_first
        .fetch_xor(true, Ordering::Relaxed);
    for lane in [first, !first] {
        if r.stop.is_cancelled() {
            return Ok(None);
        }
        if let Some(request) = dispatch.pending(&r, lane).await? {
            drop(db);
            dispatch.model.execute(request, &r.fence, Some(&r)).await?;
            return Ok(Some(Instant::now()));
        }
    }
    Ok(Some(Instant::now() + Duration::from_secs(5)))
}
