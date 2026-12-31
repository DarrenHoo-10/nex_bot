use super::*;
use axum::{
    body::{Body, Bytes},
    http::HeaderMap,
};
use core_store::events::Cursor;
use core_wire::domains::sync_push::{Delta, Snapshot};
use futures_util::stream;
use std::{collections::HashMap, convert::Infallible, sync::Mutex};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch},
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
pub struct Streams(
    Mutex<HashMap<Uuid, Subscriber>>,
    Mutex<HashMap<Uuid, watch::Sender<i64>>>,
    #[cfg(test)] std::sync::atomic::AtomicU64,
);
impl Streams {
    fn now(&self) -> Instant {
        let now = Instant::now();
        #[cfg(test)]
        let now = now + Duration::from_millis(self.2.load(std::sync::atomic::Ordering::Relaxed));
        now
    }
    // Advance this SSE hub only. SQLx, HTTP and lease deadlines use real time.
    #[cfg(test)]
    pub(super) fn elapse(&self, duration: Duration) {
        self.2.fetch_add(
            duration.as_millis() as u64,
            std::sync::atomic::Ordering::Relaxed,
        );
    }
    // The extra revision belongs to this worker boot, just like the live device
    // directory. Coalescing notifications cannot discard the latest revision.
    pub(super) fn changes(&self, wid: Uuid) -> watch::Receiver<i64> {
        self.1
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .entry(wid)
            .or_insert_with(|| watch::channel(0).0)
            .subscribe()
    }
    /// Read the workspace's current in-memory revision without creating a watch
    /// entry or emitting notifications.
    pub(crate) fn live_revision(&self, wid: Uuid) -> i64 {
        self.1
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&wid)
            .map_or(0, |tx| *tx.borrow())
    }
    pub fn notify_change(&self, wid: Uuid) {
        self.1
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .entry(wid)
            .or_insert_with(|| watch::channel(0).0)
            .send_modify(|v| *v = v.saturating_add(1));
    }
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
    /// Returns the set of active foreground login session IDs for `wid` (clients
    /// with a live, non-revoked, non-slow SSE `/api/events` stream).
    pub fn active_sessions(&self, wid: Uuid) -> std::collections::HashSet<String> {
        let Ok(map) = self.0.lock() else {
            return std::collections::HashSet::new();
        };
        map.values()
            .filter(|s| s.wid == wid && !s.revoked.is_cancelled() && !s.slow.is_cancelled())
            .map(|s| s.session.clone())
            .collect()
    }
    pub fn has_active_session(&self, wid: Uuid, session: &str) -> bool {
        let Ok(map) = self.0.lock() else {
            return false;
        };
        map.values().any(|s| {
            s.wid == wid
                && s.session == session
                && !s.revoked.is_cancelled()
                && !s.slow.is_cancelled()
        })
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
                    .is_some_and(|t| self.now().duration_since(t) < Duration::from_secs(1))
                {
                    continue;
                }
                sub.last_refresh = Some(self.now());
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
                    at: self.now(),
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
    published: watch::Receiver<Option<Cursor>>,
    revoked: CancellationToken,
    slow: CancellationToken,
    first: Option<Bytes>,
    cursor: i64,
    heartbeat: Instant,
    revision: i64,
    changes: watch::Receiver<i64>,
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
const HEARTBEAT: Duration = Duration::from_secs(15);

async fn heartbeat_due(streams: &Streams, deadline: Instant) {
    // A ready packet can wake us before the timer driver catches up.
    // Check the deadline on every poll, including after a long suspension.
    let sleep = tokio::time::sleep_until(deadline);
    tokio::pin!(sleep);
    std::future::poll_fn(|cx| {
        if streams.now() >= deadline {
            std::task::Poll::Ready(())
        } else {
            sleep.as_mut().poll(cx)
        }
    })
    .await
}

impl Connection {
    async fn verified_read(
        &self,
        call: &Call,
        need_head: bool,
    ) -> core_domain::Result<Option<Head>> {
        let check = || async {
            call.check()?;
            self.sync
                .access
                .verify(&self.ctx, &self.bot, &self.conversation, call)
                .await?;
            if !need_head {
                return Ok(None);
            }
            self.app
                .store()?
                .read(&self.ctx)
                .await?
                .sync_head(
                    &self.app.config()?.core_id,
                    &self.sync.workspace_core_id,
                    now_ms(),
                )
                .await
                .map(Some)
        };
        // SQL lock contention is Busy. A dropped database connection can
        // surface as Internal. Retry only these reads under the original
        // deadline, reauthorizing before each attempt. No cached grants.
        let mut result = check().await;
        for delay in [50, 200] {
            if !matches!(
                result,
                Err(CoreError::Busy | CoreError::Timeout | CoreError::Internal)
            ) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(delay)).await;
            result = check().await;
        }
        result
    }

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
                () = self.revoked.cancelled() => return Err(CoreError::Unauthorized),
                () = self.slow.cancelled() => return Err(CoreError::Busy),
                () = self.stream.cancelled() => return Err(CoreError::Busy),
                () = heartbeat_due(&self.sync.streams, self.heartbeat) => {
                    self.heartbeat = self.sync.streams.now() + HEARTBEAT;
                    refresh = true;
                    None
                },
                result = self.changes.changed() => {
                    result.map_err(|_| CoreError::Busy)?;
                    None
                },
                result = self.published.changed() => {
                    result.map_err(|_| CoreError::Busy)?;
                    if self.published.borrow_and_update().is_none_or(|seq| seq.0 <= self.cursor as u64) {
                        continue;
                    }
                    None
                },
                packet = self.rx.recv() => Some(packet.ok_or(CoreError::Busy)?),
            };
            let call = self.stream.operation();
            let need_head = packet.as_ref().is_none_or(|p| p.data.is_empty());
            // Only a snapshot consumes revisions. A rotation during verification
            // must stay unread so the next poll immediately checks access again.
            let live = need_head.then(|| *self.changes.borrow_and_update());
            let head = tokio::select! {
                biased;
                () = self.revoked.cancelled() => return Err(CoreError::Unauthorized),
                () = self.slow.cancelled() => return Err(CoreError::Busy),
                () = self.stream.cancelled() => return Err(CoreError::Busy),
                result = timeout_at(call.deadline, self.verified_read(&call, need_head)) =>
                    result.map_err(|_| CoreError::Timeout)??,
            };
            if self.revoked.is_cancelled() {
                return Err(CoreError::Unauthorized);
            }
            if self.slow.is_cancelled() {
                return Err(CoreError::Busy);
            }
            call.check()?;
            if let Some(packet) = packet {
                if self.sync.streams.now().duration_since(packet.at) > HEARTBEAT {
                    return Err(CoreError::Busy);
                }
                if !packet.data.is_empty() {
                    return Ok(packet.data);
                }
                refresh = true;
            }
            let (head, live) = head.zip(live).ok_or(CoreError::Internal)?;
            let reset = self.cursor < head.unsafe_before || self.cursor < head.minimum - 1;
            let mut snap = head.snapshot;
            if reset {
                snap.reset = Some(true)
            }
            snap.revision = snap.revision.saturating_add(live);
            if !refresh && snap.cursor <= self.cursor && snap.revision <= self.revision {
                continue;
            }
            self.revision = snap.revision;
            self.cursor = snap.cursor;
            return change(&snap);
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
    // covered by either REPEATABLE READ or the per-workspace watch (possibly both).
    let published = app.store()?.watch_sync();
    let key = Uuid::new_v4();
    let (sender, rx) = mpsc::channel(64);
    let revoked = CancellationToken::new();
    let slow = CancellationToken::new();
    let incremental = q.incremental == "1";
    let mut connection = Connection {
        key,
        revision: 0,
        changes: sync.streams.changes(ctx.wid()),
        app,
        sync: sync.clone(),
        ctx,
        stream,
        bot: String::new(),
        conversation: String::new(),
        rx,
        published,
        revoked: revoked.clone(),
        slow: slow.clone(),
        first: None,
        cursor: 0,
        heartbeat: sync.streams.now() + HEARTBEAT,
    };
    {
        let mut map = sync.streams.0.lock().map_err(|_| CoreError::Internal)?;
        if map.len() >= 512
            || map
                .values()
                .filter(|s| s.wid == connection.ctx.wid() && s.session == session)
                .count()
                >= 16
        {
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
    // Cover only changes that precede both the snapshot and its access check.
    let live = *connection.changes.borrow_and_update();
    let mut tx = connection.app.store()?.read(&connection.ctx).await?;
    bootstrap(&sync, &mut tx, &mut q).await?;
    if incremental {
        connection.bot = optional(&q.bot, 100)?;
        connection.conversation = optional(&q.conversation_id, 100)?;
        if connection.bot.is_empty() {
            let mut map = sync.streams.0.lock().map_err(|_| CoreError::Internal)?;
            if let Some(sub) = map.get_mut(&key) {
                sub.bot.clear();
                sub.conversation.clear()
            }
            while connection.rx.try_recv().is_ok() {}
        }
    }
    let raw = match headers.get("last-event-id") {
        Some(h) => h.to_str().ok().and_then(after),
        None => after(&q.after),
    };
    let mut initial = tx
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
    initial.revision = initial.revision.saturating_add(live);
    connection.revision = initial.revision;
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
