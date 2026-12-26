//! One slot covers the whole process tree, including handshaking and reaping.
mod checkpoint;
mod protocol;
mod tree;
use core_domain::session::v1::Snapshot;

use crate::transport::{TransportError, read_frame, read_limited, write_limited};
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

pub struct Supervisor {
    pub executable: PathBuf,
    /// Trusted launcher arguments only. Per-run data belongs on the pipe.
    pub arguments: Vec<OsString>,
    pub chat_slots: Arc<Semaphore>,
    pub maintenance_slots: Arc<Semaphore>,
    pub handshake: Duration,
    pub heartbeat: Duration,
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
        let deadline = Instant::now() + time_left(spec.start.deadline)?;
        let start = &spec.start;
        if spec.run_id.is_empty()
            || spec.run_id.len() > 256
            || !self.executable.is_absolute()
            || self.heartbeat.is_zero()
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
        // A later valid handover may cut the tombstone out of the selected
        // tail. Never forward a prepared body from an unverified privacy epoch.
        if spec
            .history
            .events
            .iter()
            .any(|r| matches!(r.event, core_domain::session::v1::Event::Redaction { .. }))
        {
            spec.start.prepared_handover = None;
        }
        spec.history.project().map_err(|_| CoreError::Invalid)?;
        let protocol = Protocol::new(&spec, ids).map_err(|_| CoreError::Invalid)?;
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
            #[cfg(windows)]
            if let Some(root) = std::env::var_os("SystemRoot") {
                cmd.env("SystemRoot", root);
            }
        });
        launch.wrap(KillOnDrop);
        #[cfg(windows)]
        launch.wrap(process_wrap::tokio::JobObject);
        call.check()?;
        let mut tree =
            tree::Tree::new(launch.spawn().map_err(|_| CoreError::Internal)?, home, slot)?;
        let child = &mut tree.child;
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
        let mut pipe = Pipe {
            run: spec.run_id,
            generation: spec.generation,
            sent: 0,
            received: 0,
            input,
            output: Some(output),
            protocol,
            heartbeat: self.heartbeat,
            commands,
            events,
            cancellation: None,
            interrupted_write: false,
        };
        let grace = self.grace;
        let handshake = self.handshake;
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
                code = pipe.drive(history, spec.start, handshake) => code,
            };
            let result = pipe.protocol.outcome(failed);
            if !pipe.protocol.completed && !pipe.interrupted_write {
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
            drop(pipe);
            tree.reap(grace).await;
            drain.abort();
            let _ = drain.await;
            let _ = finish.send(result);
        });
        Ok(handle)
    }
}

struct Pipe {
    run: String,
    generation: u64,
    interrupted_write: bool,
    sent: u64,
    received: u64,
    input: ChildStdin,
    output: Option<ChildStdout>,
    protocol: Protocol,
    heartbeat: Duration,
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
        timeout(
            self.heartbeat,
            write_limited(&mut self.input, &frame, self.protocol.limit),
        )
        .await
        .map_err(|_| FailureCode::HeartbeatTimeout)?
        .map_err(failure)?;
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

    async fn begin(&mut self, history: Snapshot, start: StartRun) -> Result<(), FailureCode> {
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
        let response = read_frame(self.output.as_mut().ok_or(FailureCode::Disconnected)?)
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
        self.send(None, Message::StartRun(Box::new(start))).await
    }

    async fn drive(
        &mut self,
        history: Snapshot,
        start: StartRun,
        handshake: Duration,
    ) -> FailureCode {
        match timeout(handshake, self.begin(history, start)).await {
            Err(_) => return FailureCode::HeartbeatTimeout,
            Ok(Err(code)) => return code,
            Ok(Ok(())) => (),
        }
        // Keep a partial length prefix alive across pings and outbound commands.
        let Some(mut output) = self.output.take() else {
            return FailureCode::Disconnected;
        };
        self.exchange(&mut output)
            .await
            .err()
            .unwrap_or(FailureCode::Disconnected)
    }

    async fn exchange(&mut self, output: &mut ChildStdout) -> Result<(), FailureCode> {
        let mut ping = tokio::time::interval_at(Instant::now() + self.heartbeat, self.heartbeat);
        ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut waiting = None;
        loop {
            let frame = read_limited(output, self.protocol.limit);
            tokio::pin!(frame);
            loop {
                tokio::select! {
                    _ = ping.tick() => {
                        if waiting.is_some() {
                            return Err(FailureCode::HeartbeatTimeout);
                        }
                        let nonce = self.sent + 1;
                        waiting = Some(nonce);
                        self.send(None, Message::Ping { nonce }).await?;
                    }
                    cmd = self.commands.recv() => {
                        let cmd = cmd.ok_or(FailureCode::Cancelled)?;
                        if let Message::Cancel { reason } = cmd.message {
                            self.cancellation = Some(reason);
                            return Err(FailureCode::Cancelled);
                        }
                        self.protocol.command(&cmd)?;
                        self.send(cmd.request_id, cmd.message).await?;
                        if self.protocol.completed {
                            return Ok(());
                        }
                    }
                    frame = &mut frame => {
                        let frame = frame.map_err(failure)?;
                        self.check(&frame)?;
                        ping.reset();
                        if let Message::Pong { nonce } = frame.message {
                            if waiting.take() != Some(nonce) {
                                return Err(FailureCode::InvalidFrame);
                            }
                        } else if let Some(event) = self.protocol.receive(frame)? {
                            timeout(self.heartbeat, self.events.send(event)).await
                                .map_err(|_| FailureCode::LimitExceeded)?
                                .map_err(|_| FailureCode::Cancelled)?;
                            ping.reset();
                        }
                        break;
                    }
                }
            }
        }
    }
}
