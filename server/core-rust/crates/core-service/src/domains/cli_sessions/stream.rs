use super::*;
use crate::http::{AppState, Required, StreamContext, websocket};
use axum::extract::{
    State,
    ws::{CloseFrame, WebSocket, WebSocketUpgrade},
};
use core_domain::legacy_digest::{JsValue, hash, json_stringify};
use terminal::Packet;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

#[derive(Default)]
pub(super) struct Streams {
    sockets: HashMap<String, Arc<Semaphore>>,
    pub(super) watchers: HashMap<String, usize>,
}
struct Viewer {
    id: Uuid,
    hub: Hub,
    _permit: OwnedSemaphorePermit,
    listing: bool,
    sub: HashMap<String, bool>,
    sync_v2: std::collections::HashSet<String>,
}
impl Drop for Viewer {
    fn drop(&mut self) {
        if self.listing {
            self.hub.listing_unsubscribed();
        }
        self.hub.close_terms(self.id);
        for key in self.sub.keys() {
            self.hub.unwatch(key)
        }
    }
}
fn mark(item: &Value) -> Result<String> {
    let js: JsValue = serde_json::from_value(item.clone()).map_err(|_| CoreError::Invalid)?;
    Ok(format!(
        "{}:{}",
        hash(&json_stringify(&js).ok_or(CoreError::Invalid)?),
        string(item, "id")?
    ))
}
fn initial(key: &str, mut page: Value, known: Option<&Value>) -> Result<Value> {
    page["type"] = json!("items");
    page["key"] = json!(key);
    page["reset"] = json!(true);
    if let Some(list) = known {
        let list = list
            .as_array()
            .filter(|a| a.len() <= 200)
            .ok_or(CoreError::Invalid)?;
        let items = page["items"].as_array().ok_or(CoreError::Invalid)?;
        if items.len() <= 200 {
            let marks = items.iter().map(mark).collect::<Result<Vec<_>>>()?;
            let mut snapshot = page.clone();
            snapshot["items"] = json!(
                items
                    .iter()
                    .zip(&marks)
                    .filter(|(_, m)| !list.iter().any(|x| x == *m))
                    .map(|(i, _)| i)
                    .collect::<Vec<_>>()
            );
            snapshot["snapshot"] = json!(marks);
            if snapshot.to_string().len() <= 900000 {
                return Ok(snapshot);
            }
        }
    }
    Ok(page)
}

fn partition(mut v: Value) -> Result<Vec<Message>> {
    let mut result = vec![];
    let s = v.to_string();
    if s.len() <= 900000 {
        return Ok(vec![Message::Text(s.into())]);
    }
    let field = match v["type"].as_str() {
        Some("list") => "sessions",
        Some("list.delta") => "upserts",
        Some("items") => "items",
        _ => return Err(CoreError::TooLarge),
    };
    let Value::Array(items) = v[field].take() else {
        return Err(CoreError::Invalid);
    };
    let mut batch = vec![];
    let mut is_list_continuation = false;
    let mut n = v.to_string().len() + 32;
    for item in items {
        let len = item.to_string().len() + 1;
        if n + len > 900000 && !batch.is_empty() {
            if is_list_continuation {
                let cont = json!({"type":"list.delta","upserts":std::mem::take(&mut batch),"removes":[],"continues":true});
                result.push(Message::Text(cont.to_string().into()));
                n = 64;
            } else {
                v[field] = Value::Array(std::mem::take(&mut batch));
                v["continues"] = json!(true);
                result.push(Message::Text(v.to_string().into()));
                v[field] = Value::Null;
                if let Some(map) = v.as_object_mut() {
                    map.remove("reset");
                    map.remove("continues");
                }
                if field == "sessions" {
                    is_list_continuation = true;
                    n = 64;
                } else {
                    if field == "upserts" {
                        v["removes"] = json!([])
                    }
                    n = v.to_string().len() + 32;
                }
            }
        }
        n += len;
        batch.push(item)
    }
    if is_list_continuation {
        let cont = json!({"type":"list.delta","upserts":batch,"removes":[]});
        result.push(Message::Text(cont.to_string().into()));
    } else {
        v[field] = Value::Array(batch);
        result.push(Message::Text(v.to_string().into()));
    }
    Ok(result)
}

