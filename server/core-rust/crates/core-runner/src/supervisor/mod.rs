//! One slot covers the whole process tree, including handshaking and reaping.
mod checkpoint;
mod protocol;

use crate::transport::{TransportError, read_frame, write_frame};
use core_domain::{CoreError, ports::*};
use core_wire::runner::v1::*;
use process_wrap::tokio::{ChildWrapper, CommandWrap, KillOnDrop};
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
    pub slots: Arc<Semaphore>,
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
        let slot = tokio::select! {
            biased;
            () = call.cancel.cancelled() => return Err(CoreError::Busy),
            () = sleep_until(deadline.min(call.deadline)) => return Err(CoreError::Timeout),
            slot = self.slots.clone().acquire_owned() => slot.map_err(|_| CoreError::Busy)?,
        };
        spec.history.project().map_err(|_| CoreError::Invalid)?;
        // A queued pre-withdrawal input must not reintroduce a masked body.
        for event in &spec.history.events {
            if matches!(
                event.event,
                core_domain::session::v1::Event::Redaction { .. }
            ) {
                if spec
                    .start
                    .inputs
                    .iter()
                    .any(|input| input.event_id == event.event_id)
                {
                    return Err(CoreError::Conflict);
                }
                spec.start.prepared_handover = None;
            }
        }
        let history =
            checkpoint::split(&spec.run_id, &spec.history).map_err(|_| CoreError::TooLarge)?;
        let protocol = Protocol::new(&spec);
        let home = tempfile::tempdir().map_err(|_| CoreError::Internal)?;
        let mut launch = CommandWrap::with_new(&self.executable, |cmd| {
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
        #[cfg(unix)]
        launch.wrap(process_wrap::tokio::ProcessGroup::leader());
        call.check()?;
        let mut child = launch.spawn().map_err(|_| CoreError::Internal)?;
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
        };
        let grace = self.grace;
        let handshake = self.handshake;
        tokio::spawn(async move {
            // Discard every byte. At most one content-free diagnostic per second.
            let drain = tokio::spawn(async move {
                let mut buf = [0; 4096];
                let mut next = Instant::now();
                while let Ok(1..) = stderr.read(&mut buf).await {
                    if Instant::now() >= next {
                        eprintln!("runner stderr suppressed");
                        next = Instant::now() + Duration::from_secs(1);
                    }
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
            if !pipe.protocol.completed {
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
            reap(&mut *child, grace).await;
            drain.abort();
            let _ = drain.await;
            drop(child);
            drop(home);
            drop(slot);
            let _ = finish.send(result);
        });
        Ok(handle)
    }
}

async fn reap(child: &mut dyn ChildWrapper, grace: Duration) {
    let exited = matches!(timeout(grace, child.wait()).await, Ok(Ok(_)));
    // Unix wait can reap the leader while its grandchildren still hold files.
    if !exited || cfg!(unix) {
        let _ = child.start_kill();
        if !exited {
            let _ = child.wait().await;
        }
    }
}

struct Pipe {
    run: String,
    generation: u64,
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
        timeout(self.heartbeat, write_frame(&mut self.input, &frame))
            .await
            .map_err(|_| FailureCode::HeartbeatTimeout)?
            .map_err(failure)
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
        history: Vec<Checkpoint>,
        start: StartRun,
    ) -> Result<(), FailureCode> {
        let offered = Capabilities {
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
            || ready.max_frame_bytes != offered.max_frame_bytes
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
        for chunk in history {
            self.send(None, Message::Checkpoint(chunk)).await?;
        }
        self.send(None, Message::StartRun(Box::new(start))).await
    }

    async fn drive(
        &mut self,
        history: Vec<Checkpoint>,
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
            let frame = read_frame(output);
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
                        if let Message::Pong { nonce } = frame.message {
                            if waiting.take() != Some(nonce) {
                                return Err(FailureCode::InvalidFrame);
                            }
                        } else if let Some(event) = self.protocol.receive(frame)? {
                            timeout(self.heartbeat, self.events.send(event)).await
                                .map_err(|_| FailureCode::LimitExceeded)?
                                .map_err(|_| FailureCode::Cancelled)?;
                        }
                        break;
                    }
                }
            }
        }
    }
}
