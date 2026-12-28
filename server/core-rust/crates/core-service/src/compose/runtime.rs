//! Resolve the executable before writer activation. The launcher supplies the
//! paths. Conversation content and device frames cannot set runner arguments.
use super::*;
use core_runner::supervisor::{OneShot, OneShotError, Reaper, Supervisor};
use core_store::domains::runtime::bridge::Workspace;
use std::ffi::OsString;
use tokio::sync::Semaphore;

pub const PDF_MAX_INPUT_BYTES: usize = 10 * 1024 * 1024;
pub const PDF_MAX_OUTPUT_BYTES: usize = 1024 * 1024;
pub const PDF_TIMEOUT: Duration = Duration::from_secs(15);
const PDF_HEAP_ARG: &str = "--max-old-space-size=256";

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
    let state = state.with_service(reaper.clone());
    let supervisor = Supervisor {
        executable,
        arguments: vec![script.into_os_string()],
        chat_slots: Arc::new(Semaphore::new(2)),
        maintenance_slots: Arc::new(Semaphore::new(1)),
        timeouts: Default::default(),
        grace: Duration::from_secs(2),
        reaper,
    };
    let state = state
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