// Match shared/cli-agents.ts sessionTelemetry. A malformed optional sample
// is discarded without rejecting the rest of the device directory.
pub(super) fn telemetry(input: &Value) -> Option<Value> {
    let mut sample = json!({});
    for (name, value) in input.as_object()? {
        let valid = match name.as_str() {
            "liveTps" | "medianTps" | "meanTps" | "p99Tps" => {
                (0.0..=1000.0).contains(&value.as_f64()?)
            }
            "ttftMs" => (0.0..=300_000.0).contains(&value.as_f64()?),
            "streaming" => value.is_boolean(),
            "sampleCount" => {
                let n = value.as_f64()?;
                n.fract() == 0.0 && (0.0..=1_000_000.0).contains(&n)
            }
            _ => continue,
        };
        if !valid {
            return None;
        }
        sample[name] = value.clone();
    }
    Some(sample)
}

fn telemetry_frame(key: &str, sample: Option<&Value>) -> Value {
    let mut frame = json!({"type":"telemetry","key":key});
    if let Some(sample) = sample {
        frame["telemetry"] = sample.clone();
    }
    frame
}

// Throughput changes several times per second. Only structural changes
// belong on the workspace-wide list stream.
pub(super) fn directory_update(
    key: &str,
    previous: Option<Value>,
    next: Value,
    upserts: &mut Vec<Value>,
    samples: &mut Vec<Value>,
) {
    if let Some(mut old) = previous {
        let sample = next.get("telemetry");
        let changed = old.get("telemetry") != sample;
        if changed {
            if let Some(sample) = sample {
                old["telemetry"] = sample.clone();
            } else if let Some(fields) = old.as_object_mut() {
                fields.remove("telemetry");
            }
        }
        if old == next {
            if changed {
                samples.push(telemetry_frame(key, sample));
            }
            return;
        }
    }
    upserts.push(next);
}

pub(super) async fn connect(
    State(app): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(stream): Required<StreamContext>,
    upgrade: WebSocketUpgrade,
) -> http::Reply {
    let hub = app.service::<Hub>()?.as_ref().clone();
    hub.bind_sync_from_state(&app);
    hub.bind_vault_from_state(&app);
    hub.owner(&ctx, &stream.operation()).await?;
    let session = &ctx.session().ok_or(CoreError::Forbidden)?.id;
    let permit = {
        let mut streams = hub.0.streams.lock().map_err(|_| CoreError::Internal)?;
        streams.sockets.retain(|_, s| s.available_permits() < 8);
        streams
            .sockets
            .entry(session.clone())
            .or_insert_with(|| Arc::new(Semaphore::new(8)))
            .clone()
            .try_acquire_owned()
            .map_err(|_| CoreError::RateLimited)?
    };
    let mut viewer = Viewer {
        id: Uuid::new_v4(),
        hub,
        _permit: permit,
        listing: false,
        sub: HashMap::new(),
        sync_v2: Default::default(),
    };
    Ok(websocket(
        upgrade.max_message_size(1024 * 1024),
        stream.clone(),
        move |ws| {
            Box::pin(async move {
                let res = viewer.run(ws, &ctx, &stream).await;
                if let Err(e) = res {
                    let (code, reason) =
                        if matches!(e, CoreError::Forbidden | CoreError::Unauthorized) {
                            (4401, "session ended")
                        } else {
                            (1013, "try again later")
                        };
                    let _ = ws
                        .send(Message::Close(Some(CloseFrame {
                            code,
                            reason: reason.into(),
                        })))
                        .await;
                }
            })
        },
    ))
}

