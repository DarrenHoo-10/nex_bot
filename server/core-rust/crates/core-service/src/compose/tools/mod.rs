//! The registry is built and checked before taking the workspace lease.
//! A local handler receives the caller's locked transaction. An external
//! handler receives only the approved operation after the outbox commit.
use super::*;
use ToolGate::{Direct, Missing};
use ToolScope::Task;
use core_domain::domains::{
    conversations::Pending,
    runtime::{Dispatch, Operation, Outbound, catalog},
};
use core_store::{
    domains::runtime::bridge::{
        ToolBindings, ToolContext, ToolGate, ToolRule, ToolScope, Workspace,
    },
    postgres::PgWrite,
};
use core_wire::runner::v1::{ToolOutcome, ToolResult};
use serde_json::{Value, json};

/// A completed send means the original socket flushed the frame.
/// UnknownEffect must not trigger fallback or a second send.
trait ConfirmedCliSender: Send + Sync {
    fn cli_send_confirmed<'a>(
        &'a self,
        id: &'a str,
        socket: Uuid,
        frame: axum::extract::ws::Message,
    ) -> Pending<'a, ()>;
}

impl ConfirmedCliSender for std::sync::Weak<domains::devices::Gateway> {
    fn cli_send_confirmed<'a>(
        &'a self,
        id: &'a str,
        socket: Uuid,
        frame: axum::extract::ws::Message,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            let gateway = self.upgrade().ok_or(CoreError::StaleFence)?;
            gateway.cli_send_confirmed(id, socket, frame).await
        })
    }
}

#[derive(Clone)]
pub struct CliServices {
    store: PgStore,
    job: WorkspaceContext,
    workspace: Arc<Workspace>,
    cipher: Arc<WorkspaceCipher>,
    hub: domains::cli_sessions::Hub,
    bots: Arc<domains::teams::BotTeams>,
    cli_sender: Arc<dyn ConfirmedCliSender>,
    files: Arc<domains::attachments::Files>,
    finance: Option<std::sync::Weak<domains::finance::Finance>>,
}

type Local = for<'a> fn(&'a Workspace, &'a mut PgWrite, ToolContext<'a>) -> Pending<'a, Value>;
type ChatImage = for<'a> fn(
    &'a Workspace,
    &'a mut PgWrite,
    ToolContext<'a>,
    attachment::ImageInput<'a>,
) -> Pending<'a, Option<Value>>;
type CliLocal = for<'a> fn(
    &'a CliServices,
    &'a Workspace,
    &'a mut PgWrite,
    ToolContext<'a>,
) -> Pending<'a, Value>;
type Remote = for<'a> fn(&'a Operation, &'a Call) -> Pending<'a, Dispatch>;
type CliRemote = for<'a> fn(&'a CliServices, &'a Operation, &'a Call) -> Pending<'a, Dispatch>;
type Stateful = for<'a> fn(
    &'a Services,
    &'a Workspace,
    &'a mut PgWrite,
    &'a Operation,
) -> Pending<'a, Outbound>;
type DevicePrepare = for<'a> fn(
    &'a DeviceServices,
    &'a Workspace,
    &'a mut PgWrite,
    &'a Operation,
) -> Pending<'a, Outbound>;

#[derive(Clone)]
pub struct DeviceServices {
    pub(super) store: PgStore,
    pub(super) job: WorkspaceContext,
    pub(super) shutdown: CancellationToken,
    pub(super) app: std::sync::Weak<http::AppState>,
}

impl DeviceServices {
    pub(super) fn app(&self) -> Result<Arc<http::AppState>> {
        self.app
            .upgrade()
            .filter(|s| !s.shutdown.is_cancelled())
            .ok_or(CoreError::StaleFence)
    }

