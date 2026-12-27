//! One slot covers the whole process tree, including handshaking and reaping.
mod checkpoint;
mod isolated;
mod protocol;
mod tree;
use core_domain::session::v1::Snapshot;
pub use isolated::{OneShot, OneShotError};
pub use tree::Reaper;

use crate::transport::{EXIT_BUDGET, TransportError, read_limited, write_limited};
use core_domain::{CoreError, ports::*};
use core_wire::runner::v1::*;
use process_wrap::tokio::{CommandWrap, KillOnDrop};
use protocol::Protocol;
use std::{
    ffi::OsString,
    path::PathBuf,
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
}

fn time_left(deadline: i64) -> core_domain::Result<Duration> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| CoreError::Internal)?;
    Duration::from_millis(deadline.try_into().map_err(|_| CoreError::Invalid)?)
        .checked_sub(now)
        .ok_or(CoreError::Timeout)
}

impl Runner for Supervisor {
    async fn start(&self, mut spec: RunSpec, call: &Call) -> core_domain::Result<RunHandle> {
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
        let slots = match start.mode {
            Mode::Answer => &self.chat_slots,
            Mode::Maintain => &self.maintenance_slots,
        };
        let slot = tokio::select! {
            biased;
            () = call.cancel.cancelled() => return Err(CoreError::Busy),
            () = sleep_until(deadline.min(call.deadline)) => return Err(CoreError::Timeout),
            slot = slots.clone().acquire_owned() => slot.map_err(|_| CoreError::Busy)?,
        };
        let ids = protocol::Ids::history(&spec.history);
        if start.mode == Mode::Maintain {
            spec.start.prepared_handover = None;
        }
        spec.history
            .project_for(&mut spec.start.prepared_handover)
            .map_err(|_| CoreError::Invalid)?;
        let protocol = Protocol::new(&spec, ids).map_err(|_| CoreError::Invalid)?;
        spec.start.inputs.retain(|input| !protocol.replayed(input));
        let history = spec.history;
        let home = tempfile::tempdir().map_err(|_| CoreError::Internal)?;
        let mut launch = CommandWrap::with_new(&self.executable, |cmd| {
            #[cfg(unix)]
            cmd.process_group(0);
            cmd.args(&self.arguments)
                .env_clear()
                .current_dir(home.path())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            for key in ["HOME", "TMP", "TEMP", "TMPDIR", "USERPROFILE"] {
                cmd.env(key, home.path());
            }
            cmd.env("PI_CODING_AGENT_DIR", home.path().join("pi"));
            for key in [
                "HTTP_PROXY",
                "http_proxy",
                "HTTPS_PROXY",
                "https_proxy",
                "NO_PROXY",
                "no_proxy",
                "NODE_USE_ENV_PROXY",
            ] {
                if let Some(value) = std::env::var_os(key) {
                    cmd.env(key, value);
                }
            }
            #[cfg(windows)]
            if let Some(root) = std::env::var_os("SystemRoot") {
                cmd.env("SystemRoot", root);
            }
        });
        launch.wrap(KillOnDrop);
        #[cfg(windows)]
        launch.wrap(process_wrap::tokio::JobObject);
        call.check()?;
        let mut tree = tree::Tree::new(
            launch.spawn().map_err(|_| CoreError::Internal)?,
            home,
            slot,
            self.reaper.clone(),
        )?;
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
            drop(pipe);
            drop(closed);
            let status = tree.reap(grace).await;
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
            let _ = finish.send(result);
        });
        Ok(handle)
    }
}

struct Pipe {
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