impl Hub {
    pub(super) fn unwatch(&self, key: &str) {
        let Ok(mut streams) = self.0.streams.lock() else {
            return;
        };
        let Some(n) = streams.watchers.get_mut(key) else {
            return;
        };
        *n -= 1;
        if *n == 0 {
            streams.watchers.remove(key);
            drop(streams);
            if let Ok((d, r)) = split(key) {
                let socket = self
                    .links()
                    .ok()
                    .and_then(|links| links.get(d).map(|l| l.socket));
                if let Some(socket) = socket {
                    let _=self.frame(d,socket,json!({"type":"cli.op","op":"unwatch","args":{"ref":r},"opId":Uuid::new_v4(),"deadlineMs":5000}));
                }
            }
        }
    }
    pub(super) fn watch_key(&self, key: &str, epoch: Option<i64>) -> Result<()> {
        let (d, _) = split(key)?;
        let socket = self.links()?.get(d).map(|l| l.socket);
        if let Some(socket) = socket {
            self.watch_socket(key, socket, epoch)?;
        }
        Ok(())
    }
    pub(super) fn watch_socket(&self, key: &str, socket: Uuid, epoch: Option<i64>) -> Result<()> {
        let (d, r) = split(key)?;
        let target = self
            .links()?
            .get(d)
            .filter(|l| l.socket == socket)
            .map(|l| l.cap.has("conversation"));
        if let Some(conversation) = target {
            // Serialize this synchronous enqueue with the last unsubscribe.
            let streams = self.0.streams.lock().map_err(|_| CoreError::Internal)?;
            if !streams.watchers.contains_key(key) {
                return Ok(());
            }
            let mut args = json!({"ref":r});
            if let Some(n) = epoch {
                args["epochFloor"] = json!(n)
            }
            if conversation {
                args["view"] = json!("both")
            }
            self.frame(d,socket,json!({"type":"cli.op","op":"watch","args":args,"opId":Uuid::new_v4(),"deadlineMs":5000}))?;
        }
        Ok(())
    }
}
fn error_code(e: CoreError) -> CliErrorCode {
    match e {
        CoreError::Cli { code, .. } => code,
        CoreError::Busy | CoreError::RateLimited => CliErrorCode::Busy,
        CoreError::NotFound => CliErrorCode::NotFound,
        CoreError::Invalid => CliErrorCode::Invalid,
        CoreError::TooLarge => CliErrorCode::TooLarge,
        _ => CliErrorCode::Unknown,
    }
}

impl Viewer {
    fn cached_telemetry(&self, key: &str, reset: bool) -> Result<Vec<Message>> {
        let (device, _) = split(key)?;
        let links = self.hub.links()?;
        let sample = links
            .get(device)
            .and_then(|l| l.sessions.get(key))
            .and_then(|s| s.get("telemetry"));
        if sample.is_some() || reset {
            partition(telemetry_frame(key, sample))
        } else {
            Ok(vec![])
        }
    }