    pub(super) fn check_context(&self, ctx: &WorkspaceContext) -> Result<()> {
        if ctx.wid() != self.job.wid() || ctx.cut_epoch() != self.job.cut_epoch() {
            return Err(CoreError::Forbidden);
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct Services {
    pub(super) store: PgStore,
    pub(super) shutdown: CancellationToken,
    pub(super) job: WorkspaceContext,
    pub(super) files: Arc<domains::attachments::Files>,
    pub(super) pdf: Option<Arc<super::runtime::PdfReader>>,
    pub(super) models: std::sync::Weak<domains::models::Models>,
    pub(super) connectors: std::sync::Weak<domains::connectors::Connectors>,
    pub(super) feishu: Option<std::sync::Weak<domains::feishu::Feishu>>,
    #[cfg(test)]
    pub(super) finance: Option<std::sync::Weak<domains::finance::Finance>>,
    pub(super) vault: Arc<VaultKey>,
}

#[derive(Clone, Copy)]
pub enum Handler {
    Catalog,
    Find,
    Reflect,
    Local(Local),
    ChatImage(ChatImage),
    CliLocal(CliLocal),
    CliRemote(CliRemote),
    Remote(Remote),
    Prepared(for<'a> fn(&'a Workspace, &'a mut PgWrite, &'a Operation) -> Pending<'a, Outbound>),
    Stateful(Stateful),
    Device(DevicePrepare),
    Unavailable(&'static str),
}
#[derive(Clone, Copy)]
struct Entry {
    name: &'static str,
    scope: ToolScope,
    gate: ToolGate,
    handler: Handler,
}
const fn local(name: &'static str, scope: ToolScope, gate: ToolGate, f: Local) -> Entry {
    Entry {
        name,
        scope,
        gate,
        handler: Handler::Local(f),
    }
}
const fn chat_image(name: &'static str, gate: ToolGate, f: ChatImage) -> Entry {
    Entry {
        name,
        scope: Task,
        gate,
        handler: Handler::ChatImage(f),
    }
}
const fn stateful(name: &'static str, scope: ToolScope, gate: ToolGate, f: Stateful) -> Entry {
    Entry {
        name,
        scope,
        gate,
        handler: Handler::Stateful(f),
    }
}
const fn device(name: &'static str, scope: ToolScope, gate: ToolGate, f: DevicePrepare) -> Entry {
    Entry {
        name,
        scope,
        gate,
        handler: Handler::Device(f),
    }
}
fn delivered(call_id: String, result: Value) -> Dispatch {
    Dispatch::Delivered(ToolResult {
        call_id,
        outcome: ToolOutcome::Succeeded,
        result,
        media: vec![],
    })
}
fn failed(call_id: String, error: CoreError) -> Dispatch {
    let public = error.public();
    Dispatch::Delivered(ToolResult {
        call_id,
        outcome: ToolOutcome::Failed,
        result: json!({"error": public.message, "code": public.code}),
        media: vec![],
    })
}
const fn cli_local(name: &'static str, scope: ToolScope, gate: ToolGate, f: CliLocal) -> Entry {
    Entry {
        name,
        scope,
        gate,
        handler: Handler::CliLocal(f),
    }
}
const fn cli_remote(name: &'static str, scope: ToolScope, gate: ToolGate, f: CliRemote) -> Entry {
    Entry {
        name,
        scope,
        gate,
        handler: Handler::CliRemote(f),
    }
}
const fn pending(name: &'static str, owner: &'static str) -> Entry {
    Entry {
        name,
        scope: Task,
        gate: Missing(owner),
        handler: Handler::Unavailable(owner),
    }
}
macro_rules! domains {
    ($($domain:ident),*)=>{
        $(mod $domain;)*
        const TABLES:&[&[Entry]]=&[$($domain::ENTRIES,)*];
    }
}
domains!(
    tool, ask, plan, todo, job, routine, group, agent, user, skill, html, sticker, web, memory,
    cli, device, connector, secret, image, attachment
);
#[allow(unused_imports)]
pub(crate) use device::session as device_session;
pub(super) struct Registry {
    entries: HashMap<&'static str, Entry>,
    services: std::sync::OnceLock<Services>,
    memory: std::sync::OnceLock<(PgStore, std::sync::Weak<domains::memory::Config>)>,
    // AppState owns this adapter. Workspace and the team hooks both point
    // back at the registry; do not retain them after writer shutdown.
    cli: std::sync::OnceLock<std::sync::Weak<CliServices>>,
    devices: std::sync::OnceLock<DeviceServices>,
    reviews: std::sync::OnceLock<std::sync::Weak<domains::approvals::Reviews>>,
}
impl Registry {
    pub(super) fn new() -> Result<Self> {
        let mut entries = HashMap::new();
        for &e in TABLES.iter().flat_map(|t| t.iter()) {
            if let Handler::Unavailable(owner) = e.handler
                && (owner.trim().is_empty() || e.gate != Missing(owner))
            {
                return Err(CoreError::Invalid);
            }
            if entries.insert(e.name, e).is_some() {
                eprintln!("D08 duplicate tool {}", e.name);
                return Err(CoreError::Conflict);
            }
        }
        for name in catalog::actions()? {
            if core_domain::domains::runtime::source::sources(name).is_none() {
                eprintln!("D08 missing source policy for {name}");
                return Err(CoreError::MissingService);
            }
            if !entries.contains_key(name) {
                eprintln!("D08 unregistered tool {name}");
                return Err(CoreError::MissingService);
            }
        }
        if entries.len() != catalog::actions()?.count() {
            return Err(CoreError::Invalid);
        }
        Ok(Self {
            entries,
            services: Default::default(),
            memory: Default::default(),
            cli: Default::default(),
            devices: Default::default(),
            reviews: Default::default(),
        })
    }
    fn cli_services(&self) -> Result<Arc<CliServices>> {
        self.cli
            .get()
            .and_then(std::sync::Weak::upgrade)
            .ok_or(CoreError::MissingService)
    }
    pub(super) fn bind_cli(&self, state: &http::AppState) -> Result<Arc<CliServices>> {
        let services = self.services.get().ok_or(CoreError::MissingService)?;
        let cli = Arc::new(CliServices {
            store: services.store.clone(),
            job: services.job.clone(),
            workspace: state.service::<Arc<Workspace>>()?.as_ref().clone(),
            cipher: state.service()?,
            hub: state
                .service::<domains::cli_sessions::Hub>()?
                .as_ref()
                .clone(),
            bots: state.service()?,
            files: services.files.clone(),
            finance: None,
            cli_sender: Arc::new(Arc::downgrade(
                &state.service::<domains::devices::Gateway>()?,
            )),
        });
        self.cli
            .set(Arc::downgrade(&cli))
            .map_err(|_| CoreError::Conflict)?;
        Ok(cli)
    }
    pub(super) fn bind_devices(&self, state: &Arc<http::AppState>) -> Result<()> {
        let auth = state.service::<http::jobs::Authorization>()?;
        let services = DeviceServices {
            store: state.store()?.clone(),
            job: auth.0.clone(),
            shutdown: state.shutdown.clone(),
            app: Arc::downgrade(state),
        };
        self.devices.set(services).map_err(|_| CoreError::Conflict)
    }
    pub(super) fn bind_reviews(&self, state: &http::AppState) -> Result<()> {
        self.reviews
            .set(Arc::downgrade(
                &state.service::<domains::approvals::Reviews>()?,
            ))
            .map_err(|_| CoreError::Conflict)
    }
    pub(super) fn bind(&self, state: &http::AppState) -> Result<()> {
        let auth = state.service::<http::jobs::Authorization>()?;
        self.bind_reviews(state)?;
        if let Some(config) = state.optional_service::<domains::memory::Config>() {
            self.memory
                .set((state.store()?.clone(), Arc::downgrade(&config)))
                .map_err(|_| CoreError::Conflict)?;
        }
        let models = state.service::<domains::models::Models>()?;
        let connectors = state.service::<domains::connectors::Connectors>()?;
        let services = Services {
            store: state.store()?.clone(),
            shutdown: state.shutdown.clone(),
            job: auth.0.clone(),
            files: state.service()?,
            pdf: Some(state.service()?),
            models: Arc::downgrade(&models),
            connectors: Arc::downgrade(&connectors),
            feishu: state
                .optional_service::<domains::feishu::Feishu>()
                .map(|f| Arc::downgrade(&f)),
            #[cfg(test)]
            finance: None,
            vault: state.service()?,
        };
        self.services.set(services).map_err(|_| CoreError::Conflict)
    }
    #[cfg(test)]
    pub(super) fn bind_services(&self, services: Services) -> Result<()> {
        self.services.set(services).map_err(|_| CoreError::Conflict)
    }
    #[cfg(test)]
    pub(super) fn bind_memory(
        &self,
        store: PgStore,
        config: &Arc<domains::memory::Config>,
    ) -> Result<()> {
        self.memory
            .set((store, Arc::downgrade(config)))
            .map_err(|_| CoreError::Conflict)
    }
}
impl ToolBindings for Registry {
    fn model_media<'a>(
        &'a self,
        run: &'a core_domain::domains::runtime::Run,
        reference: &'a str,
        offset: u64,
        limit: u32,
        call: &'a Call,
    ) -> Pending<'a, (String, bool)> {
        Box::pin(async move {
            let svc = self.services.get().ok_or(CoreError::MissingService)?;
            super::runtime::model_media(svc, run, reference, offset, limit, call).await
        })
    }

    fn prompt_devices<'a>(&'a self, tx: &'a mut PgWrite, phone: bool) -> Pending<'a, Vec<Value>> {
        Box::pin(async move {
            let Some(devices) = self.devices.get() else {
                return Ok(Vec::new());
            };
            super::runtime::prompt_devices(devices, tx, phone).await
        })
    }
    fn queue_approval<'a>(
        &'a self,
        w: &'a Workspace,
        tx: &'a mut PgWrite,
        id: &'a str,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            let held_for_review = if let Some(weak) = self.reviews.get() {
                let reviews = weak.upgrade().ok_or(CoreError::MissingService)?;
                let runtime = w.bridge();
                let auto = core_store::domains::approvals::Auto {
                    key: &w.vault,
                    runtime: &runtime,
                    reviewer: &*reviews.reviewer,
                };
                super::auto_approval::queue(tx, &auto, "NexBot", id).await?
                    == core_domain::domains::approvals::Gate::Review
            } else {
                false
            };
            if !held_for_review {
                tx.queue_apple_if_enabled(
                    &format!("approval:{id}"),
                    core_store::domains::sync_push::Audience::Approval,
                    core_domain::domains::sync_push::now_ms(),
                )
                .await?;
                tx.notify_push_activity();
            }
            Ok(())
        })
    }
    fn memory_target(&self, action: &str, args: &Value) -> Result<Value> {
        if action == "memory.delete"
            && args["purge"] == true
            && !self
                .memory
                .get()
                .and_then(|(_, weak)| weak.upgrade())
                .is_some_and(|config| config.erasers.is_some())
        {
            // Never stage a cleanup intent without a registered erasure port.
            return Err(CoreError::Forbidden);
        }
        memory::write_args(action, args)
    }
    fn rule(&self, name: &str) -> Option<ToolRule> {
        self.entries.get(name).map(|e| ToolRule {
            scope: e.scope,
            remote: matches!(
                e.handler,
                Handler::Remote(_)
                    | Handler::ChatImage(_)
                    | Handler::CliRemote(_)
                    | Handler::Prepared(_)
                    | Handler::Stateful(_)
                    | Handler::Device(_)
                    | Handler::Find
                    | Handler::Reflect
            ),
            gate: e.gate,
        })
    }
    fn local<'a>(
        &'a self,
        w: &'a Workspace,
        tx: &'a mut PgWrite,
        c: ToolContext<'a>,
    ) -> Pending<'a, Option<ToolResult>> {
        Box::pin(async move {
            let op = c.operation;
            let entry = self
                .entries
                .get(op.action.as_str())
                .ok_or(CoreError::Forbidden)?;
            let result = match entry.handler {
                Handler::Local(run) => run(w, tx, c).await?,
                Handler::ChatImage(run) => {
                    let input = attachment::ImageInput::Local(
                        self.services.get().map(|s| s.files.as_ref()),
                    );
                    let Some(value) = run(w, tx, c, input).await? else {
                        return Ok(None);
                    };
                    value
                }
                Handler::CliLocal(run) => run(self.cli_services()?.as_ref(), w, tx, c).await?,
                Handler::Unavailable(owner) => return Err(missing(owner)),
                Handler::Catalog => return Err(CoreError::Conflict),
                Handler::Remote(_)
                | Handler::CliRemote(_)
                | Handler::Prepared(_)
                | Handler::Stateful(_)
                | Handler::Device(_)
                | Handler::Find
                | Handler::Reflect => {
                    return Ok(None);
                }
            };
            Ok(Some(ToolResult {
                call_id: op.call_id.clone(),
                outcome: ToolOutcome::Succeeded,
                result,
                media: vec![],
            }))
        })
    }
    fn outbound<'a>(
        &'a self,
        w: &'a Workspace,
        tx: &'a mut PgWrite,
        op: &'a Operation,
    ) -> Pending<'a, Option<Outbound>> {
        Box::pin(async move {
            match self.entries.get(op.action.as_str()).map(|e| e.handler) {
                Some(Handler::Find) => {
                    memory::find_outbound(self.memory.get(), self.services.get(), w, tx, op)
                        .await
                        .map(Some)
                }
                Some(Handler::Reflect) => memory::reflection(self.memory.get(), w, tx, op)
                    .await
                    .map(Some),
                Some(Handler::Prepared(prepare)) => prepare(w, tx, op).await.map(Some),
                Some(Handler::ChatImage(run)) => {
                    let services = self.services.get().ok_or(CoreError::MissingService)?;
                    attachment::prepare_image(services, w, tx, op, run)
                        .await
                        .map(Some)
                }
                Some(Handler::Stateful(prepare)) => {
                    let services = self.services.get().ok_or(CoreError::MissingService)?;
                    prepare(services, w, tx, op).await.map(Some)
                }
                Some(Handler::Device(prepare)) => {
                    let services = self.devices.get().ok_or(CoreError::MissingService)?;
                    prepare(services, w, tx, op).await.map(Some)
                }
                _ => Ok(None),
            }
        })
    }
    fn dispatch<'a>(&'a self, op: &'a Operation, call: &'a Call) -> Pending<'a, Dispatch> {
        Box::pin(async move {
            call.check()?;
            match self.entries.get(op.action.as_str()).map(|e| e.handler) {
                Some(Handler::Remote(run)) => run(op, call).await,
                Some(Handler::CliRemote(run)) => run(self.cli_services()?.as_ref(), op, call).await,
                _ => Err(CoreError::Forbidden),
            }
        })
    }
}

