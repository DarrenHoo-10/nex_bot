//! Resolve the executable before writer activation. The launcher supplies the
//! paths. Conversation content and device frames cannot set runner arguments.
use super::*;
use core_domain::domains::{
    attachments,
    runtime::{
        Run,
        media::{MAX_READ_IMAGE_BYTES, slice_media_chunk},
    },
    vault::Masks,
};
use core_runner::supervisor::{OneShot, OneShotError, Reaper, Supervisor};
use core_store::domains::runtime::bridge::Workspace;
use core_store::{
    ReadTx, Store,
    postgres::{PgRead, PgWrite},
};
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    sync::atomic::{AtomicUsize, Ordering},
};
use tokio::sync::Semaphore;

#[cfg(test)]
mod tests;

pub const PDF_MAX_INPUT_BYTES: usize = 10 * 1024 * 1024;
pub const PDF_MAX_OUTPUT_BYTES: usize = 1024 * 1024;
pub const PDF_TIMEOUT: Duration = Duration::from_secs(15);
const PDF_HEAP_ARG: &str = "--max-old-space-size=256";

/// Reuse the live gateway's socket identity and the transaction that authorized
/// the prompt. Do not start a device probe or an identity RPC under the inbox lock.
pub(super) async fn prompt_devices(
    svc: &tools::DeviceServices,
    tx: &mut PgWrite,
    phone: bool,
) -> Result<Vec<Value>> {
    use core_wire::domains::devices::DeviceStatus;
    svc.check_context(tx.context())?;
    let gateway = svc.app()?.service::<domains::devices::Gateway>()?;
    let devices = tx.devices(&gateway.owner, None).await?;
    let wakeable = tx.external_wakeable_devices().await?;
    let mut rows = Vec::new();
    for device in devices.into_iter().filter(|d| d.status == "bound") {
        let android = device.platform == "android";
        if android {
            let Some(session) = device.session.as_deref() else {
                continue;
            };
            if !phone || tx.projected_version(session).await?.is_none() {
                continue;
            }
        }
        let online = gateway.managed_online(&device.id, device.connection, android);
        let wake = !android && wakeable.contains(&device.id);
        let scope = &device.scope;
        let mut granted = json!({"info":scope["info"]==true,"read":scope["read"]==true,
            "exec":scope["exec"]==true,"computer":scope["computer"]==true});
        if android {
            granted["phone"] = json!(online && scope["phone"] == true);
        }
        rows.push(json!({"id":device.id,"name":device.name,"platform":device.platform,
            "role":if gateway.owner.host.as_ref()==Some(&device.id) {"core"} else {"node"},
            "online":online,"status":DeviceStatus::from_presence(online,wake),"wakeable":wake,
            "identity":scope["identity"],
            "supported":scope["identity"]["supported"].as_array().map(Vec::as_slice).unwrap_or_default(),
            "granted":granted}));
    }
    Ok(rows)
}

async fn authorized_image(
    tx: &mut PgRead,
    run: &Run,
    reference: &str,
) -> Result<(attachments::Record, bool)> {
    let task = run.task.as_deref().ok_or(CoreError::NotFound)?;
    let (row, compact) = tx.model_image(run, reference).await?;
    if !super::attachments::visible_for_task(tx, &row, &run.bot, task).await? {
        return Err(CoreError::NotFound);
    }
    Ok((row, compact))
}

fn tainted(bytes: &[u8], masks: &Masks) -> bool {
    use base64::{Engine, engine::general_purpose::STANDARD};
    masks.contains(&String::from_utf8_lossy(bytes)) || masks.contains(&STANDARD.encode(bytes))
}

