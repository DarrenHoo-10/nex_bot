pub mod doubao;
pub mod google;
use crate::http::{ApiError, AppState, Required, Route, StreamContext, Timeout, jobs};
use axum::{
    extract::{
        State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::Uri,
    response::Response,
    routing::get,
};
use core_domain::{
    CoreError, Result,
    access::{WorkspaceContext, WriteFence},
    domains::{
        dictation::*,
        sync_push::{Pending, now_ms, session},
    },
};
use core_store::{
    Store, WriteTx,
    domains::dictation::DictationResult,
    events::{Effect, EffectKey},
    postgres::Attempt,
};
use core_wire::domains::dictation::{Event, FRAME_LIMIT, Failure, PATH};
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::mpsc,
    time::{Instant, sleep_until, timeout, timeout_at},
};

pub const ROUTES: &[Route] = &[Route::new(PATH, Timeout::Stream, || get(open)).write()];
pub const JOBS: &[jobs::Job] = &[
    jobs::Job {
        name: "dictation.warm",
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::LongLived(Duration::from_secs(60)),
        stop: jobs::Stop::Cancel,
        wake_topics: &[],
        run: |run| {
            Box::pin(async move {
                let service = run.state.service::<Dictation>()?;
                if let Some(p) = &service.provider {
                    if matches!(run.phase, jobs::Phase::Recover) {
                        return Ok(None);
                    }
                    let _warmup = run.effect_permit().await?;
                    timeout(HANDSHAKE, p.warmup())
                        .await
                        .map_err(|_| CoreError::Timeout)??;
                }
                Ok(None)
            })
        },
    },
    jobs::Job {
        name: "dictation.recover",
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::Due,
        stop: jobs::Stop::Cancel,
        wake_topics: &["dictation.recover"],
        run: |run| {
            Box::pin(async move {
                let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
                let more = tx
                    .recover_delivery_page(core_store::domains::sync_push::DeliveryQueue::Dictation)
                    .await?;
                tx.commit().await?;
                Ok(Some(
                    Instant::now()
                        + if more {
                            Duration::ZERO
                        } else {
                            Duration::from_secs(15)
                        },
                ))
            })
        },
    },
];

