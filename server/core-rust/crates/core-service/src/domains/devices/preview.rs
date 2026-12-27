use super::*;
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
};
use std::sync::Weak;

#[derive(Clone)]
enum Picture {
    Frame {
        call: String,
        app: Option<String>,
        title: Option<String>,
        data: Option<Bytes>,
        captured: f64,
    },
    Pause(Option<String>, String),
    Offline,
}
struct Viewer {
    task: String,
    calls: Vec<String>,
    sender: watch::Sender<Option<Picture>>,
    generation: u64,
    cached: Option<Picture>,
}
struct Feed {
    socket: Weak<Connection>,
    stream: Uuid,
    version: u64,
    viewers: HashMap<Uuid, Viewer>,
    resync: Instant,
    keepalive: Instant,
    allowed: Vec<String>,
    seq: Option<u32>,
}
impl Feed {
    fn control(&mut self, resync: bool) {
        let Some(c) = self.socket.upgrade() else {
            return;
        };
        let mut calls: Vec<_> = self
            .viewers
            .values()
            .flat_map(|v| v.calls.iter().cloned())
            .collect();
        calls.sort();
        calls.dedup();
        calls.truncate(256);
        let resync =
            resync && (self.version == 0 || self.resync.elapsed() >= Duration::from_secs(1));
        if self.version != 0
            && self.allowed == calls
            && !resync
            && self.keepalive.elapsed() < Duration::from_secs(10)
            && !self.viewers.is_empty()
        {
            return;
        }
        if self.version == 0 || self.allowed != calls || resync {
            self.version += 1;
        }
        self.allowed = calls;
        self.keepalive = Instant::now();
        let mut frame = json!({"type":"computer.preview","streamId":self.stream,"active":!self.viewers.is_empty(),"version":self.version,"allowedCallIds":self.allowed});
        if resync {
            self.resync = Instant::now();
            frame["resync"] = json!(true)
        }
        c.preview.send_replace(Some(message(frame)));
    }
}
struct SessionViewers {
    slots: Arc<tokio::sync::Semaphore>,
    revoked: CancellationToken,
}
impl Gateway {
    /// D02 calls this after committing logout/session deletion.
    pub fn close_session(&self, id: &str) {
        if let Ok(links) = self.links.lock() {
            for connection in links
                .values()
                .filter(|c| c.link.phone && c.link.session.as_deref() == Some(id))
            {
                connection.stop.cancel();
                self.forget_socket(&connection.link, None);
            }
        }
        if let Ok(mut sessions) = self.preview.sessions.lock()
            && let Some(session) = sessions.remove(id)
        {
            session.revoked.cancel()
        }
    }
}
#[derive(Default)]
pub(super) struct Hub {
    feeds: Mutex<HashMap<String, Feed>>,
    sessions: Mutex<HashMap<String, SessionViewers>>,
}
impl Hub {
    fn subscribe(
        &self,
        c: &Arc<Connection>,
        viewer: Uuid,
        task: &str,
        calls: &[String],
        sender: &watch::Sender<Option<Picture>>,
        resync: bool,
    ) {
        if let Ok(mut feeds) = self.feeds.lock() {
            let feed = feeds.entry(c.link.device.clone()).or_insert_with(|| Feed {
                socket: Arc::downgrade(c),
                stream: Uuid::new_v4(),
                version: 0,
                viewers: HashMap::new(),
                resync: Instant::now(),
                keepalive: Instant::now(),
                allowed: vec![],
                seq: None,
            });
            if !feed.socket.ptr_eq(&Arc::downgrade(c)) {
                return;
            }
            // The feed is socket-specific. Reuse only an authorized frame
            // from this task and current call set, never another task's image.
            let cached = if feed.viewers.contains_key(&viewer) {
                None
            } else {
                feed.viewers
                    .values()
                    .filter(|v| v.task == task)
                    .find_map(|v| match &v.cached {
                        Some(
                            frame @ Picture::Frame {
                                call,
                                data: Some(_),
                                ..
                            },
                        ) if calls.iter().take(32).any(|id| id == call) => {
                            Some((v.generation, frame.clone()))
                        }
                        _ => None,
                    })
            };
            let entry = feed.viewers.entry(viewer).or_insert_with(|| Viewer {
                task: task.to_owned(),
                calls: vec![],
                sender: sender.clone(),
                generation: 0,
                cached: None,
            });
            entry.calls = calls.iter().take(32).cloned().collect();
            if matches!(&entry.cached,Some(Picture::Frame{call,..}) if !entry.calls.contains(call))
            {
                entry.cached = None;
                sender.send_replace(None);
            }
            if let Some((generation, frame)) = cached {
                entry.generation = generation;
                entry.cached = Some(frame.clone());
                sender.send_replace(Some(frame));
            }
            feed.control(resync)
        }
    }
    fn remove(&self, viewer: Uuid) {
        if let Ok(mut feeds) = self.feeds.lock() {
            feeds.retain(|_, feed| {
                if feed.viewers.remove(&viewer).is_some() {
                    feed.control(false)
                }
                !feed.viewers.is_empty()
            })
        }
    }
    pub(super) fn disconnect(&self, device: &str, socket: Uuid) {
        if let Ok(mut feeds) = self.feeds.lock()
            && feeds
                .get(device)
                .is_some_and(|f| f.socket.upgrade().is_none_or(|c| c.link.socket == socket))
            && let Some(feed) = feeds.remove(device)
        {
            for viewer in feed.viewers.values() {
                viewer.sender.send_replace(Some(Picture::Offline));
            }
        }
    }
    pub(super) fn publish(&self, c: &Connection, v: &Value) {
        let Ok(mut feeds) = self.feeds.lock() else {
            return;
        };
        let Some(feed) = feeds.get_mut(&c.link.device) else {
            return;
        };
        if v["streamId"] != feed.stream.to_string()
            || !feed
                .socket
                .upgrade()
                .is_some_and(|active| active.link.socket == c.link.socket)
        {
            return;
        }
        let generation = match v.get("generation") {
            None => 0,
            Some(n) => match n.as_u64() {
                Some(n @ 1..=9007199254740991) => n,
                _ => return,
            },
        };
        let call = v["callId"].as_str();
        let mut global = false;
        let picture = if v["type"] == "computer.preview.paused" {
            let Some(
                reason @ ("no_window" | "desktop_scope" | "window_gone" | "window_hidden"
                | "screen_locked" | "permission" | "capture_failed"),
            ) = v["reason"].as_str()
            else {
                return;
            };
            global = matches!(reason, "permission" | "screen_locked");
            Picture::Pause(call.map(str::to_owned), reason.into())
        } else {
            let Some(id) = call.filter(|id| feed.allowed.iter().any(|s| s == id)) else {
                return;
            };
            let Some((seq, frame)) = frame(v, id) else {
                return;
            };
            if feed.seq.is_some_and(|n| n >= seq) {
                return;
            }
            feed.seq = Some(seq);
            frame
        };
        for viewer in feed.viewers.values_mut() {
            if !global
                && (call.is_some_and(|id| !viewer.calls.iter().any(|s| s == id))
                    || generation != 0 && generation < viewer.generation)
            {
                continue;
            }
            let previous_generation = viewer.generation;
            viewer.generation = viewer.generation.max(generation);
            // A tick must not overwrite the sole decodable frame in a slow
            // viewer's one-item mailbox. A privacy pause scrubs it immediately.
            match &picture {
                Picture::Frame {
                    call, data: None, ..
                } => {
                    if generation > 0 && generation != previous_generation {
                        viewer.cached = None
                    }
                    if !matches!(&viewer.cached,Some(Picture::Frame{call:previous,..}) if previous==call)
                    {
                        continue;
                    }
                    if viewer
                        .sender
                        .borrow()
                        .as_ref()
                        .is_some_and(|p| matches!(p, Picture::Frame { data: Some(_), .. }))
                    {
                        continue;
                    }
                }
                Picture::Frame { .. } => viewer.cached = Some(picture.clone()),
                _ => viewer.cached = None,
            }
            viewer.sender.send_replace(Some(picture.clone()));
        }
    }
}
fn dimensions(bytes: &[u8]) -> Option<(u16, u16)> {
    if !bytes.starts_with(&[255, 216]) {
        return None;
    }
    let mut i = 2;
    while bytes.get(i) == Some(&255) {
        while bytes.get(i) == Some(&255) {
            i += 1
        }
        let marker = *bytes.get(i)?;
        i += 1;
        if matches!(marker, 0 | 217 | 218) {
            return None;
        }
        if matches!(marker, 1 | 208..=216) {
            continue;
        }
        let n = u16::from_be_bytes(bytes.get(i..i + 2)?.try_into().ok()?) as usize;
        if n < 2 || i + n > bytes.len() {
            return None;
        }
        if matches!(marker,192..=195|197..=199|201..=203|205..=207) {
            if n < 7 {
                return None;
            }
            return Some((
                u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]),
                u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]),
            ));
        }
        i += n
    }
    None
}
fn frame(v: &Value, call: &str) -> Option<(u32, Picture)> {
    let seq = u32::try_from(v["seq"].as_u64()?).ok()?;
    let w = u16::try_from(v["width"].as_u64()?).ok()?;
    let h = u16::try_from(v["height"].as_u64()?).ok()?;
    let captured = v["capturedAt"].as_f64()?;
    if captured < 0.
        || !(1..=4096).contains(&w)
        || !(1..=4096).contains(&h)
        || u32::from(w) * u32::from(h) > 4194304
    {
        return None;
    }
    let win = &v["window"];
    for key in ["pid", "windowId"] {
        if !matches!(win[key].as_u64(), Some(1..=9007199254740991)) {
            return None;
        }
    }
    for key in ["title", "app"] {
        if win.get(key).is_some_and(|s| !s.is_string()) {
            return None;
        }
    }
    let data = if let Some(s) = v.get("jpeg") {
        let s = s.as_str()?;
        if s.len() > 2000000 {
            return None;
        }
        let jpeg = STANDARD
            .decode(s)
            .or_else(|_| STANDARD_NO_PAD.decode(s))
            .ok()?;
        if jpeg.len() > 1500000 || dimensions(&jpeg) != Some((w, h)) {
            return None;
        }
        let mut out = Vec::with_capacity(17 + jpeg.len());
        out.push(0x21);
        out.extend(seq.to_le_bytes());
        out.extend(w.to_le_bytes());
        out.extend(h.to_le_bytes());
        out.extend(captured.to_le_bytes());
        out.extend(jpeg);
        Some(Bytes::from(out))
    } else {
        None
    };
    Some((
        seq,
        Picture::Frame {
            call: call.into(),
            captured,
            data,
            app: win["app"].as_str().map(|s| limited(s, 200)),
            title: win["title"].as_str().map(|s| limited(s, 500)),
        },
    ))
}
struct Guard {
    g: Arc<Gateway>,
    id: Uuid,
    _permit: tokio::sync::OwnedSemaphorePermit,
    revoked: CancellationToken,
}
impl Drop for Guard {
    fn drop(&mut self) {
        self.g.preview.remove(self.id)
    }
}
pub(super) async fn connect(
    State(app): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(stream): Required<StreamContext>,
    LegacyQuery(q): LegacyQuery<DeviceQuery>,
    upgrade: WebSocketUpgrade,
) -> Reply {
    let id = session(&ctx)?;
    let g = app.service::<Gateway>()?;
    let (permit, revoked) = {
        let mut sessions = g.preview.sessions.lock().map_err(|_| CoreError::Internal)?;
        sessions.retain(|_, s| s.slots.available_permits() < 4);
        let session = sessions.entry(id.into()).or_insert_with(|| SessionViewers {
            slots: Arc::new(tokio::sync::Semaphore::new(4)),
            revoked: CancellationToken::new(),
        });
        (
            session
                .slots
                .clone()
                .try_acquire_owned()
                .map_err(|_| CoreError::RateLimited)?,
            session.revoked.clone(),
        )
    };
    g.ports.identity.owner(&ctx, &stream.operation()).await?;
    let guard = Guard {
        revoked,
        g,
        id: Uuid::new_v4(),
        _permit: permit,
    };
    let task = limited(q.task_id.trim(), 128);
    Ok(http::websocket(
        upgrade.max_message_size(4096),
        stream.clone(),
        move |ws| {
            Box::pin(async move {
                let result = tokio::select! {
                    biased;
                    ()=guard.revoked.cancelled()=>Err(CoreError::Unauthorized),
                    result=view(&app,&ctx,&guard,&stream,&task,ws)=>result,
                };
                match result {
                    Ok(()) => {}
                    Err(CoreError::Unauthorized | CoreError::Forbidden) => {
                        end(ws, &task, "session_lost", 4401).await
                    }
                    Err(CoreError::NotFound) => end(ws, &task, "not_found", 1000).await,
                    _ => {
                        let _ = send(ws, close(1013, "try again later")).await;
                    }
                }
            })
        },
    ))
}
async fn end(ws: &mut WebSocket, task: &str, reason: &'static str, code: u16) {
    if send(
        ws,
        message(json!({"type":"state","taskId":task,"status":"ended","reason":reason})),
    )
    .await
    .is_ok()
    {
        let _ = send(ws, close(code, reason)).await;
    }
}
async fn send(ws: &mut WebSocket, msg: Message) -> Result<()> {
    timeout(Duration::from_secs(5), ws.send(msg))
        .await
        .map_err(|_| CoreError::Timeout)?
        .map_err(|_| CoreError::Busy)
}
async fn view(
    app: &AppState,
    ctx: &WorkspaceContext,
    guard: &Guard,
    stream: &StreamContext,
    task: &str,
    ws: &mut WebSocket,
) -> Result<()> {
    if task.is_empty() {
        return Err(CoreError::NotFound);
    }
    let g = &guard.g;
    let (sender, mut rx) = watch::channel(None);
    let mut status = Value::Null;
    let mut current = None;
    let mut initial = true;
    let mut notices = app.store()?.subscribe();
    let mut history = HashMap::new();
    let mut check = tokio::time::interval(Duration::from_secs(5));
    let mut ping = tokio::time::interval_at(
        Instant::now() + Duration::from_secs(20),
        Duration::from_secs(20),
    );
    let mut last = Instant::now();
    let mut resync = None;
    let mut resync_due: Option<Instant> = None;
    let mut snapshot = None;
    loop {
        let mut force = false;
        let picture = tokio::select! {
        biased;
        _=check.tick()=>None,
        _=tokio::time::sleep_until(resync_due.unwrap_or_else(Instant::now)),if resync_due.is_some()=>{resync_due=None;force=true;None},
        notice=notices.recv()=>match notice{
          Ok(n) if n.wid==ctx.wid()&&n.topic=="device.steps"=>None,
          Err(tokio::sync::broadcast::error::RecvError::Lagged(_))=>None,
          Err(tokio::sync::broadcast::error::RecvError::Closed)=>break,
          _=>continue
        },
        _=ping.tick()=>{if last.elapsed()>Duration::from_secs(45){break}send(ws,Message::Ping(Bytes::new())).await?;continue},
        incoming=ws.recv()=>{
        last=Instant::now();
        let value=match incoming{
        Some(Ok(Message::Ping(_)|Message::Pong(_)))=>continue,
        Some(Ok(Message::Text(raw)))=>serde_json::from_str::<Value>(&raw).ok(),
        Some(Ok(Message::Binary(_)))=>None,_=>break};
        match value{
        Some(v) if v==json!({"type":"ping"})=>{send(ws,message(json!({"type":"pong"}))).await?;continue},
        Some(v) if v==json!({"type":"resync"})=>{if !matches!(status["status"].as_str(),Some("live"|"waiting"))||resync.is_some_and(|t:Instant|t.elapsed()<Duration::from_millis(1500)){continue}force=true;resync=Some(Instant::now());None},
        _=>{send(ws,close(1008,"read-only")).await?;break}
        }
        },
        change=rx.changed()=>{if change.is_err(){break}rx.borrow_and_update().clone()}
        };
        let refresh = snapshot.is_none() || (picture.is_none() && !force);
        if refresh {
            let call = stream.operation();
            let view = timeout_at(call.deadline, async {
                g.ports.identity.owner(ctx, &call).await?;
                g.ports
                    .views
                    .preview(&mut app.store()?.read(ctx).await?, task)
                    .await
            })
            .await
            .map_err(|_| CoreError::Timeout)??;
            if let Some(reason) = view.ended {
                end(ws, task, reason, 1000).await;
                break;
            }
            snapshot = Some(view);
        }
        let view = snapshot.as_ref().ok_or(CoreError::Internal)?;
        let mut state = json!({"type":"state","taskId":task,"status":"waiting"});
        let mut image = None;
        let mut steps = vec![];
        let mut recent = HashMap::new();
        if refresh {
            for mut step in view.steps.iter().take(5).cloned() {
                let Some(id) = step["callId"].as_str().map(str::to_owned) else {
                    continue;
                };
                let phase = step["status"].as_str().unwrap_or_default().to_owned();
                if history.get(&id) != Some(&phase) {
                    // Only a live completion on the current device can carry a pointer.
                    if (initial
                        || phase != "done"
                        || !view.calls.contains(&id)
                        || !["x", "y"].iter().all(|key| {
                            step["pointer"][key]
                                .as_f64()
                                .is_some_and(|n| (0.0..=1.0).contains(&n))
                        }))
                        && let Some(obj) = step.as_object_mut()
                    {
                        obj.remove("pointer");
                    }
                    steps.push(step);
                }
                recent.insert(id, phase);
            }
            history = recent;
        }
        if let Some(device) = &view.device {
            let Some(c) = g.connection(device) else {
                end(ws, task, "device_offline", 1000).await;
                break;
            };
            let changed = current != Some(c.link.socket);
            if changed {
                g.preview.remove(guard.id);
                current = Some(c.link.socket)
            }
            state["deviceId"] = json!(device);
            if let Some(name) = &view.name {
                state["deviceName"] = json!(name)
            }
            if let Some(platform) = &view.platform {
                state["devicePlatform"] = json!(platform)
            }
            if !c.live.lock().is_ok_and(|l| l.preview) {
                state["status"] = json!("unsupported")
            } else {
                if (force || changed)
                    && let Ok(feeds) = g.preview.feeds.lock()
                    && let Some(feed) = feeds.get(device)
                    && feed.resync.elapsed() < Duration::from_secs(1)
                {
                    resync_due = Some(feed.resync + Duration::from_secs(1));
                    force = false;
                }
                if refresh || changed || force {
                    g.preview
                        .subscribe(&c, guard.id, task, &view.calls, &sender, force || changed);
                }
                match picture {
                    Some(Picture::Offline) => {
                        end(ws, task, "device_offline", 1000).await;
                        break;
                    }
                    Some(Picture::Pause(id, reason))
                        if !changed
                            && (id.as_ref().is_none_or(|id| view.calls.contains(id))
                                || matches!(reason.as_str(), "permission" | "screen_locked")) =>
                    {
                        if reason != "no_window" {
                            state["status"] = json!("paused");
                            state["reason"] = json!(reason)
                        }
                    }
                    Some(Picture::Frame {
                        call,
                        app,
                        title,
                        data,
                        captured,
                    }) if !changed && view.calls.contains(&call) => {
                        if data.is_none() && status["status"] != "live" {
                            continue;
                        }
                        state["status"] = json!("live");
                        if let Some(app) = app {
                            state["app"] = json!(app)
                        }
                        if let Some(title) = title {
                            state["title"] = json!(title)
                        }
                        image = Some(data.map_or_else(
                            || message(json!({"type":"tick","capturedAt":captured})),
                            Message::Binary,
                        ))
                    }
                    _ if !changed => {
                        state = status.clone();
                    }
                    _ => {}
                }
            }
        } else if current.take().is_some() {
            g.preview.remove(guard.id)
        }
        if status != state {
            status = state.clone();
            send(ws, message(state)).await?
        }
        if current.is_some() {
            for s in steps {
                send(ws, message(s)).await?
            }
            initial = false;
        } else {
            history.clear()
        }
        if let Some(img) = image {
            if rx.has_changed().unwrap_or(true) {
                continue;
            }
            // Preserve a pending pause or replacement picture.
            if let Message::Binary(ref bytes) = img {
                sender.send_if_modified(|p| {
                    if matches!(p, Some(Picture::Frame { data: Some(now), .. }) if now.as_ptr()==bytes.as_ptr()) {
                        *p = None
                    }
                    false
                });
            }
            send(ws, img).await?
        }
    }
    Ok(())
}