/// No database transaction spans OSS I/O or image decoding. Recheck the live
/// input and vault on every chunk, including a request for a trailing empty chunk.
pub(super) async fn model_media(
    svc: &tools::Services,
    run: &Run,
    reference: &str,
    offset: u64,
    limit: u32,
    call: &Call,
) -> Result<(String, bool)> {
    call.check()?;
    if limit == 0 || offset > MAX_READ_IMAGE_BYTES as u64 {
        return Err(CoreError::NotFound);
    }
    let read = async {
        let (row, compact, blob) = {
            let mut tx = svc.store.read(&svc.job).await?;
            let (row, compact) = authorized_image(&mut tx, run, reference).await?;
            let blob = tx.attachment_blob(&row.file.id).await?;
            (row, compact, blob)
        };
        let bytes = svc
            .files
            .read_blob(
                &row.file.id,
                blob,
                MAX_READ_IMAGE_BYTES,
                Some(row.file.size),
            )
            .await?;
        if attachments::mime(&bytes) != row.file.mime {
            return Err(CoreError::NotFound);
        }
        let small = if compact {
            let copy = bytes.clone();
            Some(
                tokio::task::spawn_blocking(move || domains::attachments::compact(copy))
                    .await
                    .map_err(|_| CoreError::Internal)??,
            )
        } else {
            None
        };
        let masks = {
            let mut tx = svc.store.read(&svc.job).await?;
            let (current, now_compact) = authorized_image(&mut tx, run, reference).await?;
            if current.message != row.message || current.file != row.file || compact != now_compact
            {
                return Err(CoreError::NotFound);
            }
            tx.vault_masks(&svc.vault).await?
        };
        if tainted(&bytes, &masks) || small.as_deref().is_some_and(|b| tainted(b, &masks)) {
            return Err(CoreError::NotFound);
        }
        slice_media_chunk(
            small.as_deref().unwrap_or(&bytes),
            offset,
            limit.min(256 * 1024),
            MAX_READ_IMAGE_BYTES,
        )
        .ok_or(CoreError::NotFound)
    };
    tokio::select! {
        biased;
        _ = svc.shutdown.cancelled() => Err(CoreError::Busy),
        _ = call.cancel.cancelled() => Err(CoreError::Busy),
        _ = tokio::time::sleep_until(call.deadline) => Err(CoreError::Timeout),
        // Missing, withdrawn, invalid and secret-bearing images all appear as
        // media_unavailable to the runner. They must not terminate the turn.
        result = read => { call.check()?; result.map_err(|_| CoreError::NotFound) }
    }
}

pub struct PdfReader {
    runner: OneShot,
}

#[derive(Debug)]
pub(super) struct PdfText {
    pub text: String,
    pub truncated: bool,
}

#[derive(Deserialize)]
struct PdfReply {
    ok: bool,
    text: Option<String>,
    #[serde(default)]
    truncated: bool,
    code: Option<String>,
}

fn pdf_err(status: u16, code: &'static str, message: &'static str) -> CoreError {
    CoreError::Legacy {
        status,
        message: message.into(),
        code: Some(code),
    }
}

impl PdfReader {
    pub(super) fn new(executable: PathBuf, script: PathBuf, reaper: Reaper) -> Self {
        Self::with_timeout(executable, script, reaper, PDF_TIMEOUT)
    }

    pub(super) fn with_timeout(
        executable: PathBuf,
        script: PathBuf,
        reaper: Reaper,
        timeout: Duration,
    ) -> Self {
        Self {
            runner: OneShot {
                executable,
                arguments: vec![OsString::from(PDF_HEAP_ARG), script.into_os_string()],
                slots: Arc::new(Semaphore::new(1)),
                reaper,
                max_input: PDF_MAX_INPUT_BYTES,
                max_output: PDF_MAX_OUTPUT_BYTES,
                timeout,
                grace: Duration::from_millis(500),
            },
        }
    }

    #[cfg(test)]
    pub(super) fn available_slots(&self) -> usize {
        self.runner.slots.available_permits()
    }

