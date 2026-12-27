//! Resolve the executable before writer activation. The launcher supplies the
//! paths. Conversation content and device frames cannot set runner arguments.
use super::*;
use core_runner::supervisor::{Reaper, Supervisor};
use core_store::domains::runtime::bridge::Workspace;
use tokio::sync::Semaphore;

fn program(name: &str, fallback: Option<PathBuf>) -> Result<PathBuf> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .or(fallback)
        .filter(|p| p.is_absolute() && p.is_file())
        .and_then(|p| p.canonicalize().ok())
        .ok_or_else(|| {
            eprintln!("D08 missing executable or script {name}");
            CoreError::MissingService
        })
}

pub(super) fn install(
    state: http::AppState,
    public_core: String,
    workspace_core: String,
    origin: String,
    bots: Arc<super::adapters::Links>,
) -> Result<http::AppState> {
    let node = if cfg!(windows) { "node.exe" } else { "node" };
    let default_node = std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .filter(|p| p.is_absolute())
            .map(|p| p.join(node))
            .find(|p| p.is_file())
    });
    let executable = program("CORE_PI_NODE", default_node)?;
    let script = program(
        "CORE_PI_RUNNER",
        Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../pi-runner/index.ts")),
    )?;
    let zone = std::env::var("TZ").unwrap_or_else(|_| "Asia/Shanghai".into());
    core_domain::zone::Zone::parse(&zone)?;
    let registry = Arc::new(super::tools::Registry::new()?);
    let ports = Arc::new(Workspace {
        bots,
        tools: registry.clone(),
        origin,
        devices: Default::default(),
        public_core,
        workspace_core,
        cipher: state.service()?,
        vault: state.service()?,
        zone: zone.clone(),
    });
    let supervisor = Supervisor {
        executable,
        arguments: vec![script.into_os_string()],
        chat_slots: Arc::new(Semaphore::new(2)),
        maintenance_slots: Arc::new(Semaphore::new(1)),
        timeouts: Default::default(),
        grace: Duration::from_secs(2),
        reaper: Reaper::new().map_err(|_| CoreError::MissingService)?,
    };
    let state = state
        .with_service(domains::conversations::Links(ports.clone()))
        .with_service(domains::approvals::Execution(Box::new(ports.bridge())))
        .with_service(domains::runtime::Engine::new(supervisor, ports.clone()))
        .with_service(domains::jobs::Services {
            runtime: Box::new(ports.bridge()),
            reader: Box::new(ports.bridge()),
        })
        .with_service(domains::routines::Services {
            runtime: Box::new(ports.bridge()),
            reader: Box::new(ports.bridge()),
            local_zone: zone,
        })
        .with_service(domains::todos::Services(Box::new(ports.bridge())));
    Ok(state
        .with_service(domains::groups::Groups(
            Box::new(ports.bridge()),
            Box::new(ports.bridge()),
        ))
        .with_service(registry)
        .with_service(ports))
}