#[cfg(test)]
pub(crate) async fn fixture_workspace(
    store: core_store::postgres::PgStore,
    wid: uuid::Uuid,
) -> (WorkspaceContext, Workspace) {
    let mut tools = Registry::new().unwrap();
    // A real device transport is unnecessary. Stop at the durable send boundary.
    let device = tools.entries.get_mut("device.exec").unwrap();
    device.gate = ToolGate::Standard;
    device.handler = Handler::Remote(|_, _| Box::pin(async { unreachable!() }));
    let key = || Key::new(&random::<32>().unwrap()).unwrap();
    let auth = Arc::new(WorkspaceAuth {
        store: store.clone(),
        wid,
        epoch: 1,
        incoming: key(),
        outgoing: key(),
        endpoint: EdgeEndpoint::Loopback(std::net::SocketAddr::from(([127, 0, 0, 1], 1))),
    });
    let origin = String::from("http://127.0.0.1:1");
    let root = random::<32>().unwrap();
    let cipher = Arc::new(WorkspaceCipher::from_root(&root, None).unwrap());
    let ctx = super::job_context(&auth).await.unwrap();
    (
        ctx,
        Workspace {
            bots: Arc::new(
                super::adapters::Links::new(auth, origin.clone(), cipher.clone(), store).unwrap(),
            ),
            tools: Arc::new(tools),
            origin,
            devices: Default::default(),
            public_core: "core".into(),
            workspace_core: "personal".into(),
            cipher,
            vault: Arc::new(VaultKey::from_root(&root, None).unwrap()),
            zone: "UTC".into(),
            allowed_private_model_hosts: Vec::new(),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_catalog_action_has_one_handler_or_a_named_owner() {
        let reg = Registry::new().unwrap();
        let mut backlog = std::collections::BTreeMap::new();
        for name in catalog::actions().unwrap() {
            let rule = reg.rule(name).unwrap();
            if let Missing(owner) = rule.gate {
                assert!(!owner.trim().is_empty());
                assert!(
                    matches!(reg.entries[name].handler,Handler::Unavailable(who) if who==owner)
                );
                backlog.entry(owner).or_insert_with(Vec::new).push(name);
            }
        }
        for (owner, names) in backlog {
            eprintln!("UNIMPLEMENTED {owner} {}", names.join(","))
        }
        assert_eq!(reg.entries.len(), catalog::actions().unwrap().count());
        assert!(reg.rule("arbitrary").is_none());
    }
}
