//! The socket belongs to the process which holds the channel. Reconnect is
//! the caller's decision after a new ownership check. No autonomous retries.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt, stream::FuturesUnordered};
use prost::Message as Proto;
use std::{collections::HashMap, time::Duration};
use tokio::time::Instant;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, tungstenite::Message};
use zeroize::Zeroizing;

#[cfg(feature = "test-support")]
pub mod fixture {
    use super::*;
    use std::net::SocketAddr;
    tokio::task_local! {pub(super) static LOCAL: (SocketAddr,SocketAddr);}

    /// Task-local, loopback-only provider for the synthetic connection
    /// tests. No configuration or environment variable can enable this.
    pub async fn provider<F: Future>(http: SocketAddr, ws: SocketAddr, run: F) -> F::Output {
        assert!(http.ip().is_loopback() && ws.ip().is_loopback());
        LOCAL.scope((http, ws), run).await
    }
    /// Initial app registration sends no credentials. The provider only
    /// exists inside the current synthetic test task.
    pub(crate) fn registration() -> Option<String> {
        LOCAL
            .try_with(|p| format!("http://{}/oauth/v1/app/registration", p.0))
            .ok()
    }
    pub fn event(v: Value) -> Message {
        Frame {
            method: 1,
            headers: vec![Header {
                key: "type".into(),
                value: "event".into(),
            }],
            payload: v.to_string().into_bytes(),
            ..Default::default()
        }
        .wire()
    }
    pub fn ack(m: Message) -> Option<i64> {
        let Message::Binary(b) = m else {
            return None;
        };
        let f = Frame::decode(b).ok()?;
        serde_json::from_slice::<Value>(&f.payload).ok()?["code"].as_i64()
    }
}

pub struct Credentials {
    pub app: String,
    pub brand: String,
    pub secret: Zeroizing<String>,
}
/// Only explicit scope/credential errors denote denied access. Error bodies
/// from throttling, service outages and proxies are not authorization proof.
fn check_response(status: u16, data: &Value) -> Result<()> {
    if status == 429 || status >= 500 {
        return Err(CoreError::Busy);
    }
    match data["code"].as_i64() {
        Some(0) if (200..300).contains(&status) => Ok(()),
        Some(99991672 | 99991679 | 99991676) => Err(CoreError::Forbidden),
        _ => Err(CoreError::Busy),
    }
}
async fn read_response(response: reqwest::Response) -> Result<Value> {
    let status = response.status().as_u16();
    let data = response.json().await.map_err(|_| CoreError::Busy)?;
    check_response(status, &data)?;
    Ok(data)
}
fn offline(status: &Value) -> bool {
    matches!(status.get("online_instance_cnt"), None | Some(Value::Null))
        || status["online_instance_cnt"].as_u64() == Some(0)
}
impl Credentials {
    pub fn origin(&self) -> Result<&'static str> {
        match self.brand.as_str() {
            "feishu" => Ok("https://open.feishu.cn"),
            "lark" => Ok("https://open.larksuite.com"),
            _ => Err(CoreError::Invalid),
        }
    }
    pub async fn authenticate(&self) -> Result<Api> {
        let origin = self.origin()?.to_owned();
        #[cfg(feature = "test-support")]
        let origin = match fixture::LOCAL.try_with(|p| p.0) {
            Ok(addr) if self.secret.as_str() == "synthetic-fixture" => format!("http://{addr}"),
            Ok(_) => return Err(CoreError::Forbidden),
            Err(_) if self.secret.as_str() == "synthetic-fixture" => {
                return Err(CoreError::Forbidden);
            }
            Err(_) => origin,
        };
        let http = client()?;
        let token = read_response(
            http.post(format!(
                "{origin}/open-apis/auth/v3/tenant_access_token/internal"
            ))
            .json(&json!({"app_id":self.app,"app_secret":self.secret.as_str()}))
            .send()
            .await
            .map_err(|_| CoreError::Busy)?,
        )
        .await?;
        Ok(Api {
            http,
            origin: origin.to_owned(),
            token: Zeroizing::new(field(&token["tenant_access_token"])?.into()),
        })
    }
    pub async fn connect(&self) -> Result<Connection> {
        self.connect_checked(false, async { Ok(()) }).await
    }
    /// A managed shared channel needs a positive zero, not an omitted count.
    /// Revalidate the original generation after the endpoint lookup, just
    /// before opening the actual socket.
    pub async fn connect_checked(
        &self,
        exclusive: bool,
        check: impl Future<Output = Result<()>>,
    ) -> Result<Connection> {
        let api = self.authenticate().await?;
        if exclusive {
            api.confirm_zero().await?;
        } else {
            api.require_offline().await?;
        }
        let resp = read_response(
            api.http
                .post(format!("{}/callback/ws/endpoint", api.origin))
                .header("locale", "zh")
                .json(&json!({"AppID":self.app,"AppSecret":self.secret.as_str()}))
                .send()
                .await
                .map_err(|_| CoreError::Busy)?,
        )
        .await?;
        let data = &resp["data"];
        let url = url::Url::parse(data["URL"].as_str().ok_or(CoreError::Invalid)?)
            .map_err(|_| CoreError::Invalid)?;
        #[cfg(feature = "test-support")]
        let permitted = match fixture::LOCAL.try_with(|p| p.1) {
            Ok(addr) => url.as_str() == format!("ws://{addr}/?service_id=1"),
            Err(_) => url.scheme() == "wss",
        };
        #[cfg(not(feature = "test-support"))]
        let permitted = url.scheme() == "wss";
        if !permitted {
            return Err(CoreError::Forbidden);
        }
        let service = url
            .query_pairs()
            .find(|p| p.0 == "service_id")
            .and_then(|p| p.1.parse().ok())
            .ok_or(CoreError::Invalid)?;
        let interval = data["ClientConfig"]["PingInterval"]
            .as_u64()
            .unwrap_or(60)
            .clamp(1, 300);
        let config = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
            .max_message_size(Some(MAX));
        check.await?;
        let (socket, _) =
            tokio_tungstenite::connect_async_with_config(url.as_str(), Some(config), true)
                .await
                .map_err(|_| CoreError::Busy)?;
        Ok(Connection {
            socket,
            service,
            interval: Duration::from_secs(interval),
        })
    }
}
pub fn client() -> Result<reqwest::Client> {
    crate::outbound::client_builder()
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(|_| CoreError::Internal)
}

