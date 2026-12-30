//! One slot covers the whole process tree, including handshaking and reaping.
mod admission;
mod checkpoint;
mod isolated;
mod protocol;
mod tree;
mod warm;
pub use admission::Reservation;
use admission::Resource;
use core_domain::session::v1::Snapshot;
pub use isolated::{OneShot, OneShotError};
pub use tree::Reaper;
pub use warm::PiPrewarm;

use crate::transport::{EXIT_BUDGET, TransportError, read_limited, write_limited};
use core_domain::{CoreError, ports::*};
use core_wire::runner::v1::*;
use process_wrap::tokio::{CommandWrap, KillOnDrop};
use protocol::Protocol;
use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::AsyncReadExt,
    process::{ChildStdin, ChildStdout},
    sync::{Semaphore, mpsc, oneshot},
    time::{Instant, sleep_until, timeout},
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy)]
pub struct Timeouts {
    pub handshake: Duration,
    pub heartbeat: Duration,
    pub inactivity: Duration,
    pub write: Duration,
    pub consumer: Duration,
}
impl Default for Timeouts {
    fn default() -> Self {
        Self {
            handshake: Duration::from_secs(180),
            heartbeat: Duration::from_secs(5),
            inactivity: Duration::from_secs(90),
            write: Duration::from_secs(120),
            consumer: Duration::from_secs(180),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Stage {
    Handshake,
    Initializing,
    Running,
}

pub struct Supervisor {
    pub executable: PathBuf,
    /// Trusted launcher arguments only. Per-run data belongs on the pipe.
    pub arguments: Vec<OsString>,
    pub chat_slots: Arc<Semaphore>,
    pub maintenance_slots: Arc<Semaphore>,
    pub timeouts: Timeouts,
    pub reaper: Reaper,
    pub grace: Duration,
    pub prewarm: Option<PiPrewarm>,
}

fn time_left(deadline: i64) -> core_domain::Result<Duration> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| CoreError::Internal)?;
    Duration::from_millis(deadline.try_into().map_err(|_| CoreError::Invalid)?)
        .checked_sub(now)
        .ok_or(CoreError::Timeout)
}

fn launch_runner(
    executable: &Path,
    arguments: &[OsString],
    kind: core_wire::health::children::Kind,
    slot: tokio::sync::OwnedSemaphorePermit,
    reaper: Reaper,
    preload: bool,
) -> core_domain::Result<tree::Tree> {
    let home = tempfile::tempdir().map_err(|_| CoreError::Internal)?;
    let mut launch = CommandWrap::with_new(executable, |cmd| {
        #[cfg(unix)]
        cmd.process_group(0);
        cmd.args(arguments)
            .current_dir(home.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        apply_child_env(cmd, home.path(), |key| {
            // Synthetic preload fixtures are offline, regardless of CI proxies.
            if cfg!(test) && preload && key != "SystemRoot" {
                None
            } else {
                std::env::var_os(key)
            }
        });
        if preload {
            cmd.env("CORE_PI_PRELOAD", "1");
        }
    });
    if preload && !warm::safe_environment(launch.command()) {
        return Err(CoreError::Invalid);
    }
    launch.wrap(KillOnDrop);
    #[cfg(windows)]
    launch.wrap(process_wrap::tokio::JobObject);
    tree::Tree::spawn(&mut launch, kind, home, slot, reaper)
}

impl Runner for Supervisor {
    async fn start(&self, spec: RunSpec, call: &Call) -> core_domain::Result<RunHandle> {
        let started = Instant::now();
        let deadline = self.validate(&spec, call)?;
        let ticket = tokio::select! {
            biased;
            () = call.cancel.cancelled() => return Err(CoreError::Busy),
            () = sleep_until(deadline.min(call.deadline)) => return Err(CoreError::Timeout),
            ticket = self.reserve(spec.start.mode) => ticket?,
        };
        self.launch(
            spec,
            call,
            ticket,
            (started, deadline),
            Report::AfterReap,
            || Ok(()),
        )
    }
}

enum Report {
    BeforeReap,
    AfterReap,
}

impl Supervisor {
    /// The dispatcher owns admission before claiming a lease. Never wait for
    /// capacity or retry a failed handoff with that lease. Report the protocol
    /// result at EOF while the supervisor continues to own the entire tree.
    pub fn start_reserved(
        &self,
        spec: RunSpec,
        call: &Call,
        ticket: Reservation,
        check: impl FnOnce() -> core_domain::Result<()>,
    ) -> core_domain::Result<RunHandle> {
        let started = Instant::now();
        let deadline = self.validate(&spec, call)?;
        self.launch(
            spec,
            call,
            ticket,
            (started, deadline),
            Report::BeforeReap,
            check,
        )
    }

    fn validate(&self, spec: &RunSpec, call: &Call) -> core_domain::Result<Instant> {
        call.check()?;
        if self.reaper.stopping() {
            return Err(CoreError::Busy);
        }
        let deadline = Instant::now() + time_left(spec.start.deadline)?;
        let start = &spec.start;
        if spec.history.anchor.is_some()
            || spec.run_id.is_empty()
            || spec.run_id.len() > 256
            || !self.executable.is_absolute()
            || self.timeouts.handshake.is_zero()
            || self.timeouts.write.is_zero()
            || self.timeouts.consumer.is_zero()
            || self.timeouts.heartbeat.is_zero()
            || self.timeouts.inactivity <= self.timeouts.heartbeat
            || start.conversation_id.is_empty()
            || start.context_window == 0
            || start.max_output_tokens == 0
            || start.max_output_tokens > start.context_window
            || start.conversation_id != spec.history.checkpoint.conversation_id
            || start.committed_through != spec.history.checkpoint.through
            || match start.mode {
                Mode::Answer => {
                    start.task_id.as_ref().is_none_or(String::is_empty)
                        || start.maintain_reason.is_some()
                }
                Mode::Maintain => start.maintain_reason.is_none() || !start.inputs.is_empty(),
            }
        {
            return Err(CoreError::Invalid);
        }
        Ok(deadline)
    }

    fn launch(
        &self,
        mut spec: RunSpec,
        call: &Call,
        ticket: Reservation,
        (started, deadline): (Instant, Instant),
        report: Report,
        check: impl FnOnce() -> core_domain::Result<()>,
    ) -> core_domain::Result<RunHandle> {
        let admitted = Instant::now();
        let ids = protocol::Ids::history(&spec.history);
        if spec.start.mode == Mode::Maintain {
            spec.start.prepared_handover = None;
        }
        spec.history
            .project_for(&mut spec.start.prepared_handover)
            .map_err(|_| CoreError::Invalid)?;
        let protocol = Protocol::new(&spec, ids).map_err(|_| CoreError::Invalid)?;
        spec.start.inputs.retain(|input| !protocol.replayed(input));
        let history = spec.history;
        call.check()?;
        let kind = match spec.start.mode {
            Mode::Answer => core_wire::health::children::Kind::Chat,
            Mode::Maintain => core_wire::health::children::Kind::Maintenance,
        };
        let prepared = Instant::now();
        let pool = self.pool(spec.start.mode);
        // Projection may be CPU-intensive. Check cancellation again at
        // the last boundary before launching or handing over a warm child.
        let mut stopping = self.reaper.live_guard();
        check()?;
        call.check()?;
        if Instant::now() >= deadline {
            return Err(CoreError::Timeout);
        }
        let resource = self.redeem(ticket, spec.start.mode)?;
        let warm = matches!(resource, Resource::Warm(..));
        let mut tree = match resource {
            Resource::Warm(tree, _) => *tree,
            Resource::Cold(slot) => launch_runner(
                &self.executable,
                &self.arguments,
                kind,
                slot,
                self.reaper.clone(),
                false,
            )?,
        };
        let launched = Instant::now();
        let refill = pool.map(PiPrewarm::refill_handle);
        let child = tree.child()?;
        let input = child.stdin().take().ok_or(CoreError::Internal)?;
        let output = child.stdout().take().ok_or(CoreError::Internal)?;
        let mut stderr = child.stderr().take().ok_or(CoreError::Internal)?;
        let (send, commands) = mpsc::channel(16);
        let (events, recv) = mpsc::channel(16);
        let (finish, outcome) = oneshot::channel();
        let cancel = call.cancel.child_token();
        let handle = RunHandle {
            context: spec.context,
            conversation_id: spec.start.conversation_id.clone(),
            task_id: spec.start.task_id.clone(),
            run_id: spec.run_id.clone(),
            generation: spec.generation,
            cancel: cancel.clone(),
            commands: send,
            events: recv,
            outcome,
        };
        let exited = CancellationToken::new();
        let mut pipe = Pipe {
            exited: exited.clone(),
            run: spec.run_id,
            generation: spec.generation,
            sent: 0,
            received: 0,
            input,
            output: Some(output),
            protocol,
            timeouts: self.timeouts,
            stage: Stage::Handshake,
            startup: Startup {
                started,
                admitted,
                prepared,
                launched,
                warm,
                refill,
            },
            commands,
            events,
            cancellation: None,
            interrupted_write: false,
        };
        let grace = self.grace;
        let closed = pipe.events.clone();
        tokio::spawn(async move {
            // Discard every byte. At most one content-free diagnostic per second.
            let run = core_domain::access::RequestHash::of(pipe.run.as_bytes());
            let drain = tokio::spawn(async move {
                let mut buf = [0; 4096];
                let mut next = Instant::now();
                while let Ok(1..) = stderr.read(&mut buf).await {
                    if Instant::now() >= next {
                        eprintln!(
                            "runner stderr suppressed run_hash={:02x?}",
                            &run.bytes()[..6]
                        );
                        next = Instant::now() + Duration::from_secs(1);
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            });
            let mut reason = CancelReason::User;
            let failed = tokio::select! {
                biased;
                () = cancel.cancelled() => FailureCode::Cancelled,
                _ = stopping.changed() => {reason = CancelReason::Shutdown; FailureCode::Cancelled},
                () = sleep_until(deadline) => {reason = CancelReason::Deadline; FailureCode::Cancelled}
                () = closed.closed() => FailureCode::Cancelled,
                code = async {
                    let drive = pipe.drive(history, spec.start);
                    tokio::pin!(drive);
                    tokio::select! {
                        code = &mut drive => code,
                        () = tree.exited() => {
                            // Preserve any partial read and in-flight event delivery.
                            exited.cancel();
                            drive.await
                        }
                    }
                } => code,
            };
            let result = pipe.protocol.outcome(failed);
            if !exited.is_cancelled() && !pipe.protocol.completed && !pipe.interrupted_write {
                let _ = timeout(
                    grace.min(Duration::from_millis(250)),
                    pipe.send(
                        None,
                        Message::Cancel {
                            reason: pipe.cancellation.unwrap_or(reason),
                        },
                    ),
                )
                .await;
            }
            let stage = pipe.stage;
            let refill_after_reap = pipe.startup.refill.take();
            // Publish before closing the events channel. A slow kill, an
            // inherited pipe or quarantine cannot erase a classified failure.
            let late = match report {
                Report::BeforeReap => {
                    let _ = finish.send(result);
                    None
                }
                Report::AfterReap => Some(finish),
            };
            drop(pipe);
            drop(closed);
            let status = tree.reap(grace).await;
            if let Some(refill) = refill_after_reap {
                refill.request();
            }
            if let Some(status) = status
                && !status.success()
            {
                #[cfg(unix)]
                let signal = std::os::unix::process::ExitStatusExt::signal(&status);
                #[cfg(windows)]
                let signal: Option<i32> = None;
                eprintln!(
                    "runner exit run_hash={:02x?} stage={stage:?} exit_code={:?} signal={signal:?}",
                    &run.bytes()[..6],
                    status.code()
                );
            }
            drain.abort();
            let _ = drain.await;
            if let Some(finish) = late {
                let _ = finish.send(result);
            }
        });
        Ok(handle)
    }
}

struct Startup {
    started: Instant,
    admitted: Instant,
    prepared: Instant,
    launched: Instant,
    warm: bool,
    refill: Option<warm::Refill>,
}

struct Pipe {
    startup: Startup,
    exited: CancellationToken,
    run: String,
    generation: u64,
    interrupted_write: bool,
    sent: u64,
    received: u64,
    input: ChildStdin,
    output: Option<ChildStdout>,
    protocol: Protocol,
    timeouts: Timeouts,
    stage: Stage,
    commands: mpsc::Receiver<RunCommand>,
    cancellation: Option<CancelReason>,
    events: mpsc::Sender<RunEvent>,
}

fn failure(err: TransportError) -> FailureCode {
    match err {
        TransportError::Disconnected => FailureCode::Disconnected,
        TransportError::Protocol(code) => code,
    }
}

impl Pipe {
    async fn send(
        &mut self,
        request_id: Option<String>,
        message: Message,
    ) -> Result<(), FailureCode> {
        self.sent += 1;
        let frame = Frame {
            v: VERSION,
            run: self.run.clone(),
            generation: self.generation,
            seq: self.sent,
            request_id,
            message,
        };
        self.interrupted_write = true;
        let write = write_limited(&mut self.input, &frame, self.protocol.limit);
        if self.stage != Stage::Handshake {
            // A broken stdin can race the last stdout frames. Switch to
            // read-only draining instead of interrupting a buffered Failure.
            tokio::select! {
                () = self.exited.cancelled() => return Ok(()),
                result = async {
                    if self.stage==Stage::Running{timeout(self.timeouts.write,write).await}
                    else {Ok(write.await)} // The entire initialization has one handshake deadline.
                } => match result {
                    Err(_) => return Err(FailureCode::WriteTimeout),
                    Ok(Err(TransportError::Disconnected)) => {
                        self.exited.cancel();
                        return Ok(());
                    }
                    Ok(result) => result.map_err(failure)?,
                }
            }
        } else {
            write.await.map_err(failure)?;
        }
        self.interrupted_write = false;
        Ok(())
    }

    fn check(&mut self, frame: &Frame) -> Result<(), FailureCode> {
        if frame.run != self.run || frame.generation != self.generation {
            return Err(FailureCode::InvalidFrame);
        }
        self.received += 1;
        if frame.seq != self.received {
            return Err(FailureCode::SequenceGap);
        }
        Ok(())
    }

    async fn begin(
        &mut self,
        history: Snapshot,
        start: StartRun,
        budget: &mut Duration,
    ) -> Result<(), FailureCode> {
        let offered = Capabilities {
            session_versions: vec![core_domain::session::v1::VERSION],
            major: VERSION,
            minor: 0,
            engine: "core".into(),
            content_types: ["text", "media", "tool_request", "tool_result"]
                .map(String::from)
                .into(),
            tools: start.tools.iter().map(|t| t.name.clone()).collect(),
            context_tokens: start.context_window,
            max_frame_bytes: MAX_FRAME_BYTES as u32,
            compression: true,
            streaming: true,
            extensions: vec![],
            required: vec![],
        };
        self.send(None, Message::Hello(offered.clone())).await?;
        let response = read_limited(
            self.output.as_mut().ok_or(FailureCode::Disconnected)?,
            MAX_FRAME_BYTES,
            &self.exited,
            budget,
        )
        .await
        .map_err(failure)?;
        self.check(&response)?;
        let Message::Ready(ready) = response.message else {
            return Err(FailureCode::InvalidFrame);
        };
        ready.check(&[])?;
        if ready.engine.is_empty()
            || ready.minor > offered.minor
            || ready.max_frame_bytes > offered.max_frame_bytes
            || ready.session_versions != offered.session_versions
            || ready.tools != offered.tools
            || !ready.streaming
            || !ready.compression
            || ready.context_tokens < offered.context_tokens
            || !offered.tools.iter().all(|t| ready.tools.contains(t))
            || !offered
                .content_types
                .iter()
                .all(|t| ready.content_types.contains(t))
        {
            return Err(FailureCode::UnsupportedCapability);
        }
        let ready_at = Instant::now();
        self.protocol.limit = ready.max_frame_bytes as usize;
        let mut pages = checkpoint::encode(history, self.run.clone(), self.protocol.limit);
        let mut last = false;
        while let Some(chunk) = pages.recv().await {
            let chunk = chunk?;
            last = chunk.last_page && chunk.part + 1 == chunk.parts;
            self.send(None, Message::Checkpoint(chunk)).await?;
        }
        if !last {
            return Err(FailureCode::InvalidFrame);
        }
        let projected = Instant::now();
        self.stage = Stage::Initializing;
        self.send(None, Message::StartRun(Box::new(start))).await?;
        // Attachment reads and receipt lookups may be required to initialize
        // the session. Only these RPCs are valid before Initialized.
        let Some(mut output) = self.output.take() else {
            return Err(FailureCode::Disconnected);
        };
        let exited = self.exited.clone();
        loop {
            let read = read_limited(&mut output, self.protocol.limit, &exited, budget);
            tokio::pin!(read);
            let frame = loop {
                tokio::select! {
                    biased;
                    result=&mut read=>break result.map_err(failure)?,
                    ()=exited.cancelled()=>break read.await.map_err(failure)?,
                    cmd=self.commands.recv()=>self.command(cmd).await?,
                }
            };
            self.check(&frame)?;
            match frame.message {
                Message::Initialized if frame.request_id.is_none() => break,
                Message::ToolLookup { .. }
                | Message::MediaRead { .. }
                | Message::Failure { .. } => self.forward(frame).await?,
                _ => return Err(FailureCode::InvalidFrame),
            }
        }
        self.output = Some(output);
        self.stage = Stage::Running;
        let s = &self.startup;
        eprintln!(
            "runner startup warm={} slot_ms={} prepare_ms={} launch_ms={} ready_ms={} history_ms={} init_ms={} total_ms={}",
            s.warm,
            (s.admitted - s.started).as_millis(),
            (s.prepared - s.admitted).as_millis(),
            (s.launched - s.prepared).as_millis(),
            (ready_at - s.launched).as_millis(),
            (projected - ready_at).as_millis(),
            projected.elapsed().as_millis(),
            s.started.elapsed().as_millis(),
        );
        if let Some(refill) = &s.refill {
            refill.request();
        }
        Ok(())
    }

    async fn drive(&mut self, history: Snapshot, start: StartRun) -> FailureCode {
        let mut budget = EXIT_BUDGET;
        match timeout(
            self.timeouts.handshake,
            self.begin(history, start, &mut budget),
        )
        .await
        {
            Err(_) => return FailureCode::HandshakeTimeout,
            Ok(Err(code)) => return code,
            Ok(Ok(())) => (),
        }
        let Some(mut output) = self.output.take() else {
            return FailureCode::Disconnected;
        };
        self.exchange(&mut output, &mut budget)
            .await
            .err()
            .unwrap_or(FailureCode::Disconnected)
    }

    async fn command(&mut self, cmd: Option<RunCommand>) -> Result<(), FailureCode> {
        let cmd = cmd.ok_or(FailureCode::Cancelled)?;
        if let Message::Cancel { reason } = cmd.message {
            self.cancellation = Some(reason);
            return Err(FailureCode::Cancelled);
        }
        self.protocol.command(&cmd)?;
        if let Message::AddInput(input) = &cmd.message
            && self.protocol.replayed(input)
        {
            return Ok(());
        }
        self.send(cmd.request_id, cmd.message).await
    }

    async fn forward(&mut self, frame: Frame) -> Result<(), FailureCode> {
        if let Some(event) = self.protocol.receive(frame)? {
            timeout(self.timeouts.consumer, self.events.send(event))
                .await
                .map_err(|_| FailureCode::ConsumerTimeout)?
                .map_err(|_| FailureCode::Cancelled)?;
        }
        Ok(())
    }

    async fn exchange(
        &mut self,
        output: &mut ChildStdout,
        budget: &mut Duration,
    ) -> Result<(), FailureCode> {
        let mut ping = tokio::time::interval_at(
            Instant::now() + self.timeouts.heartbeat,
            self.timeouts.heartbeat,
        );
        ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut sent = 0;
        let mut replied = 0;
        let mut last = Instant::now();
        let exited = self.exited.clone();
        loop {
            // Do not drop a partially read prefix on timer or command delivery.
            let read = read_limited(output, self.protocol.limit, &exited, budget);
            tokio::pin!(read);
            let frame = loop {
                tokio::select! {
                    biased;
                    result = &mut read => break result.map_err(failure)?,
                    () = exited.cancelled() => break read.await.map_err(failure)?,
                    () = sleep_until(last+self.timeouts.inactivity) => return Err(FailureCode::HeartbeatTimeout),
                    cmd = self.commands.recv() => {
                        self.command(cmd).await?;
                        if self.protocol.completed {return Ok(());}
                    }
                    _ = ping.tick() => {
                        sent+=1;
                        self.send(None,Message::Ping{nonce:sent}).await?;
                    }
                }
            };
            self.check(&frame)?;
            if let Message::Pong { nonce } = frame.message {
                if nonce <= replied || nonce > sent {
                    return Err(FailureCode::InvalidFrame);
                }
                replied = nonce;
            } else {
                self.forward(frame).await?;
            }
            // Time spent waiting for Core's consumer isn't peer silence.
            last = Instant::now();
        }
    }
}

const LOOPBACK_NO_PROXY: [&str; 3] = ["localhost", "127.0.0.1", "::1"];

fn ensure_loopback_no_proxy(existing: Option<&str>) -> String {
    let base = existing.map(str::trim).unwrap_or("");
    let tokens: Vec<&str> = base
        .split(|c: char| c == ',' || c.is_whitespace())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let missing: Vec<&str> = LOOPBACK_NO_PROXY
        .iter()
        .copied()
        .filter(|need| !tokens.iter().any(|t| t.eq_ignore_ascii_case(need)))
        .collect();
    if missing.is_empty() {
        return existing.unwrap_or_default().to_owned();
    }
    let prefix = base.trim_end_matches(|c: char| c == ',' || c.is_whitespace());
    if prefix.is_empty() {
        missing.join(",")
    } else {
        format!("{prefix},{}", missing.join(","))
    }
}

fn forwarded_no_proxy(upper: Option<&OsStr>, lower: Option<&OsStr>) -> (String, String) {
    let u = upper
        .map(|v| v.to_string_lossy())
        .filter(|s| !s.trim().is_empty());
    let l = lower
        .map(|v| v.to_string_lossy())
        .filter(|s| !s.trim().is_empty());
    let out_upper = ensure_loopback_no_proxy(u.as_deref().or(l.as_deref()));
    let out_lower = ensure_loopback_no_proxy(l.as_deref().or(u.as_deref()));
    (out_upper, out_lower)
}

fn apply_child_env(
    cmd: &mut tokio::process::Command,
    home: &Path,
    mut get: impl FnMut(&str) -> Option<OsString>,
) {
    cmd.env_clear();
    for key in ["HOME", "TMP", "TEMP", "TMPDIR", "USERPROFILE"] {
        cmd.env(key, home);
    }
    cmd.env("PI_CODING_AGENT_DIR", home.join("pi"));
    for key in [
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "NODE_USE_ENV_PROXY",
    ] {
        if let Some(value) = get(key) {
            cmd.env(key, value);
        }
    }
    let upper = get("NO_PROXY");
    let lower = get("no_proxy");
    let (no_proxy_upper, no_proxy_lower) = forwarded_no_proxy(upper.as_deref(), lower.as_deref());
    cmd.env("NO_PROXY", no_proxy_upper);
    cmd.env("no_proxy", no_proxy_lower);
    #[cfg(windows)]
    if let Some(root) = get("SystemRoot") {
        cmd.env("SystemRoot", root);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn no_proxy_appends_missing_loopback_without_altering_existing_entries() {
        assert_eq!(
            forwarded_no_proxy(None, None),
            (
                "localhost,127.0.0.1,::1".into(),
                "localhost,127.0.0.1,::1".into()
            )
        );
        assert_eq!(
            forwarded_no_proxy(Some(OsStr::new("")), Some(OsStr::new("   "))),
            (
                "localhost,127.0.0.1,::1".into(),
                "localhost,127.0.0.1,::1".into()
            )
        );
        // Only NO_PROXY set: mirrored to no_proxy so lowercase-first clients
        // (e.g. undici EnvHttpProxyAgent) do not drop existing entries.
        assert_eq!(
            forwarded_no_proxy(Some(OsStr::new("*.cn,10.0.0.0/8")), None),
            (
                "*.cn,10.0.0.0/8,localhost,127.0.0.1,::1".into(),
                "*.cn,10.0.0.0/8,localhost,127.0.0.1,::1".into()
            )
        );
        // Only no_proxy set with partial loopback: preserves entry and fills missing ones.
        assert_eq!(
            forwarded_no_proxy(None, Some(OsStr::new("internal.test,127.0.0.1"))),
            (
                "internal.test,127.0.0.1,localhost,::1".into(),
                "internal.test,127.0.0.1,localhost,::1".into()
            )
        );
        // Both set independently: each preserves its own values verbatim.
        assert_eq!(
            forwarded_no_proxy(
                Some(OsStr::new("a.test,LOCALHOST")),
                Some(OsStr::new("b.test,::1")),
            ),
            (
                "a.test,LOCALHOST,127.0.0.1,::1".into(),
                "b.test,::1,localhost,127.0.0.1".into()
            )
        );
        // Already complete: returned verbatim.
        assert_eq!(
            forwarded_no_proxy(Some(OsStr::new("a.test,localhost,127.0.0.1,::1")), None),
            (
                "a.test,localhost,127.0.0.1,::1".into(),
                "a.test,localhost,127.0.0.1,::1".into()
            )
        );
        // Port-scoped loopback entries do not satisfy general loopback bypass.
        assert_eq!(
            ensure_loopback_no_proxy(Some("a.test,localhost:8080,127.0.0.1:9000")),
            "a.test,localhost:8080,127.0.0.1:9000,localhost,127.0.0.1,::1"
        );
        // Trailing comma does not produce an empty entry.
        assert_eq!(
            ensure_loopback_no_proxy(Some("a.test,")),
            "a.test,localhost,127.0.0.1,::1"
        );
    }

    #[test]
    fn apply_child_env_sets_sandbox_and_loopback_no_proxy() {
        let home = Path::new("/tmp/pi-sandbox");
        let parent: HashMap<&str, &str> = HashMap::from([
            ("PATH", "/usr/bin"),
            ("NEX_SECRET", "must-not-leak"),
            ("HTTPS_PROXY", "http://127.0.0.1:12001"),
            ("NODE_USE_ENV_PROXY", "1"),
            ("NO_PROXY", ".internal.example"),
        ]);
        let mut cmd = tokio::process::Command::new("node");
        apply_child_env(&mut cmd, home, |k| parent.get(k).map(OsString::from));
        let envs: HashMap<String, String> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(k, v)| {
                Some((
                    k.to_string_lossy().into_owned(),
                    v?.to_string_lossy().into_owned(),
                ))
            })
            .collect();
        assert_eq!(
            envs.get("HOME").map(String::as_str),
            Some("/tmp/pi-sandbox")
        );
        assert_eq!(
            envs.get("PI_CODING_AGENT_DIR").map(String::as_str),
            Some(home.join("pi").to_string_lossy().as_ref())
        );
        assert_eq!(
            envs.get("HTTPS_PROXY").map(String::as_str),
            Some("http://127.0.0.1:12001")
        );
        assert_eq!(
            envs.get("NODE_USE_ENV_PROXY").map(String::as_str),
            Some("1")
        );
        let expected = ".internal.example,localhost,127.0.0.1,::1";
        // Windows Command folds environment names case-insensitively. Check
        // the single effective entry there and both distinct keys on Unix.
        #[cfg(windows)]
        assert_eq!(
            envs.iter()
                .filter(|(name, _)| name.eq_ignore_ascii_case("NO_PROXY"))
                .map(|(_, value)| value.as_str())
                .collect::<Vec<_>>(),
            [expected]
        );
        #[cfg(not(windows))]
        for name in ["NO_PROXY", "no_proxy"] {
            assert_eq!(envs.get(name).map(String::as_str), Some(expected));
        }
        assert!(!envs.contains_key("PATH"));
        assert!(!envs.contains_key("NEX_SECRET"));
    }
}