    async fn cached_reset(
        &self,
        ctx: &WorkspaceContext,
        key: &str,
        compact: bool,
    ) -> Result<Vec<Message>> {
        let mut tx = self.hub.0.store.read(ctx).await?;
        let c = &self.hub.0.cipher;
        let page = tx.cli_page(key, None, compact, c).await?;
        let mut frames = partition(initial(key, page, None)?)?;
        frames.extend(partition(
            json!({"type":"requests","key":key,"requests":self.hub.requests_for_client(&mut tx, Some(key)).await?}),
        )?);
        if let Ok(q) = tx.cli_queue(key, c).await {
            frames.extend(partition(json!({"type":"queue","queue":q}))?);
        }
        frames.extend(self.cached_telemetry(key, true)?);
        Ok(frames)
    }
    async fn run(
        &mut self,
        ws: &mut WebSocket,
        ctx: &WorkspaceContext,
        stream: &StreamContext,
    ) -> Result<()> {
        let h = self.hub.clone();
        let mut events = h.0.events.subscribe();
        let (send, mut rx) = mpsc::channel::<Packet>(256);
        let mut last = Instant::now();
        let mut ping = tokio::time::interval(Duration::from_secs(20));
        ping.tick().await;
        let mut reauth = tokio::time::interval(Duration::from_secs(15));
        reauth.tick().await;
        let mut listing = false;
        loop {
            let frames = tokio::select! {
            _=reauth.tick()=>{h.owner(ctx,&stream.operation()).await?;continue}
            _=ping.tick()=>{if last.elapsed()>Duration::from_secs(45){return Err(CoreError::Timeout)}vec![Message::Ping(Default::default())]}
            Some(packet)=rx.recv()=>{
            tokio::time::timeout(Duration::from_secs(5),ws.send(packet.0)).await.map_err(|_|CoreError::Timeout)?.map_err(|_|CoreError::Busy)?;
            drop(packet.1);continue}
            event=events.recv()=>{
            match event {
            Err(broadcast::error::RecvError::Closed)=>return Ok(()),
            Err(broadcast::error::RecvError::Lagged(_))=>{
                events=h.0.events.subscribe();
                let mut frames=vec![];
                if listing {
                    frames.extend(self.input(ctx,&send,&mut listing,json!({"type":"sub.list"})).await?);
                }
                for (key,compact) in &self.sub {
                    frames.extend(self.cached_reset(ctx,key,*compact).await?);
                }
                frames
            }
            Ok(v)=>{
            if v["type"] == "offline" && listing {
                let devices = h.devices(ctx).await?;
                partition(json!({"type":"list.delta","upserts":[],"removes":[],"devices":devices}))?
            } else {
            match v["type"].as_str(){
            Some("list.delta"|"requests"|"request.resolved"|"workbench"|"attention"|"summary"|"cli.team"|"cli.accounts"|"cli.auth") if listing=>{},
            Some("items"|"telemetry"|"requests"|"request.resolved") if v["key"].as_str().is_some_and(|k|self.sub.get(k).is_some_and(|compact|v["type"]!="items"||*compact==(v["view"]=="conversation")))=>{},
            Some("queue") if v["queue"]["sessionKey"].as_str().is_some_and(|k|self.sub.contains_key(k))=>{},
            _=>continue
            }
            if v["type"]=="items" && v.get("removeIds").is_some() && v["key"].as_str().is_some_and(|key|!self.sync_v2.contains(key)) {
                self.cached_reset(ctx,string(&v,"key")?,v["view"]=="conversation").await?
            } else {partition(v.as_ref().clone())?}
            }
            }
            }
            }
            incoming=ws.recv()=>{
            last=Instant::now();
            let result=match incoming{
            Some(Ok(Message::Binary(b)))=>match h.control(self.id,&Value::Null,Some(&b)){
                Ok(())=>Ok(vec![]),
                Err(e)=>{let mut error=json!({"type":"error","code":error_code(e)});
                    if let Some(bytes)=b.get(1..5).and_then(|v|v.try_into().ok()){error["message"]=json!(format!("sid {}",u32::from_le_bytes(bytes)));}
                    partition(error)
                }
            },
            Some(Ok(Message::Text(t)))=>{
            let Ok(v)=serde_json::from_str::<Value>(&t)else{continue};
            let req=v.get("req").cloned();
            let res=self.input(ctx,&send,&mut listing,v).await;
            if let Err(e)=res{
            let code=error_code(e);
            let mut error=json!({"type":"error","code":code});if let Some(id)=req{error["req"]=id}
            Ok(partition(error)?)
            }else{res}
            }
            Some(Ok(Message::Ping(_)|Message::Pong(_)))=>continue,
            _=>return Ok(())
            };
            result?
            }
            };
            for frame in frames {
                tokio::time::timeout(Duration::from_secs(5), ws.send(frame))
                    .await
                    .map_err(|_| CoreError::Timeout)?
                    .map_err(|_| CoreError::Busy)?
            }
        }
    }
    async fn input(
        &mut self,
        ctx: &WorkspaceContext,
        send: &mpsc::Sender<Packet>,
        listing: &mut bool,
        v: Value,
    ) -> Result<Vec<Message>> {
        let h = &self.hub;
        match string(&v, "type")? {
            "ping" => partition(json!({"type":"pong"})),
            "term.open" => {
                h.open(self.id, send, &v)?;
                Ok(vec![])
            }
            "term.resize" | "term.credit" | "term.close" => {
                h.control(self.id, &v, None)?;
                Ok(vec![])
            }
            "sub.list" => {
                if !*listing {
                    *listing = true;
                    if !self.listing {
                        self.listing = true;
                        h.listing_subscribed();
                    }
                }
                let sessions = h.sessions(ctx, None).await?;
                let devices = h.devices(ctx).await?;
                let mut tx = h.0.store.read(ctx).await?;
                let wb = tx.cli_board().await?;
                let teams = if let Some(hooks) = h.0.teams.get() {
                    hooks.team_runs_snapshot(&mut tx).await?
                } else {
                    None
                };
                let mut frames = partition(json!({"type":"workbench","sessions":wb}))?;
                if let Some(runs) = teams {
                    frames.extend(partition(json!({"type":"cli.team","runs":runs}))?);
                }
                frames.extend(partition(
                    json!({"type":"list","sessions":sessions,"devices":devices}),
                )?);
                frames.extend(partition(h.attention_snapshot_tx(&mut tx, true).await?)?);
                let mut groups = std::collections::BTreeMap::<String, Vec<Value>>::new();
                for card in h.requests_for_client(&mut tx, None).await? {
                    groups
                        .entry(string(&card, "key")?.to_owned())
                        .or_default()
                        .push(card);
                }
                for (key, requests) in groups {
                    frames.extend(partition(
                        json!({"type":"requests","key":key,"requests":requests}),
                    )?);
                }
                frames.extend(partition(Hub::summary_frame(
                    h.overview_for_state(&mut tx).await?,
                ))?);
                Ok(frames)
            }
            "unsub.session" => {
                let k = string(&v, "key")?;
                self.sync_v2.remove(k);
                if self.sub.remove(k).is_some() {
                    h.unwatch(k)
                }
                Ok(vec![])
            }
            "sub.session" => {
                let key = string(&v, "key")?;
                split(key)?;
                if self.sub.len() >= 50 && !self.sub.contains_key(key) {
                    return Err(CoreError::Busy);
                }
                let compact = v["view"] == "conversation";
                let mut query = json!({"key":key});
                if compact {
                    query["view"] = json!("conversation");
                }
                let page = h.query(ctx, "items", query, &h.call()).await?;
                let previous = self.sub.insert(key.to_owned(), compact);
                if v["sync"] == 2 {
                    self.sync_v2.insert(key.to_owned());
                } else {
                    self.sync_v2.remove(key);
                }
                let watch = if previous.is_none() {
                    let mut streams = h.0.streams.lock().map_err(|_| CoreError::Internal)?;
                    let n = streams.watchers.entry(key.into()).or_default();
                    *n += 1;
                    *n == 1
                } else {
                    previous != Some(compact)
                };
                let mut tx = h.0.store.read(ctx).await?;
                if watch {
                    h.watch_key(key, tx.cli_history_epoch(key).await?)?;
                }
                let mut frames = partition(initial(key, page, v.get("known"))?)?;
                frames.extend(partition(json!({"type":"requests","key":key,"requests":h.requests_for_client(&mut tx, Some(key)).await?}))?);
                if let Ok(q) = tx.cli_queue(key, &h.0.cipher).await {
                    frames.extend(partition(json!({"type":"queue","queue":q}))?)
                }
                frames.extend(self.cached_telemetry(key, false)?);
                Ok(frames)
            }
            _ => Err(CoreError::Invalid),
        }
    }
}
#[cfg(test)]
pub(super) async fn subscribe_once(hub: &Hub, key: &str, compact: bool) -> Result<()> {
    let mut viewer = Viewer {
        id: Uuid::new_v4(),
        hub: hub.clone(),
        _permit: Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap(),
        listing: false,
        sub: Default::default(),
        sync_v2: Default::default(),
    };
    let mut sub = json!({"type":"sub.session","key":key});
    if compact {
        sub["view"] = json!("conversation");
    }
    viewer
        .input(&hub.0.job, &mpsc::channel(1).0, &mut false, sub)
        .await?;
    Ok(())
}