pub struct Dictation {
    pub permits: Permits,
    pub access: Arc<dyn Access>,
    pub provider: Option<Arc<dyn Provider>>,
    pub account_workspaces: bool,
}
fn env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}
pub fn configured_provider() -> Option<Arc<dyn Provider>> {
    let hotwords = std::env::var("NEXBOT_DICTATION_HOTWORDS")
        .unwrap_or_else(|_| "NexBot,NexAgent".into())
        .split([',', '，', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    match env("NEXBOT_DICTATION_PROVIDER")
        .unwrap_or_else(|| "doubao".into())
        .to_ascii_lowercase()
        .as_str()
    {
        "doubao" => Some(Arc::new(doubao::Doubao::from_environment(hotwords)?)),
        "google" => Some(Arc::new(google::Google::from_environment(hotwords)?)),
        _ => None,
    }
}
async fn open(
    State(app): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    Required(stream): Required<StreamContext>,
    uri: Uri,
    upgrade: WebSocketUpgrade,
) -> std::result::Result<Response, ApiError> {
    if uri.query().is_some() {
        return Err(CoreError::NotFound.into());
    }
    let service = app.service::<Dictation>()?;
    let permit = service.permits.acquire(
        ctx.wid(),
        session(&ctx)?,
        ctx.request_id(),
        if service.account_workspaces { 2 } else { 4 },
    )?;
    let mut call = stream.operation();
    call.deadline = Instant::now() + HANDSHAKE;
    let login = timeout_at(call.deadline, service.access.session(&ctx, &call))
        .await
        .map_err(|_| CoreError::Busy)??;
    if login.expires_at <= now_ms() || login.revoked.is_cancelled() {
        return Err(CoreError::Unauthorized.into());
    }
    Ok(upgrade
        .max_message_size(FRAME_LIMIT)
        .on_upgrade(move |mut socket| async move {
            if permit.activate().is_err()
                || login.revoked.is_cancelled()
                || login.expires_at <= now_ms()
            {
                if permit.cancelled.is_cancelled()
                    || login.revoked.is_cancelled()
                    || login.expires_at <= now_ms()
                {
                    let frame = Message::Text(r#"{"type":"error","code":"unauthorized"}"#.into());
                    let _ = timeout(Duration::from_secs(1), socket.send(frame)).await;
                }
                let _ = timeout(Duration::from_secs(1), socket.send(Message::Close(None))).await;
                return;
            }
            let mut utterance = Utterance {
                app,
                ctx,
                fence,
                attempt: None,
                dispatched: false,
            };
            // Cancellation stops audio immediately. Keep the HTTP drain guard
            // until the last attempt has been recorded, even during shutdown.
            let mut cancelled = false;
            let result = tokio::select! {
                biased;
                ()=stream.cancelled()=>false,
                result=utterance.run(&mut socket,&service,&login,&permit,&mut cancelled)=>result,
            };
            drop(permit);
            // Neither a stalled peer nor a busy database should delay the other.
            let (_, recorded) = tokio::join!(
                timeout(Duration::from_secs(1), socket.send(Message::Close(None))),
                utterance.record(result, cancelled)
            );
            if recorded.is_err() {
                // Lease recovery will quarantine a sending attempt. Never retry PCM.
                eprintln!("WARN: dictation receipt deferred to recovery");
            }
            drop(stream);
        }))
}
struct Utterance {
    app: AppState,
    ctx: WorkspaceContext,
    fence: WriteFence,
    attempt: Option<Attempt>,
    dispatched: bool,
}
impl Utterance {
    /// Only the unique live stream owns the PCM. An interrupted attempt has
    /// no replayable payload and may never be claimed by another connection.
    async fn begin(&mut self) -> Result<()> {
        let store = self.app.store()?;
        let stream = self.ctx.request_id().to_string();
        let kind = format!("dictation.{stream}");
        let key = EffectKey::new("dictation", &stream, "stt", 0)?;
        let mut tx = store.write(&self.ctx, &self.fence).await?;
        let session_hash = core_domain::legacy_digest::hash(session(&self.ctx)?);
        tx.retire_dictation(&session_hash, &stream).await?;
        tx.enqueue(Effect {
            wid: self.ctx.wid(),
            key: key.clone(),
            kind: kind.clone(),
            payload_ref: session_hash,
            due_ms: now_ms(),
        })
        .await?;
        let attempt = tx
            .claim_due(&kind, 1)
            .await?
            .pop()
            .filter(|a| a.key == key)
            .ok_or(CoreError::Conflict)?;
        // Cancellation may race either COMMIT. Remember the exact attempt
        // before committing so the drain can release a pre-provider claim.
        self.attempt = Some(attempt);
        tx.commit().await?;
        let mut tx = store.write(&self.ctx, &self.fence).await?;
        tx.sending_for(
            self.attempt.as_ref().ok_or(CoreError::Internal)?,
            Duration::from_secs(350),
        )
        .await?;
        tx.commit().await?;
        store.validate(&self.ctx, &self.fence).await
    }
    async fn record(self, finalized: bool, cancelled: bool) -> Result<()> {
        if let Some(a) = self.attempt {
            let store = self.app.store()?;
            if !self.dispatched {
                let mut tx = store.write(&self.ctx, &self.fence).await?;
                tx.abort_unsent_dictation(&a).await?;
                tx.commit().await?;
                return Ok(());
            }
            let result = if finalized {
                DictationResult::Final(&a)
            } else if cancelled {
                DictationResult::Cancelled(&a)
            } else {
                DictationResult::Interrupted(&a)
            };
            store
                .register_result(&self.ctx, &self.fence, &result)
                .await?;
        }
        Ok(())
    }
    async fn run(
        &mut self,
        ws: &mut WebSocket,
        service: &Dictation,
        login: &Login,
        permit: &Permit,
        cancelled: &mut bool,
    ) -> bool {
        use futures_util::StreamExt;
        let mut stream = Stream::default();
        let mut utterance = Some(self);
        let (mut sink, mut incoming) = ws.split();
        let (out, mut output) = mpsc::channel::<Event>(16);
        // Keep receiving cancel/revocation while the peer drains a transcript.
        let mut writer = Box::pin(async {
            while let Some(event) = output.recv().await {
                send(&mut sink, &event).await?;
            }
            Ok::<(), CoreError>(())
        });
        let mut upstream: Option<Pending<'_, ()>> = None;
        let mut queue = None;
        let capacity = Arc::new(tokio::sync::Semaphore::new(MAX_QUEUE));
        let mut provider_failed = false;
        let mut upstream_cutoff = None;
        let (events, mut replies) = mpsc::channel(16);
        let expires = Instant::now()
            + Duration::from_millis(
                login.expires_at.saturating_sub(now_ms()).clamp(0, 86400000) as u64
            );
        let last = loop {
            if provider_failed && replies.is_empty() {
                break Some(Event::Error {
                    code: Failure::Failed,
                });
            }
            let action = tokio::select! {
            biased;
            ()=permit.cancelled.cancelled()=>Stream::error(Failure::Unauthorized),
            ()=login.revoked.cancelled()=>Stream::error(Failure::Unauthorized),
            ()=sleep_until(expires)=>Stream::error(Failure::Unauthorized),
            ()=sleep_until(stream.next_timeout())=>stream.timeout(),
            _=&mut writer=>return false,
            // select! captures guards once. Re-arm the reply branch when
            // the writer frees capacity without another input frame.
            _=out.reserve(),if out.capacity()==0=>continue,
            item=replies.recv(),if out.capacity()>0=>item.map_or_else(||Stream::error(Failure::Failed),|v|stream.provider(v)),
            _=async{if let Some(run)=&mut upstream{run.await.ok()}else{std::future::pending().await}},if upstream.is_some()=>{
                upstream=None;
                provider_failed=true;
                continue
            },
            input=incoming.next()=>match input{
                Some(Ok(Message::Text(s)))=>stream.command(&s),
                Some(Ok(Message::Binary(data)))=>stream.audio(&data),
                Some(Ok(Message::Ping(_)|Message::Pong(_)))=>continue,
                _=>break None
            }
            };
            match action {
                Action::Ignore => {}
                Action::End(output) => {
                    *cancelled = output.is_none();
                    break output;
                }
                Action::Start => {
                    let Some(p) = &service.provider else {
                        break Some(Event::Error {
                            code: Failure::Unavailable,
                        });
                    };
                    let Some(start) = utterance.take() else {
                        return false;
                    };
                    let (send, rx) = audio_queue();
                    upstream_cutoff = p.half_close_after().map(|delay| Instant::now() + delay);
                    queue = Some(send);
                    let events = events.clone();
                    upstream = Some(Box::pin(async move {
                        start.begin().await?;
                        start.dispatched = true;
                        p.recognize(rx, events).await
                    }));
                }
                Action::Audio(pcm, last) => {
                    // The Google RPC deliberately half-closes five seconds before
                    // the client limit. Continue draining late client audio.
                    if upstream_cutoff.is_some_and(|t| Instant::now() >= t) {
                        continue;
                    }
                    if !queue.as_ref().is_some_and(|tx| {
                        queued(pcm, &capacity).is_ok_and(|chunk| tx.try_send(chunk).is_ok())
                            && (!last || tx.try_send(Input::Finish).is_ok())
                    }) {
                        break Some(Event::Error {
                            code: Failure::Failed,
                        });
                    }
                }
                Action::Finish => {
                    if upstream_cutoff.is_some_and(|t| Instant::now() >= t) {
                        continue;
                    }
                    if !queue
                        .as_ref()
                        .is_some_and(|tx| tx.try_send(Input::Finish).is_ok())
                    {
                        break Some(Event::Error {
                            code: Failure::Failed,
                        });
                    }
                }
                Action::Send(e) => {
                    if out.try_send(e).is_err() {
                        break None;
                    }
                }
            }
        };
        drop(upstream);
        drop(out);
        let Some(mut terminal) = last else {
            return false;
        };
        if !matches!(
            terminal,
            Event::Error {
                code: Failure::Unauthorized
            }
        ) {
            let revoked = tokio::select! {
                biased;
                ()=login.revoked.cancelled()=>true,
                ()=permit.cancelled.cancelled()=>true,
                ()=sleep_until(expires)=>true,
                done=timeout(Duration::from_secs(5),&mut writer)=>{
                    if !matches!(done,Ok(Ok(()))){return false}
                    false
                }
            };
            if revoked {
                terminal = Event::Error {
                    code: Failure::Unauthorized,
                }
            }
        }
        drop(writer);
        let _ = send(&mut sink, &terminal).await;
        matches!(terminal, Event::Transcript { last: true, .. })
    }
}
fn audio_queue() -> (mpsc::Sender<Input>, mpsc::Receiver<Input>) {
    // PCM16 permits two-byte packets. The byte semaphore is authoritative,
    // with a separate slot for Finish even at the full four-second limit.
    mpsc::channel(MAX_QUEUE / 2 + 1)
}
async fn send(
    ws: &mut futures_util::stream::SplitSink<&mut WebSocket, Message>,
    event: &Event,
) -> Result<()> {
    use futures_util::SinkExt;
    let text = serde_json::to_string(event).map_err(|_| CoreError::Internal)?;
    timeout(Duration::from_secs(5), ws.send(Message::Text(text.into())))
        .await
        .map_err(|_| CoreError::Timeout)?
        .map_err(|_| CoreError::Busy)
}
async fn emit(tx: &mpsc::Sender<Event>, event: Event) -> Result<()> {
    timeout(Duration::from_secs(5), tx.send(event))
        .await
        .map_err(|_| CoreError::Timeout)?
        .map_err(|_| CoreError::Busy)
}
#[cfg(test)]
mod tests;