    pub(super) async fn extract(&self, bytes: &[u8], call: &Call) -> Result<PdfText> {
        let out = self
            .runner
            .run(bytes, call)
            .await
            .map_err(|err| match err {
                OneShotError::InputTooLarge => {
                    pdf_err(400, "pdf_too_large", "PDF 文件过大，无法解析")
                }
                OneShotError::OutputTooLarge => {
                    pdf_err(422, "pdf_output_too_large", "PDF 文本内容超出读取上限")
                }
                OneShotError::Timeout => pdf_err(504, "pdf_timeout", "PDF 解析超时"),
                OneShotError::OutOfMemory => pdf_err(422, "pdf_oom", "PDF 解析内存超限"),
                OneShotError::Busy => pdf_err(503, "pdf_busy", "PDF 解析服务忙，请稍后重试"),
                OneShotError::Cancelled => CoreError::Busy,
                OneShotError::InvalidConfig | OneShotError::SpawnFailed => {
                    pdf_err(503, "pdf_worker_unavailable", "PDF 解析服务不可用")
                }
                OneShotError::Crashed { .. } => {
                    pdf_err(422, "pdf_worker_failed", "PDF 解析进程异常退出")
                }
            })?;
        let raw = std::str::from_utf8(&out)
            .map_err(|_| pdf_err(422, "pdf_worker_failed", "PDF 解析返回无效结果"))?
            .trim();
        if raw.is_empty() || raw.contains('\n') {
            return Err(pdf_err(422, "pdf_worker_failed", "PDF 解析返回无效结果"));
        }
        let reply: PdfReply = serde_json::from_str(raw)
            .map_err(|_| pdf_err(422, "pdf_worker_failed", "PDF 解析返回无效结果"))?;
        if reply.ok {
            let text = reply
                .text
                .ok_or_else(|| pdf_err(422, "pdf_worker_failed", "PDF 解析返回无效结果"))?;
            return Ok(PdfText {
                text,
                truncated: reply.truncated,
            });
        }
        Err(match reply.code.as_deref() {
            Some("pdf_too_large") => pdf_err(400, "pdf_too_large", "PDF 文件过大，无法解析"),
            Some("pdf_encrypted") => pdf_err(
                400,
                "pdf_encrypted",
                "暂不支持解析加密或受密码保护的 PDF 文件",
            ),
            Some("pdf_invalid") => pdf_err(400, "pdf_invalid", "PDF 文件无效或已损坏"),
            Some("pdf_worker_unavailable") => {
                pdf_err(503, "pdf_worker_unavailable", "PDF 解析服务不可用")
            }
            _ => pdf_err(422, "pdf_parse_failed", "PDF 文件解析失败"),
        })
    }
}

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

// Installed only by the composition root that creates a private reaper.
// Borrowing a Reaper for health, PDF, or another workspace never transfers
// shutdown authority. Host-wide speculative capacity is not closed here.
struct RunnerOwner {
    reaper: Reaper,
    shutdown: CancellationToken,
    // Count actual applications, never AppState/router/health clones.
    // usize::MAX seals the last release against concurrent admission.
    running: AtomicUsize,
}

impl RunnerOwner {
    fn new(reaper: Reaper) -> Self {
        Self {
            reaper,
            shutdown: CancellationToken::new(),
            running: AtomicUsize::new(0),
        }
    }

    fn enter(&self) -> io::Result<Running<'_>> {
        self.running
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_add(1))
            .map_err(|_| io::Error::other("runner owner stopped"))?;
        Ok(Running(self))
    }
}

struct Running<'a>(&'a RunnerOwner);
impl Drop for Running<'_> {
    fn drop(&mut self) {
        let previous = self
            .0
            .running
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                Some(if n == 1 { usize::MAX } else { n - 1 })
            });
        if previous == Ok(1) {
            self.0.shutdown.cancel();
        }
    }
}

