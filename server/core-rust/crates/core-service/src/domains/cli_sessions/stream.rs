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
    sub: HashMap<String, bool>,
}
impl Drop for Viewer {
    fn drop(&mut self) {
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
    let mut n = v.to_string().len() + 32;
    for item in items {
        let len = item.to_string().len() + 1;
        if n + len > 900000 && !batch.is_empty() {
            v[field] = Value::Array(std::mem::take(&mut batch));
            v["continues"] = json!(true);
            result.push(Message::Text(v.to_string().into()));
            v[field] = Value::Null;
            if let Some(map) = v.as_object_mut() {
                map.remove("reset");
                map.remove("continues");
            }
            if field == "sessions" {
                v["devices"] = json!([])
            }
            if field == "upserts" {
                v["removes"] = json!([])
            }
            n = v.to_string().len() + 32;
        }
        n += len;
        batch.push(item)
    }
    v[field] = Value::Array(batch);
    result.push(Message::Text(v.to_string().into()));
    Ok(result)
}

pub(super) async fn connect(
    State(app): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(stream): Required<StreamContext>,
    upgrade: WebSocketUpgrade,
) -> http::Reply {
    let hub = app.service::<Hub>()?.as_ref().clone();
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
        sub: HashMap::new(),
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
    fn unwatch(&self, key: &str) {
        let Ok(mut streams) = self.0.streams.lock() else {
            return;
        };
        let Some(n) = streams.watchers.get_mut(key) else {
            return;
        };
        *n -= 1;
        if *n == 0 {
            streams.watchers.remove(key);
            if let Ok((d, r)) = split(key)
                && let Ok(links) = self.links()
                && let Some(l) = links.get(d)
            {
                let _=self.frame(d,l.socket,json!({"type":"cli.op","op":"unwatch","args":{"ref":r},"opId":Uuid::new_v4(),"deadlineMs":5000}));
            }
        }
    }
    pub(super) fn watch_key(&self, key: &str, epoch: Option<i64>) -> Result<()> {
        let (d, r) = split(key)?;
        let links = self.links()?;
        if let Some(l) = links.get(d) {
            let mut args = json!({"ref":r});
            if let Some(n) = epoch {
                args["epochFloor"] = json!(n)
            }
            if l.cap.has("conversation") {
                args["view"] = json!("both")
            }
            self.frame(d,l.socket,json!({"type":"cli.op","op":"watch","args":args,"opId":Uuid::new_v4(),"deadlineMs":5000}))?;
        }
        Ok(())
    }
}
impl Viewer {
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
            let v=event.map_err(|_|CoreError::Busy)?;
            match v["type"].as_str(){
            Some("list.delta"|"workbench"|"attention"|"summary"|"cli.team"|"cli.accounts"|"cli.auth") if listing=>{},
            Some("items"|"suggestion"|"requests"|"request.resolved") if v["key"].as_str().is_some_and(|k|self.sub.get(k).is_some_and(|compact|v["type"]!="items"||*compact==(v["view"]=="conversation")))=>{},
            Some("queue") if v["queue"]["sessionKey"].as_str().is_some_and(|k|self.sub.contains_key(k))=>{},
            _=>continue
            }
            partition(v.as_ref().clone())?
            }
            incoming=ws.recv()=>{
            last=Instant::now();
            let result=match incoming{
            Some(Ok(Message::Binary(b)))=>h.control(self.id,&Value::Null,Some(&b)).map(|_|vec![]),
            Some(Ok(Message::Text(t)))=>{
            let Ok(v)=serde_json::from_str::<Value>(&t)else{continue};
            let req=v.get("req").cloned();
            let res=self.input(ctx,&send,&mut listing,v).await;
            if let Err(e)=res{
            let code=match e{CoreError::Cli{code,..}=>code,CoreError::Busy=>CliErrorCode::Busy,CoreError::NotFound=>CliErrorCode::NotFound,_=>CliErrorCode::Invalid};
            let mut error=json!({"type":"error","code":code});if let Some(id)=req{error["req"]=id}
            Ok(partition(error)?)
            }else{res}
            }
            Some(Ok(Message::Ping(_)|Message::Pong(_)))=>continue,
            _=>return Ok(())
            };
            result.unwrap_or_else(|_|vec![Message::Text(json!({"type":"error","code":"read_only"}).to_string().into())])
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
                *listing = true;
                let sessions = h.sessions(ctx, None).await?;
                let devices = h.devices(ctx).await?;
                let mut frames =
                    partition(json!({"type":"list","sessions":sessions,"devices":devices}))?;
                let mut tx = h.0.store.read(ctx).await?;
                frames.extend(partition(tx.cli_attention().await?)?);
                let wb = tx.cli_board().await?;
                frames.extend(partition(json!({"type":"workbench","sessions":wb}))?);
                frames.extend(partition(json!({"type":"summary","paused":tx.cli_paused().await?,"running":sessions.iter().filter(|s|s["state"]=="running").count(),"waiting":sessions.iter().filter(|s|s["state"]=="waiting").count()}))?);
                Ok(frames)
            }
            "unsub.session" => {
                let k = string(&v, "key")?;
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
                let mut tx = h.0.store.read(ctx).await?;
                let page = tx.cli_page(key, None, compact, &h.0.cipher).await?;
                if self.sub.insert(key.into(), compact).is_none() {
                    let mut streams = h.0.streams.lock().map_err(|_| CoreError::Internal)?;
                    let n = streams.watchers.entry(key.into()).or_default();
                    *n += 1;
                    if *n == 1 {
                        h.watch_key(key, page["epoch"].as_i64())?
                    }
                }
                let mut frames = partition(initial(key, page, v.get("known"))?)?;
                frames.extend(partition(json!({"type":"requests","key":key,"requests":tx.cli_requests(Some(key),&h.0.cipher).await?}))?);
                if let Ok(q) = tx.cli_queue(key, &h.0.cipher).await {
                    frames.extend(partition(json!({"type":"queue","queue":q}))?)
                }
                Ok(frames)
            }
            _ => Err(CoreError::Invalid),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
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