#[cfg(test)]
pub(super) async fn stream_input(
    hub: &Hub,
    ctx: &WorkspaceContext,
    frame: Value,
) -> Result<Vec<Value>> {
    let mut viewer = Viewer {
        id: Uuid::new_v4(),
        hub: hub.clone(),
        _permit: Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap(),
        listing: false,
        sub: Default::default(),
        sync_v2: Default::default(),
    };
    let mut listing = false;
    let messages = viewer
        .input(ctx, &mpsc::channel(1).0, &mut listing, frame)
        .await?;
    let mut out = Vec::new();
    for msg in messages {
        if let Message::Text(text) = msg {
            out.push(serde_json::from_str(&text).map_err(|_| CoreError::Invalid)?);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn telemetry_is_scoped_to_samples_and_clears_without_null() {
        let key = "d:pi:a";
        let mut list = vec![];
        let mut samples = vec![];
        let initial = json!({"key":key,"state":"running"});
        let sample =
            telemetry(&json!({"liveTps":23.5,"streaming":true,"extra":"discard"})).unwrap();
        let active = json!({"key":key,"state":"running","telemetry":sample});
        directory_update(
            key,
            Some(initial.clone()),
            active.clone(),
            &mut list,
            &mut samples,
        );
        directory_update(
            key,
            Some(active.clone()),
            active.clone(),
            &mut list,
            &mut samples,
        );
        directory_update(key, Some(active), initial.clone(), &mut list, &mut samples);
        assert!(list.is_empty());
        assert_eq!(
            samples,
            vec![
                json!({"type":"telemetry","key":key,"telemetry":{"liveTps":23.5,"streaming":true}}),
                json!({"type":"telemetry","key":key}),
            ]
        );
        let stopped = json!({"key":key,"state":"stopped","telemetry":{"streaming":false}});
        directory_update(key, Some(initial), stopped.clone(), &mut list, &mut samples);
        assert_eq!(list, vec![stopped]);
        assert_eq!(samples.len(), 2);
        assert!(telemetry(&json!({"ttftMs":300001})).is_none());
        assert!(telemetry(&json!({"sampleCount":1.5})).is_none());
        assert!(telemetry(&json!({"streaming":"true"})).is_none());
    }

    #[test]
    fn known_items_send_only_delta() {
        let one = json!({"id":"a","text":"hi"});
        let known = json!([mark(&one).unwrap()]);
        let p = initial(
            "d:pi:a",
            json!({"items":[one,{"id":"b"}],"epoch":2}),
            Some(&known),
        )
        .unwrap();
        assert_eq!(p["items"], json!([{"id":"b"}]));
        assert_eq!(p["snapshot"].as_array().unwrap().len(), 2);
    }
}

#[test]
fn terminal_input_preserves_legacy_error_codes() {
    let wire: Value =
        serde_json::from_str(include_str!("../../../../../fixtures/D25/legacy-wire.json")).unwrap();
    for (i, e) in [
        CoreError::Invalid,
        CoreError::Busy,
        err(CliErrorCode::ReadOnly),
        err(CliErrorCode::DeviceOffline),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(
            json!({"type":"error","code":error_code(e)}),
            wire["server"][5 + i]
        );
    }
}
