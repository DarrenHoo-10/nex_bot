use super::*;
use axum::{
    body::{Body, Bytes},
    http::HeaderMap,
};
use core_store::postgres::Notice;
use core_wire::domains::sync_push::{Delta, Snapshot};
use futures_util::stream;
use std::{collections::HashMap, convert::Infallible, sync::Mutex};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, broadcast, mpsc},
    time::{Instant, timeout_at},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

struct Packet {
    data: Bytes,
    _budget: OwnedSemaphorePermit,
    at: Instant,
}
struct Subscriber {
    wid: Uuid,
    session: String,
    bot: String,
    conversation: String,
    incremental: bool,
    sender: mpsc::Sender<Packet>,
    budget: Arc<Semaphore>,
    revoked: CancellationToken,
    slow: CancellationToken,
    last_refresh: Option<Instant>,
}
#[derive(Default)]
pub struct Streams(Mutex<HashMap<Uuid, Subscriber>>);
impl Streams {
    pub fn revoke(&self, wid: Uuid, session: &str) {
        if let Ok(map) = self.0.lock() {
            for sub in map
                .values()
                .filter(|s| s.wid == wid && s.session == session)
            {
                sub.revoked.cancel()
            }
        }
    }
    /// D08 supplies the masked chunk and D07's task origin/topic classification.
    pub fn publish(
        &self,
        wid: Uuid,
        bot: &str,
        conversation: &str,
        topic: bool,
        group_execution: bool,
        delta: &Delta,
    ) {
        if group_execution {
            return;
        }
        let Ok(raw) = serde_json::to_string(delta) else {
            return;
        };
        let frame = Bytes::from(format!("event: delta\ndata: {raw}\n\n"));
        let Ok(mut map) = self.0.lock() else { return };
        for sub in map
            .values_mut()
            .filter(|s| s.wid == wid && !s.revoked.is_cancelled() && !s.slow.is_cancelled())
        {
            let data = if sub.incremental {
                if bot != sub.bot
                    || if sub.conversation.is_empty() {
                        topic
                    } else {
                        conversation != sub.conversation
                    }
                {
                    continue;
                }
                frame.clone()
            } else {
                if sub
                    .last_refresh
                    .is_some_and(|t| t.elapsed() < Duration::from_secs(1))
                {
                    continue;
                }
                sub.last_refresh = Some(Instant::now());
                Bytes::new()
            };
            let Ok(permit) = sub
                .budget
                .clone()
                .try_acquire_many_owned(data.len().min(256001) as u32)
            else {
                sub.slow.cancel();
                continue;
            };
            if sub
                .sender
                .try_send(Packet {
                    data,
                    _budget: permit,
                    at: Instant::now(),
                })
                .is_err()
            {
                sub.slow.cancel()
            }
        }
    }
}
struct Connection {
    key: Uuid,
    app: AppState,
    sync: Arc<Sync>,
    ctx: WorkspaceContext,
    stream: http::StreamContext,
    bot: String,
    conversation: String,
    rx: mpsc::Receiver<Packet>,
    notices: broadcast::Receiver<Notice>,
    revoked: CancellationToken,
    slow: CancellationToken,
    first: Option<Bytes>,
    cursor: i64,
    heartbeat: Instant,
}
impl Drop for Connection {
    fn drop(&mut self) {
        if let Ok(mut map) = self.sync.streams.0.lock() {
            map.remove(&self.key);
        }
    }
}
fn change(s: &Snapshot) -> core_domain::Result<Bytes> {
    let data = serde_json::to_string(s).map_err(|_| CoreError::Internal)?;
    Ok(Bytes::from(format!(
        "id: {}\nevent: change\ndata: {data}\n\n",
        s.cursor
    )))
}
impl Connection {
    async fn next(&mut self) -> core_domain::Result<Bytes> {
        if self.revoked.is_cancelled() {
            return Err(CoreError::Unauthorized);
        }
        if self.slow.is_cancelled() {
            return Err(CoreError::Busy);
        }
        if let Some(first) = self.first.take() {
            return Ok(first);
        }
        loop {
            let mut refresh = false;
            let packet = tokio::select! {
            biased;
            ()=self.revoked.cancelled()=>return Err(CoreError::Unauthorized),
            ()=self.slow.cancelled()=>return Err(CoreError::Busy),
            ()=self.stream.cancelled()=>return Err(CoreError::Busy),
            ()=tokio::time::sleep_until(self.heartbeat)=>{self.heartbeat=Instant::now()+Duration::from_secs(15);refresh=true;None},
            notice=self.notices.recv()=>match notice{
            Ok(n) if n.wid!=self.ctx.wid()||n.topic!="state"||n.cursor.0<=self.cursor as u64=>continue,
            Err(broadcast::error::RecvError::Closed)=>return Err(CoreError::Busy),
            _=>None
            },
            packet=self.rx.recv()=>Some(packet.ok_or(CoreError::Busy)?)
            };
            let call = self.stream.operation();
            let data = timeout_at(call.deadline, async {
                self.sync
                    .access
                    .verify(&self.ctx, &self.bot, &self.conversation, &call)
                    .await?;
                if let Some(packet) = packet {
                    if packet.at.elapsed() > Duration::from_secs(15) {
                        return Err(CoreError::Busy);
                    }
                    if !packet.data.is_empty() {
                        return Ok(Some(packet.data));
                    }
                    refresh = true;
                }
                let snap = self
                    .app
                    .store()?
                    .read(&self.ctx)
                    .await?
                    .sync_head(
                        &self.app.config()?.core_id,
                        &self.sync.workspace_core_id,
                        now_ms(),
                    )
                    .await?
                    .snapshot;
                if !refresh && snap.cursor <= self.cursor {
                    return Ok(None);
                }
                self.cursor = snap.cursor;
                change(&snap).map(Some)
            })
            .await
            .map_err(|_| CoreError::Timeout)??;
            if self.revoked.is_cancelled() {
                return Err(CoreError::Unauthorized);
            }
            if self.slow.is_cancelled() {
                return Err(CoreError::Busy);
            }
            if let Some(bytes) = data {
                return Ok(bytes);
            }
        }
    }
}
pub(super) async fn open(
    State(app): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(stream): Required<http::StreamContext>,
    LegacyQuery(mut q): LegacyQuery<Query>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let session = session(&ctx)?.to_owned();
    let sync = app.service::<Sync>()?;
    // Register before opening the snapshot. A commit racing the handshake is
    // covered by either REPEATABLE READ or the buffered notice (possibly both).
    let notices = app.store()?.subscribe();
    let key = Uuid::new_v4();
    let (sender, rx) = mpsc::channel(64);
    let revoked = CancellationToken::new();
    let slow = CancellationToken::new();
    let incremental = q.incremental == "1";
    let mut connection = Connection {
        key,
        app,
        sync: sync.clone(),
        ctx,
        stream,
        bot: String::new(),
        conversation: String::new(),
        rx,
        notices,
        revoked: revoked.clone(),
        slow: slow.clone(),
        first: None,
        cursor: 0,
        heartbeat: Instant::now() + Duration::from_secs(15),
    };
    {
        let mut map = sync.streams.0.lock().map_err(|_| CoreError::Internal)?;
        if map.len() >= 512 || map.values().filter(|s| s.session == session).count() >= 16 {
            return Err(CoreError::RateLimited.into());
        }
        map.insert(
            key,
            Subscriber {
                wid: connection.ctx.wid(),
                session,
                bot: q.bot.trim().into(),
                conversation: q.conversation_id.trim().into(),
                incremental,
                sender,
                budget: Arc::new(Semaphore::new(256000)),
                revoked,
                slow,
                last_refresh: None,
            },
        );
    }
    let mut tx = connection.app.store()?.read(&connection.ctx).await?;
    bootstrap(&sync, &mut tx, &mut q).await?;
    if incremental {
        connection.bot = optional(&q.bot, 100)?;
        connection.conversation = optional(&q.conversation_id, 100)?;
        if connection.bot.is_empty() {
            let mut map = sync.streams.0.lock().map_err(|_| CoreError::Internal)?;
            if let Some(sub) = map.get_mut(&key) {
                sub.bot.clear()
            }
            while connection.rx.try_recv().is_ok() {}
        }
    }
    let raw = match headers.get("last-event-id") {
        Some(h) => h.to_str().ok().and_then(after),
        None => after(&q.after),
    };
    let initial = tx
        .sync_head(
            &connection.app.config()?.core_id,
            &sync.workspace_core_id,
            now_ms(),
        )
        .await?
        .reconnect(raw);
    drop(tx);
    let call = connection.stream.operation();
    timeout_at(
        call.deadline,
        sync.access.verify(
            &connection.ctx,
            &connection.bot,
            &connection.conversation,
            &call,
        ),
    )
    .await
    .map_err(|_| CoreError::Timeout)??;
    connection.cursor = initial.cursor;
    connection.first = Some(change(&initial)?);
    let body = stream::unfold(Some(connection), |state| async move {
        let mut conn = state?;
        match conn.next().await {
            Ok(bytes) => Some((Ok::<_, Infallible>(bytes), Some(conn))),
            Err(CoreError::Unauthorized | CoreError::Forbidden) => Some((
                Ok(Bytes::from_static(b"event: revoked\ndata: {}\n\n")),
                None,
            )),
            _ => None,
        }
    });
    Response::builder()
        .header("content-type", "text/event-stream")
        .header("cache-control", "no-store")
        .header("connection", "keep-alive")
        .header("x-accel-buffering", "no")
        .body(Body::from_stream(body))
        .map_err(|_| CoreError::Internal.into())
}