pub(super) async fn supervise(
    state: &http::AppState,
    service: impl Future<Output = io::Result<()>>,
) -> io::Result<()> {
    let Some(owner) = state.optional_service::<RunnerOwner>() else {
        return service.await;
    };
    let running = owner.enter()?;
    // Run alongside job drain, not after the fencing lease release. Errors
    // before the HTTP server starts must also stop the speculative worker.
    let run = async {
        let _cancel = state.shutdown.clone().drop_guard();
        service.await
    };
    let cleanup = async {
        state.shutdown.cancelled().await;
        drop(running);
        if owner.shutdown.is_cancelled() {
            owner.reaper.shutdown().await;
        }
    };
    let (result, ()) = tokio::join!(run, cleanup);
    result
}

pub(super) fn install(
    state: http::AppState,
    public_core: String,
    workspace_core: String,
    origin: String,
    bots: Arc<super::adapters::Links>,
    allowed_private_model_hosts: Vec<String>,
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
    let pdf_script = program(
        "CORE_PDF_READER",
        Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../pi-runner/pdf.mjs")),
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
        allowed_private_model_hosts,
    });
    let reaper = Reaper::new().map_err(|_| CoreError::MissingService)?;
    let pdf = PdfReader::new(executable.clone(), pdf_script, reaper.clone());
    let owner = RunnerOwner::new(reaper.clone());
    let state = state.with_service(reaper.clone());
    let mut supervisor = Supervisor {
        executable,
        arguments: vec![script.into_os_string()],
        chat_slots: Arc::new(Semaphore::new(2)),
        maintenance_slots: Arc::new(Semaphore::new(1)),
        timeouts: Default::default(),
        grace: Duration::from_secs(2),
        reaper,
        prewarm: None,
    };
    // Packaged releases supply the Pi entry point explicitly. Development
    // checkouts stay cold unless requested. Supervisor checks the launcher.
    let prewarm = match std::env::var_os("CORE_PI_PREWARM") {
        Some(setting) => setting == "1",
        None => !cfg!(debug_assertions) && std::env::var_os("CORE_PI_RUNNER").is_some(),
    };
    if prewarm && !cfg!(any(test, feature = "compose-fixtures")) {
        supervisor.enable_pi_prewarm(owner.shutdown.clone());
    }
    let state = state
        .with_service(owner)
        .with_service(pdf)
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

#[cfg(test)]
#[tokio::test]
async fn borrowed_reaper_survives_hot_stop_until_its_owner_drains() {
    let reaper = Reaper::new().unwrap();
    let owner = http::AppState::locked(CancellationToken::new())
        .with_service(RunnerOwner::new(reaper.clone()))
        .with_service(reaper.clone());
    let borrower = http::AppState::locked(CancellationToken::new()).with_service(reaper.clone());
    borrower.shutdown.cancel();
    supervise(&borrower, async { Ok(()) }).await.unwrap();
    assert!(!reaper.stopping());
    let failure = supervise(&owner, async {
        Err(io::Error::other("synthetic startup failure"))
    })
    .await;
    assert!(failure.is_err());
    assert!(owner.shutdown.is_cancelled());
    assert!(reaper.stopping());
}

#[cfg(test)]
#[tokio::test]
async fn shared_runner_owner_stops_only_after_the_last_application() {
    use futures_util::FutureExt;
    let reaper = Reaper::new().unwrap();
    let first = http::AppState::locked(CancellationToken::new())
        .with_service(RunnerOwner::new(reaper.clone()));
    let preload_stop = first.service::<RunnerOwner>().unwrap().shutdown.clone();
    let mut second = first.clone();
    second.shutdown = CancellationToken::new();
    let serving = supervise(&second, async {
        second.shutdown.cancelled().await;
        Ok(())
    });
    tokio::pin!(serving);
    assert!(serving.as_mut().now_or_never().is_none());
    supervise(&first, async { Ok(()) }).await.unwrap();
    assert!(!reaper.stopping());
    assert!(!second.shutdown.is_cancelled());
    assert!(!preload_stop.is_cancelled());
    second.shutdown.cancel();
    serving.await.unwrap();
    assert!(preload_stop.is_cancelled());
    assert!(reaper.stopping());
}