pub struct Api {
    http: reqwest::Client,
    origin: String,
    token: Zeroizing<String>,
}
pub fn identifier(s: &str) -> Result<&str> {
    if s.is_empty()
        || s.len() > 512
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
    {
        return Err(CoreError::Invalid);
    }
    Ok(s)
}
impl Api {
    pub async fn confirm_zero(&self) -> Result<()> {
        let status = self.get("/open-apis/event/v1/connection").await?;
        if status["online_instance_cnt"].as_u64() != Some(0) {
            return Err(CoreError::Busy);
        }
        Ok(())
    }
    async fn require_offline(&self) -> Result<()> {
        // Some providers omit the zero count. Only a successful query can
        // establish that no other owner is connected.
        let status = self.get("/open-apis/event/v1/connection").await?;
        offline(&status).then_some(()).ok_or(CoreError::Busy)
    }
    pub fn into_token(self) -> Zeroizing<String> {
        self.token
    }
    pub async fn get(&self, path: &str) -> Result<Value> {
        if !path.starts_with("/open-apis/") {
            return Err(CoreError::Invalid);
        }
        let data = read_response(
            self.http
                .get(format!("{}{path}", self.origin))
                .bearer_auth(&*self.token)
                .send()
                .await
                .map_err(|_| CoreError::Busy)?,
        )
        .await?;
        Ok(data)
    }
    pub async fn resource(
        &self,
        chat: &str,
        group: bool,
        id: &str,
        parent: Option<&str>,
        resource: &Resource,
    ) -> Result<Value> {
        match resource {
            Resource::Quote => {
                let parent = parent.ok_or(CoreError::NotFound)?;
                let m = self.message(parent).await?;
                if m["chat_id"] != chat || m["message_id"] != parent {
                    return Err(CoreError::Forbidden);
                }
                Ok(m)
            }
            Resource::Members { page } if group => {
                let mut url = format!(
                    "/open-apis/im/v1/chats/{}/members?member_id_type=open_id&page_size=100",
                    identifier(chat)?
                );
                if let Some(p) = page {
                    if p.is_empty() || p.len() > 2048 {
                        return Err(CoreError::Invalid);
                    }
                    url.push_str("&page_token=");
                    url.extend(url::form_urlencoded::byte_serialize(p.as_bytes()));
                }
                let data = &self.get(&url).await?["data"];
                let items: Vec<_> = data["items"]
                    .as_array()
                    .ok_or(CoreError::Busy)?
                    .iter()
                    .filter_map(|item| {
                        let id = item["member_id"]
                            .as_str()
                            .or_else(|| item["open_id"].as_str())?;
                        Some(json!({"open_id":id,"name":item["name"].as_str()?}))
                    })
                    .collect();
                let more = data["has_more"].as_bool().unwrap_or(false);
                let next = if more {
                    Some(field(&data["page_token"])?)
                } else {
                    None
                };
                Ok(json!({"items":items,"next":next}))
            }
            Resource::Members { .. } => Err(CoreError::Forbidden),
            Resource::Image { key, .. } | Resource::Sticker { key } => {
                let quoted = matches!(resource, Resource::Image { quoted: true, .. });
                let kind = if matches!(resource, Resource::Sticker { .. }) {
                    "file"
                } else {
                    "image"
                };
                let mid = if quoted {
                    parent.ok_or(CoreError::NotFound)?
                } else {
                    id
                };
                // The resource endpoint itself checks the key/message pair.
                // Check chat ownership too before resolving the quoted image.
                if quoted {
                    let m = self.message(mid).await?;
                    if m["chat_id"] != chat || m["message_id"] != mid || m["deleted"] == true {
                        return Err(CoreError::Forbidden);
                    }
                }
                let mut res = self
                    .http
                    .get(format!(
                        "{}/open-apis/im/v1/messages/{}/resources/{}?type={kind}",
                        self.origin,
                        identifier(mid)?,
                        identifier(key)?
                    ))
                    .bearer_auth(&*self.token)
                    .timeout(Duration::from_secs(15))
                    .send()
                    .await
                    .map_err(|_| CoreError::Busy)?;
                if !res.status().is_success() {
                    return Err(CoreError::Busy);
                }
                const LIMIT: usize = 10 * 1024 * 1024;
                if res.content_length().is_some_and(|n| n > LIMIT as u64) {
                    return Err(CoreError::TooLarge);
                }
                let mut data = Vec::new();
                while let Some(chunk) = res.chunk().await.map_err(|_| CoreError::Busy)? {
                    if data.len() + chunk.len() > LIMIT {
                        return Err(CoreError::TooLarge);
                    }
                    data.extend_from_slice(&chunk);
                }
                let mime = match data.as_slice() {
                    [0x89, b'P', b'N', b'G', 13, 10, 26, 10, ..] => "image/png",
                    [255, 216, 255, ..] => "image/jpeg",
                    [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => "image/gif",
                    _ if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") => {
                        "image/webp"
                    }
                    _ => return Err(CoreError::Invalid),
                };
                Ok(json!({"base64":STANDARD.encode(data),"mime":mime}))
            }
        }
    }
    /// A separately receipted upload only returns a resource key. The
    /// following image message has its own UUID and fresh permission check.
    pub async fn upload(&self, s: &SendPart, encoded: &str) -> Result<Outcome> {
        let meta: Value = serde_json::from_str(&s.content).map_err(|_| CoreError::Invalid)?;
        let mime = field(&meta["mime"])?;
        if s.msg_type != "upload_image"
            || encoded.len() > 13981016
            || meta["digest"] != hash(encoded)
            || !matches!(
                mime,
                "image/png" | "image/jpeg" | "image/webp" | "image/gif"
            )
        {
            return Err(CoreError::Invalid);
        }
        let bytes = STANDARD.decode(encoded).map_err(|_| CoreError::Invalid)?;
        if bytes.is_empty() || bytes.len() > 10485760 {
            return Err(CoreError::TooLarge);
        }
        let boundary = Uuid::new_v4().simple().to_string();
        let mut body=format!("--{boundary}\r\nContent-Disposition: form-data; name=\"image_type\"\r\n\r\nmessage\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"image\"; filename=\"sticker.png\"\r\nContent-Type: {mime}\r\n\r\n").into_bytes();
        body.extend(bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let resp = self
            .http
            .post(format!("{}/open-apis/im/v1/images", self.origin))
            .header(
                "content-type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .bearer_auth(&*self.token)
            .body(body)
            .send()
            .await
            .map_err(dispatch_error)?;
        let status = resp.status().as_u16();
        let v = resp.json::<Value>().await.unwrap_or_default();
        let id = v["data"]["image_key"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        Ok(api_outcome(status, &v, id))
    }
    pub async fn message(&self, id: &str) -> Result<Value> {
        let v = self
            .get(&format!(
                "/open-apis/im/v1/messages/{}?card_msg_content_type=user_card_content",
                identifier(id)?
            ))
            .await?;
        let items = v["data"]["items"]
            .as_array()
            .filter(|a| a.len() == 1)
            .ok_or(CoreError::Invalid)?;
        Ok(items[0].clone())
    }
    /// Called only after the sending record commits and a final local recheck.
    /// Treat a broken reply as unknown even within the UUID window.
    pub async fn send(&self, s: &SendPart) -> Result<Outcome> {
        let path = format!("{}/open-apis/im/v1/messages", self.origin);
        let request = match (s.operation.as_str(), s.target_id.as_deref()) {
            ("patch", Some(id)) => self
                .http
                .patch(format!("{path}/{}", identifier(id)?))
                .json(&json!({"content":s.content})),
            ("send", Some(id)) if s.msg_type == "reaction" => {
                let data: Value =
                    serde_json::from_str(&s.content).map_err(|_| CoreError::Invalid)?;
                let emoji = identifier(field(&data["reaction_type"]["emoji_type"])?)?;
                self.http
                    .post(format!("{path}/{}/reactions", identifier(id)?))
                    .json(&json!({"reaction_type":{"emoji_type":emoji}}))
            }
            ("send", None) if s.msg_type == "reaction" => return Err(CoreError::Invalid),
            ("send", target) => {
                let url = match target {
                    Some(id) => format!("{path}/{}/reply", identifier(id)?),
                    None => format!("{path}?receive_id_type=chat_id"),
                };
                let mut body = json!({"receive_id":s.scope.chat_id,"msg_type":s.msg_type,"content":s.content,"uuid":s.uuid});
                if target.is_some() && !s.inline {
                    body["reply_in_thread"] = true.into()
                }
                self.http.post(url).json(&body)
            }
            _ => return Err(CoreError::Invalid),
        };
        let resp = request
            .bearer_auth(&*self.token)
            .send()
            .await
            .map_err(dispatch_error)?;
        let status = resp.status();
        let v = resp.json::<Value>().await.unwrap_or_default();
        let id = if s.msg_type == "reaction" {
            v["data"]["reaction_id"].as_str().map(str::to_owned)
        } else if s.operation == "patch" {
            s.target_id.clone()
        } else {
            v["data"]["message_id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
        };
        Ok(api_outcome(status.as_u16(), &v, id))
    }
}
fn api_outcome(status: u16, v: &Value, id: Option<String>) -> Outcome {
    let code = v["code"].as_i64();
    let state = match (status, code) {
        (200..=299, Some(0)) if id.is_some() => "sent",
        (408 | 500.., _) => "unknown",
        (429, _) => "retry",
        (
            _,
            Some(230049 | 230020 | 99991400 | 99991661 | 99991663 | 99991668 | 99991671 | 99991677),
        ) => "retry",
        (400..=499, _) => "failed",
        (_, Some(n)) if n != 0 => "failed",
        _ => "unknown",
    };
    Outcome {
        state: state.into(),
        message_id: id.filter(|_| state == "sent"),
        evidence: Some(code.map_or_else(|| format!("http:{status}"), |n| format!("api:{n}"))),
    }
}
/// Connection establishment and request construction cannot have sent a
/// provider operation. Never infer this from a timeout or a broken response.
pub fn dispatch_error(error: reqwest::Error) -> CoreError {
    if error.is_builder() {
        CoreError::Invalid
    } else if error.is_connect() {
        CoreError::Busy
    } else {
        CoreError::UnknownEffect
    }
}
pub fn before_send(error: &CoreError) -> Outcome {
    let permanent = matches!(
        error,
        CoreError::Invalid
            | CoreError::NotFound
            | CoreError::TooLarge
            | CoreError::Forbidden
            | CoreError::InputMismatch
    );
    Outcome {
        state: if permanent { "failed" } else { "retry" }.into(),
        message_id: None,
        evidence: Some("before_send".into()),
    }
}
/// send/upload map every failure after dispatch to UnknownEffect.
pub fn send_outcome(sent: Result<Outcome>) -> Outcome {
    match sent {
        Ok(outcome) => outcome,
        Err(CoreError::UnknownEffect) => unknown(),
        Err(err) => before_send(&err),
    }
}
pub fn unknown() -> Outcome {
    Outcome {
        state: "unknown".into(),
        message_id: None,
        evidence: None,
    }
}

const MAX: usize = 2 * 1024 * 1024;
#[derive(Clone, Proto)]
struct Header {
    #[prost(string, required, tag = "1")]
    key: String,
    #[prost(string, required, tag = "2")]
    value: String,
}
#[derive(Clone, Proto)]
struct Frame {
    #[prost(uint64, required, tag = "1")]
    seq: u64,
    #[prost(uint64, required, tag = "2")]
    log: u64,
    #[prost(int32, required, tag = "3")]
    service: i32,
    #[prost(int32, required, tag = "4")]
    method: i32,
    #[prost(message, repeated, tag = "5")]
    headers: Vec<Header>,
    #[prost(string, optional, tag = "6")]
    encoding: Option<String>,
    #[prost(string, optional, tag = "7")]
    format: Option<String>,
    #[prost(bytes, tag = "8")]
    payload: Vec<u8>,
    #[prost(string, optional, tag = "9")]
    log_new: Option<String>,
}
impl Frame {
    fn attr(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|h| h.key == name)
            .map(|h| h.value.as_str())
    }
    fn wire(&self) -> Message {
        Message::Binary(self.encode_to_vec().into())
    }
}
struct Fragments {
    expires: Instant,
    parts: Vec<Option<Vec<u8>>>,
    size: usize,
}
#[derive(Default)]
struct Cache(HashMap<String, Fragments>);
impl Cache {
    fn merge(&mut self, f: &Frame) -> Result<Option<Value>> {
        let count = f
            .attr("sum")
            .unwrap_or("1")
            .parse::<usize>()
            .map_err(|_| CoreError::Invalid)?;
        let index = f
            .attr("seq")
            .unwrap_or("0")
            .parse::<usize>()
            .map_err(|_| CoreError::Invalid)?;
        if count > 128 || index >= count || f.payload.len() > MAX {
            return Err(CoreError::TooLarge);
        }
        if count == 1 {
            return serde_json::from_slice(&f.payload)
                .map(Some)
                .map_err(|_| CoreError::Invalid);
        }
        let key = f
            .attr("message_id")
            .filter(|v| !v.is_empty())
            .ok_or(CoreError::Invalid)?;
        self.0.retain(|_, p| p.expires > Instant::now());
        if self.0.len() >= 32 && !self.0.contains_key(key) {
            return Err(CoreError::Busy);
        }
        let row = self.0.entry(key.into()).or_insert_with(|| Fragments {
            expires: Instant::now() + Duration::from_secs(30),
            parts: vec![None; count],
            size: 0,
        });
        if count != row.parts.len() {
            return Err(CoreError::InputMismatch);
        }
        if let Some(old) = &row.parts[index] {
            if *old != f.payload {
                return Err(CoreError::InputMismatch);
            }
        } else {
            row.size += f.payload.len();
            if row.size > MAX {
                return Err(CoreError::TooLarge);
            }
            row.parts[index] = Some(f.payload.clone())
        }
        if row.parts.iter().any(Option::is_none) {
            return Ok(None);
        }
        let row = self.0.remove(key).ok_or(CoreError::Internal)?;
        let bytes = row
            .parts
            .into_iter()
            .flatten()
            .flatten()
            .collect::<Vec<_>>();
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| CoreError::Invalid)
    }
}

pub struct Connection {
    socket: WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>,
    service: i32,
    interval: Duration,
}
impl Connection {
    pub async fn serve<F: Fn(Value) -> Fut, Fut: Future<Output = Result<Option<Value>>>>(
        self,
        stop: tokio_util::sync::CancellationToken,
        receive: F,
    ) -> Result<()> {
        self.serve_until(stop.cancelled(), receive).await
    }
    pub async fn serve_until<F: Fn(Value) -> Fut, Fut: Future<Output = Result<Option<Value>>>>(
        mut self,
        shutdown: impl Future<Output = ()>,
        receive: F,
    ) -> Result<()> {
        tokio::pin!(shutdown);
        let mut ping = tokio::time::interval(self.interval);
        let mut cache = Cache::default();
        let mut pending = FuturesUnordered::new();
        let mut last = Instant::now();
        loop {
            let write = tokio::select! {
            biased;
            _=&mut shutdown=>{
                // No more reads. Finish the already accepted callbacks and flush
                // their receipts before Close, within the job's drain budget.
                let _=tokio::time::timeout(Duration::from_millis(1800),async{
                    while let Some(ack)=pending.next().await{
                        if self.socket.send(ack).await.is_err(){break}
                    }
                }).await;
                let _=tokio::time::timeout(Duration::from_millis(400),self.socket.close(None)).await;
                return Ok(())
            }
            _=ping.tick()=>{
            if last.elapsed()>self.interval*2{return Err(CoreError::Timeout)}
            Frame{service:self.service,headers:vec![Header{key:"type".into(),value:"ping".into()}],..Frame::default()}.wire()
            }
            Some(ack)=pending.next()=>ack,
            item=self.socket.next(),if pending.len()<32=>{
            let Some(Ok(message))=item else{return Err(CoreError::Busy)};
            if message.is_close(){
                let _=tokio::time::timeout(Duration::from_millis(250),self.socket.flush()).await;
                return Ok(())
            }
            let Message::Binary(bytes)=message else{continue};
            last=Instant::now();
            let Ok(mut f)=Frame::decode(bytes) else{eprintln!("Feishu dropped malformed WebSocket frame");continue};
            if f.method!=1||f.attr("type")!=Some("event"){continue}
            let v=match cache.merge(&f){
                Ok(Some(v))=>v,Ok(None)=>continue,
                Err(_)=>{
                    if let Some(key)=f.attr("message_id"){cache.0.remove(key);}
                    eprintln!("Feishu dropped malformed event fragment");
                    continue
                }
            };
            let action=receive(v);
            pending.push(async move{
            let start=Instant::now();
            let response=match action.await{
            Ok(Some(body))=>json!({"code":200,"data":STANDARD.encode(body.to_string())}),
            Ok(None)=>json!({"code":200}),
            Err(_)=>json!({"code":500})
            };
            f.payload=response.to_string().into_bytes();
            f.headers.push(Header{key:"biz_rt".into(),value:start.elapsed().as_millis().to_string()});
            f.wire()
            });
            continue
            }
            };
            tokio::time::timeout(Duration::from_millis(800), self.socket.send(write))
                .await
                .map_err(|_| CoreError::Timeout)?
                .map_err(|_| CoreError::Busy)?;
        }
    }
}
impl Api {
    pub async fn upload_avatar(&self, bytes: &[u8], mime: &str) -> Result<String> {
        let ext = match mime {
            "image/png" => "png",
            "image/jpeg" => "jpg",
            "image/gif" => "gif",
            "image/webp" => "webp",
            _ => return Err(CoreError::Invalid),
        };
        if bytes.is_empty() || bytes.len() > 10 * 1024 * 1024 {
            return Err(CoreError::Invalid);
        }
        let boundary = Uuid::new_v4().simple().to_string();
        let mut body=format!("--{boundary}\r\nContent-Disposition: form-data; name=\"avatar\"; filename=\"avatar.{ext}\"\r\nContent-Type: {mime}\r\n\r\n").into_bytes();
        body.extend_from_slice(bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let res = self
            .http
            .post(format!(
                "{}/open-apis/application/v7/app_avatar/upload",
                self.origin
            ))
            .header(
                "content-type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .bearer_auth(&*self.token)
            .body(body)
            .send()
            .await
            .map_err(dispatch_error)?;
        if !res.status().is_success() {
            return Err(CoreError::UnknownEffect);
        }
        let v: Value = res.json().await.map_err(|_| CoreError::UnknownEffect)?;
        if v.get("code").is_some_and(|code| code != 0) {
            return Err(CoreError::UnknownEffect);
        }
        v["url"]
            .as_str()
            .or_else(|| v["data"]["url"].as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or(CoreError::UnknownEffect)
    }
    pub async fn profile(&self, app: &str, name: &str, locale: &str) -> Result<i64> {
        self.profile_with_avatar(app, name, locale, None).await
    }
    pub async fn profile_with_avatar(
        &self,
        app: &str,
        name: &str,
        locale: &str,
        avatar: Option<&str>,
    ) -> Result<i64> {
        let mut body = json!({"i18ns":[{"i18n_key":locale,"name":name}]});
        if let Some(url) = avatar {
            body["avatar_url"] = url.into()
        }
        let request = self
            .http
            .patch(format!(
                "{}/open-apis/application/v7/applications/{}/base",
                self.origin,
                identifier(app)?
            ))
            .bearer_auth(&*self.token)
            .json(&body);
        let response = request.send().await.map_err(dispatch_error)?;
        if response.status().is_server_error() {
            return Err(CoreError::UnknownEffect);
        }
        let v: Value = response
            .json()
            .await
            .map_err(|_| CoreError::UnknownEffect)?;
        v["code"].as_i64().ok_or(CoreError::UnknownEffect)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preflight_failures_and_transient_responses_are_distinct() {
        for status in [429, 500, 503] {
            assert_eq!(
                check_response(status, &json!({"code":99991672})),
                Err(CoreError::Busy)
            );
        }
        assert_eq!(
            check_response(200, &json!({"code":99991672})),
            Err(CoreError::Forbidden)
        );
        assert_eq!(
            check_response(200, &json!({"code":99991400})),
            Err(CoreError::Busy)
        );
        assert_eq!(send_outcome(Err(CoreError::UnknownEffect)).state, "unknown");
        assert_eq!(send_outcome(Err(CoreError::Invalid)).state, "failed");
        assert_eq!(before_send(&CoreError::Timeout).state, "retry");
    }
    #[test]
    fn connection_status_and_upload_rejections() {
        assert!(offline(&json!({})));
        assert!(offline(&json!({"online_instance_cnt":0})));
        for n in [json!(1), json!("bad")] {
            assert!(!offline(&json!({"online_instance_cnt":n})))
        }
        for (status, v, expected) in [
            (429, json!({}), "retry"),
            (400, json!({"code":123}), "failed"),
            (200, json!({"code":99991400}), "retry"),
            (200, json!({"code":0}), "unknown"),
            (503, json!({"code":123}), "unknown"),
        ] {
            assert_eq!(api_outcome(status, &v, None).state, expected);
        }
    }
    #[test]
    fn ordered_fragments_and_duplicates() {
        let mut cache = Cache::default();
        let mut f = Frame {
            method: 1,
            payload: b"1}".to_vec(),
            headers: [("message_id", "k"), ("sum", "2"), ("seq", "1")]
                .map(|(k, v)| Header {
                    key: k.into(),
                    value: v.into(),
                })
                .into(),
            ..Default::default()
        };
        assert_eq!(cache.merge(&f).unwrap(), None);
        assert_eq!(cache.merge(&f).unwrap(), None);
        f.headers[2].value = "0".into();
        f.payload = br#"{"x":"#.to_vec();
        assert_eq!(cache.merge(&f).unwrap(), Some(json!({"x":1})));
    }
}

#[cfg(test)]
mod network_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    async fn connection_query(answer: Option<&str>) -> Result<()> {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let api = Api {
            http: reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_millis(if answer.is_some() {
                    2000
                } else {
                    100
                }))
                .build()
                .unwrap(),
            origin: format!("http://{}", listener.local_addr().unwrap()),
            token: Zeroizing::new(String::new()),
        };
        let provider = async {
            let (mut io, _) = listener.accept().await.unwrap();
            let mut data = Vec::new();
            while !data.ends_with(b"\r\n\r\n") {
                assert!(io.read_buf(&mut data).await.unwrap() > 0);
            }
            assert!(data.starts_with(b"GET /open-apis/event/v1/connection "));
            if let Some(reply) = answer {
                io.write_all(reply.as_bytes()).await.unwrap();
                io.shutdown().await.unwrap();
            }
            std::future::pending::<()>().await
        };
        tokio::select! {
            _=provider=>unreachable!(),
            status=api.require_offline()=>status
        }
    }
    #[tokio::test]
    async fn successful_query_with_missing_online_count_allows_dial() {
        assert_eq!(
            connection_query(Some(
                "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{\"code\":0}"
            ))
            .await,
            Ok(())
        );
    }
    #[tokio::test]
    async fn failed_or_timed_out_query_prevents_dial() {
        for answer in [
            Some("HTTP/1.1 503 Unavailable\r\nConnection: close\r\n\r\n{\"code\":0}"),
            Some("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{\"code\":123}"),
            None,
        ] {
            assert_eq!(connection_query(answer).await, Err(CoreError::Busy));
        }
    }
    fn send_part() -> SendPart {
        SendPart {
            scope: Scope {
                app_id: "a".into(),
                tenant_key: "t".into(),
                chat_id: "c".into(),
                actor_open_id: "o".into(),
                group: false,
                binding_version: 2,
                identity_version: 1,
            },
            source_key: "reply:s".into(),
            part: 1,
            uuid: "stable_id".into(),
            operation: "send".into(),
            msg_type: "post".into(),
            target_id: Some("om_root".into()),
            content: json!({"zh_cn":{"content":[[{"tag":"md","text":"**body**"}]]}}).to_string(),
            inline: false,
        }
    }
    #[tokio::test]
    async fn scoped_resources_and_avatar_publication() {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let api = Api {
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            origin: format!("http://{}", listener.local_addr().unwrap()),
            token: Zeroizing::new(String::new()),
        };
        let provider = async {
            for (path,expected,answer) in [
                ("GET /open-apis/im/v1/messages/parent?", "",br#"{"code":0,"data":{"items":[{"chat_id":"c","message_id":"parent"}]}}"#.as_slice()),
                ("GET /open-apis/im/v1/messages/child/resources/img?type=image","",b"GIF89a"),
                ("GET /open-apis/im/v1/messages/child/resources/icon?type=file","",b"GIF89a"),
                ("GET /open-apis/im/v1/chats/c/members?", "page_token=a%2Bb",br#"{"code":0,"data":{"has_more":true,"page_token":"next","items":[{"member_id":"ou_a","name":"A","extra":"private"}]}}"#),
                ("POST /open-apis/application/v7/app_avatar/upload","filename=\"avatar.gif\"",br#"{"code":0,"data":{"url":"asset"}}"#),
                ("PATCH /open-apis/application/v7/applications/app/base","\"avatar_url\":\"asset\"",br#"{"code":0}"#),
            ]{
                let(mut io,_)=listener.accept().await.unwrap();
                let mut data=Vec::new();
                loop{
                    let n=io.read_buf(&mut data).await.unwrap();
                    assert!(n>0 && data.len()<8192);
                    let s=String::from_utf8_lossy(&data);
                    if let Some((head,body))=s.split_once("\r\n\r\n"){
                        let len=head.lines().find_map(|l|l.to_lowercase().strip_prefix("content-length: ")?.parse::<usize>().ok()).unwrap_or(0);
                        if body.len()<len{continue}
                        assert!(s.starts_with(path) && s.contains(expected));
                        break
                    }
                }
                io.write_all(format!("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",answer.len()).as_bytes()).await.unwrap();
                io.write_all(answer).await.unwrap();
            }
        };
        let consumer = async {
            assert!(
                api.resource("c", false, "child", None, &Resource::Members { page: None })
                    .await
                    .is_err()
            );
            assert_eq!(
                api.resource("c", false, "child", Some("parent"), &Resource::Quote)
                    .await
                    .unwrap()["message_id"],
                "parent"
            );
            assert_eq!(
                api.resource(
                    "c",
                    false,
                    "child",
                    None,
                    &Resource::Image {
                        key: "img".into(),
                        quoted: false
                    }
                )
                .await
                .unwrap()["mime"],
                "image/gif"
            );
            assert_eq!(
                api.resource(
                    "c",
                    false,
                    "child",
                    None,
                    &Resource::Sticker { key: "icon".into() }
                )
                .await
                .unwrap()["mime"],
                "image/gif"
            );
            assert_eq!(
                api.resource(
                    "c",
                    true,
                    "child",
                    None,
                    &Resource::Members {
                        page: Some("a+b".into())
                    }
                )
                .await
                .unwrap(),
                json!({"items":[{"open_id":"ou_a","name":"A"}],"next":"next"})
            );
            let url = api.upload_avatar(b"GIF89a", "image/gif").await.unwrap();
            assert_eq!(
                api.profile_with_avatar("app", "Bot", "en_us", Some(&url))
                    .await
                    .unwrap(),
                0
            );
        };
        tokio::join!(provider, consumer);
    }
    #[tokio::test]
    async fn refused_connection_has_no_external_effect() {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let api = Api {
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            origin: format!("http://{}", socket.local_addr().unwrap()),
            token: Zeroizing::new("fixture".into()),
        };
        let outcome = send_outcome(api.send(&send_part()).await);
        assert_eq!(outcome.state, "retry");
        assert_eq!(outcome.evidence.as_deref(), Some("before_send"));
    }
    #[tokio::test]
    async fn provider_disconnect_after_body_is_unknown() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = Api {
            http: client().unwrap(),
            origin: format!("http://{}", listener.local_addr().unwrap()),
            token: Zeroizing::new("fake".to_owned()),
        };
        let part = send_part();
        let peer = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut data = Vec::new();
            loop {
                let n = stream.read_buf(&mut data).await.unwrap();
                assert!(n > 0 && data.len() < 8192);
                if let Some(offset) = data.windows(4).position(|w| w == b"\r\n\r\n")
                    && let Ok(v) = serde_json::from_slice::<Value>(&data[offset + 4..])
                {
                    assert_eq!(v["uuid"], part.uuid);
                    assert_eq!(v["reply_in_thread"], true);
                    break;
                }
            }
            stream.shutdown().await.unwrap();
        };
        let (sent, _) = tokio::join!(api.send(&part), peer);
        assert!(matches!(sent, Err(CoreError::UnknownEffect)));
    }
    #[test]
    fn reconcile_requires_full_post_proof() {
        let p = send_part();
        let mut m = json!({"message_id":"om_answer","chat_id":"c","msg_type":"post","sender":{"id":"a","sender_type":"app","id_type":"app_id"},"parent_id":"om_root","body":{"content":"plain","content_v2":p.content}});
        assert!(matches_delivery(&p, "om_answer", &m));
        m["body"]["content_v2"] = json!({"text":"body"}).to_string().into();
        assert!(!matches_delivery(&p, "om_answer", &m));
        m["body"]["content_v2"] = p.content.clone().into();
        m["chat_id"] = "wrong".into();
        assert!(!matches_delivery(&p, "om_answer", &m));
    }
}

#[cfg(test)]
mod socket_tests {
    use super::*;
    use tokio::{net::TcpListener, sync::Notify, time::timeout};
    use tokio_util::sync::CancellationToken;

    fn event(seq: u64) -> Frame {
        Frame {
            seq,
            method: 1,
            service: 1,
            headers: vec![Header {
                key: "type".into(),
                value: "event".into(),
            }],
            payload: b"{}".to_vec(),
            ..Frame::default()
        }
    }
    #[tokio::test]
    async fn revoked_socket_drains_ack_before_close_and_ignores_bad_fragment() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let revoke = CancellationToken::new();
        let peer = async {
            let mut ws = tokio_tungstenite::accept_async(listener.accept().await.unwrap().0)
                .await
                .unwrap();
            let mut bad = event(1);
            bad.headers.push(Header {
                key: "seq".into(),
                value: "7".into(),
            });
            ws.send(bad.wire()).await.unwrap();
            ws.send(event(2).wire()).await.unwrap();
            let mut ack = false;
            loop {
                match ws.next().await.unwrap().unwrap() {
                    Message::Binary(v) => {
                        let f = Frame::decode(v).unwrap();
                        if f.method == 1 {
                            assert_eq!(f.seq, 2);
                            assert_eq!(
                                serde_json::from_slice::<Value>(&f.payload).unwrap()["code"],
                                200
                            );
                            ack = true;
                        }
                    }
                    Message::Close(_) => {
                        assert!(ack);
                        break;
                    }
                    _ => {}
                }
            }
        };
        let client = async {
            let (socket, _) = tokio_tungstenite::connect_async(url).await.unwrap();
            Connection {
                socket,
                service: 1,
                interval: Duration::from_secs(60),
            }
            .serve_until(revoke.cancelled(), |_| async {
                revoke.cancel();
                tokio::time::sleep(Duration::from_millis(20)).await;
                Ok(None)
            })
            .await
            .unwrap()
        };
        timeout(Duration::from_secs(3), async {
            tokio::join!(client, peer);
        })
        .await
        .unwrap();
    }
    #[tokio::test]
    async fn peer_close_exits_before_next_heartbeat() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let peer = async {
            let mut ws = tokio_tungstenite::accept_async(listener.accept().await.unwrap().0)
                .await
                .unwrap();
            ws.close(None).await.unwrap();
            let _ = ws.next().await;
        };
        let client = async {
            let (socket, _) = tokio_tungstenite::connect_async(url).await.unwrap();
            Connection {
                socket,
                service: 1,
                interval: Duration::from_secs(60),
            }
            .serve(CancellationToken::new(), |_| async { Ok(None) })
            .await
            .unwrap()
        };
        timeout(Duration::from_secs(2), async {
            tokio::join!(client, peer);
        })
        .await
        .unwrap();
    }
    /// Two events on one socket. Event 1 is waiting for a simulated commit.
    /// Event 2 must be processed and acknowledged without releasing event 1.
    #[tokio::test]
    async fn ack_after_commit_without_blocking_the_socket() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let stop = CancellationToken::new();
        let commit = Notify::new();
        let peer = async {
            let mut socket = tokio_tungstenite::accept_async(listener.accept().await.unwrap().0)
                .await
                .unwrap();
            for seq in [1_u64, 2] {
                let f = Frame {
                    seq,
                    method: 1,
                    service: 1,
                    headers: vec![Header {
                        key: "type".into(),
                        value: "event".into(),
                    }],
                    payload: json!({"id":seq}).to_string().into_bytes(),
                    ..Frame::default()
                };
                socket.send(f.wire()).await.unwrap();
            }
            for expected in [2, 1] {
                loop {
                    let Message::Binary(body) = socket.next().await.unwrap().unwrap() else {
                        continue;
                    };
                    let f = Frame::decode(body).unwrap();
                    if f.method == 0 {
                        continue;
                    }
                    assert_eq!(f.seq, expected);
                    assert_eq!(
                        serde_json::from_slice::<Value>(&f.payload).unwrap()["code"],
                        200
                    );
                    if expected == 2 {
                        commit.notify_one()
                    }
                    break;
                }
            }
            stop.cancel();
            while let Some(Ok(frame)) = socket.next().await {
                if frame.is_close() {
                    break;
                }
            }
        };
        let client = async {
            let (socket, _) = tokio_tungstenite::connect_async(url).await.unwrap();
            Connection {
                socket,
                service: 1,
                interval: Duration::from_secs(60),
            }
            .serve(stop.clone(), |v| {
                let barrier = &commit;
                async move {
                    if v["id"] == 1 {
                        barrier.notified().await
                    }
                    Ok(None)
                }
            })
            .await
            .unwrap();
        };
        timeout(Duration::from_secs(4), async {
            tokio::join!(client, peer);
        })
        .await
        .unwrap();
    }
}
