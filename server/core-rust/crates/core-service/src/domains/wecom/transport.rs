use super::*;
use aes::cipher::{BlockDecryptMut, KeyIvInit, block_padding::NoPadding};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
};
use futures_util::{SinkExt, StreamExt};
use reqwest::Url;
use std::net::IpAddr;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, tungstenite::Message};
type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;
use std::sync::atomic::{AtomicBool, Ordering};
pub struct Request {
    packet: Value,
    reply: oneshot::Sender<Outcome>,
    // Exactly one side can claim a queued request: the socket writer or
    // the caller cancelling it before the first write.
    claimed: Arc<AtomicBool>,
    receipt: (String, Uuid),
}
pub enum Event {
    Frame(Value),
    Late(String, Uuid, Outcome),
}

pub type Output = mpsc::Sender<Request>;
fn rid(prefix: &str) -> String {
    format!("{prefix}_{}", Uuid::new_v4())
}
fn packet(v: Value) -> Message {
    Message::Text(v.to_string().into())
}
fn lost<T>(_: T) -> CoreError {
    CoreError::UnknownEffect
}
pub async fn connect(url: &str, bot: &str, secret: &str) -> Result<Socket> {
    timeout(Duration::from_secs(10),async{
        let (mut socket,_)=tokio_tungstenite::connect_async(url).await.map_err(lost)?;
        let id=rid("aibot_subscribe");
        socket.send(packet(json!({"cmd":"aibot_subscribe","headers":{"req_id":id},"body":{"bot_id":bot,"secret":secret}}))).await.map_err(lost)?;
        loop{
            let message=socket.next().await.ok_or(CoreError::Timeout)?.map_err(lost)?;
            if let Message::Text(raw)=message{
                let v:Value=serde_json::from_str(&raw).map_err(lost)?;
                if v["headers"]["req_id"]!=id {continue}
                // A subscription failure alone does not prove expired credentials.
                if v["errcode"]!=0{return Err(CoreError::Busy)}
                return Ok(socket)
            }
        }
    }).await.map_err(|_|CoreError::Timeout)?
}
pub async fn pump(
    mut socket: Socket,
    events: mpsc::Sender<Event>,
    mut requests: mpsc::Receiver<Request>,
) -> Result<()> {
    let mut beat = tokio::time::interval(Duration::from_secs(30));
    beat.tick().await;
    let mut missed = 0;
    let mut pending = HashMap::<String, (Instant, Request)>::new();
    loop {
        tokio::select! {
            _=beat.tick()=>{
                if missed>=2{return Err(CoreError::Timeout)}
                missed+=1;
                pending.retain(|_,(at,_)|at.elapsed()<Duration::from_secs(60));
                socket.send(packet(json!({"cmd":"ping","headers":{"req_id":rid("ping")}}))).await.map_err(lost)?;
            }
            Some(mut req)=requests.recv()=>{
                if req.reply.is_closed(){continue}
                let id=s(&req.packet["headers"]["req_id"]).to_owned();
                if pending.contains_key(&id){let _=req.reply.send(Outcome::NotSent);continue}
                let frame=packet(req.packet.take());
                if req.claimed.swap(true,Ordering::AcqRel){continue}
                pending.insert(id,(Instant::now(),req));
                socket.send(frame).await.map_err(lost)?;
            }
            message=socket.next()=>{
                match message.ok_or(CoreError::Timeout)?.map_err(lost)?{
                    Message::Text(raw)=>{
                        let frame:Value=serde_json::from_str(&raw).map_err(lost)?;
                        let id=s(&frame["headers"]["req_id"]);
                        if frame["body"]["event"]["eventtype"]=="disconnected_event"{return Err(CoreError::Conflict)}
                        match s(&frame["cmd"]){
                            "aibot_msg_callback"|"aibot_event_callback"=>events.try_send(Event::Frame(frame)).map_err(|_|CoreError::Busy)?,
                            "" if id.starts_with("ping_") && frame["errcode"]==0=>missed=0,
                            ""=>if let Some((_,req))=pending.remove(id){
                                let ack=match frame["errcode"].as_i64(){Some(0)=>Outcome::Sent(frame["body"]["msgid"].as_str().map(String::from)),Some(_)=>Outcome::Rejected,None=>Outcome::Unknown};
                                if let Err(ack)=req.reply.send(ack) && !matches!(ack,Outcome::Unknown) {
                                    let (key,attempt)=req.receipt;
                                    events.try_send(Event::Late(key,attempt,ack)).map_err(|_|CoreError::Busy)?;
                                }
                            }
                            _=>()
                        }
                    }
                    Message::Close(_)=>return Err(CoreError::Timeout),
                    _=>()
                }
            }
        }
    }
}
pub async fn send(
    out: &Output,
    chat: &str,
    request: &str,
    payload: &Value,
    receipt: (&str, Uuid),
) -> Outcome {
    let passive = !request.is_empty();
    let mut body = if payload["update"].is_object() {
        json!({"response_type":"update_template_card","template_card":payload["update"],"userids":[chat]})
    } else if payload["card"].is_object() {
        json!({"msgtype":"template_card","template_card":payload["card"]})
    } else if passive {
        json!({"msgtype":"stream","stream":{"id":Uuid::new_v4(),"finish":true,"content":payload["markdown"]}})
    } else {
        json!({"msgtype":"markdown","markdown":{"content":payload["markdown"]}})
    };
    let cmd = if !passive {
        body["chatid"] = json!(chat);
        "aibot_send_msg"
    } else if payload["update"].is_object() {
        "aibot_respond_update_msg"
    } else {
        "aibot_respond_msg"
    };
    let id = if passive { request.into() } else { rid(cmd) };
    let (tx, rx) = oneshot::channel();
    let claimed = Arc::new(AtomicBool::new(false));
    let req = Request {
        packet: json!({"cmd":cmd,"headers":{"req_id":id},"body":body}),
        reply: tx,
        claimed: claimed.clone(),
        receipt: (receipt.0.into(), receipt.1),
    };
    if out.try_send(req).is_err() {
        return Outcome::NotSent;
    }
    match timeout(Duration::from_secs(5), rx).await {
        Ok(Ok(ack)) => ack,
        _ if claimed.swap(true, Ordering::AcqRel) => Outcome::Unknown,
        _ => Outcome::NotSent,
    }
}
fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => {
            let [x, y, z, _] = a.octets();
            !(a.is_private()
                || a.is_loopback()
                || a.is_documentation()
                || a.is_link_local()
                || x == 0
                || x >= 224
                || x == 100 && (64..128).contains(&y)
                || x == 192 && y == 0 && z == 0
                || x == 198 && matches!(y, 18 | 19))
        }
        IpAddr::V6(a) => a.to_ipv4_mapped().map_or_else(
            || {
                let [x, y, ..] = a.segments();
                (0x2000..0x4000).contains(&x)
                    && x != 0x2002
                    && !(x == 0x2001 && (y < 0x200 || y == 0xdb8))
            },
            |v| public(v.into()),
        ),
    }
}
fn decrypt(data: &mut [u8], secret: &str) -> Result<Vec<u8>> {
    let key = zeroize::Zeroizing::new(
        STANDARD
            .decode(secret)
            .or_else(|_| STANDARD_NO_PAD.decode(secret))
            .map_err(|_| CoreError::Invalid)?,
    );
    if key.len() != 32 {
        return Err(CoreError::Invalid);
    }
    let bytes = cbc::Decryptor::<aes::Aes256>::new_from_slices(&key, &key[..16])
        .map_err(|_| CoreError::Invalid)?
        .decrypt_padded_mut::<NoPadding>(data)
        .map_err(|_| CoreError::Invalid)?;
    let pad = usize::from(*bytes.last().ok_or(CoreError::Invalid)?);
    if !(1..=32).contains(&pad)
        || pad >= bytes.len()
        || bytes.len() - pad > FILE_LIMIT
        || !bytes[bytes.len() - pad..]
            .iter()
            .all(|v| *v as usize == pad)
    {
        return Err(CoreError::Invalid);
    }
    Ok(bytes[..bytes.len() - pad].to_vec())
}
pub async fn download(file: &Value) -> Result<File> {
    let secret = text(&file["aeskey"], 128)?;
    let mut url = Url::parse(text(&file["url"], 8192)?).map_err(lost)?;
    for _ in 0..=5 {
        if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
            return Err(CoreError::Forbidden);
        }
        let host = url
            .host_str()
            .ok_or(CoreError::Invalid)?
            .trim_matches(['[', ']']);
        let addresses: Vec<_> = tokio::net::lookup_host((host, url.port().unwrap_or(443)))
            .await
            .map_err(lost)?
            .collect();
        if addresses.is_empty() || !addresses.iter().all(|addr| public(addr.ip())) {
            return Err(CoreError::Forbidden);
        }
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .resolve_to_addrs(host, &addresses)
            .build()
            .map_err(lost)?;
        let mut r = client.get(url.clone()).send().await.map_err(lost)?;
        let h = |k: &str| {
            r.headers()
                .get(k)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
        };
        if matches!(r.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            if h("location").is_empty() {
                return Err(CoreError::Invalid);
            }
            url = url.join(h("location")).map_err(lost)?;
            continue;
        }
        if !r.status().is_success() {
            return Err(CoreError::Invalid);
        }
        let disposition = h("content-disposition");
        let name = disposition
            .split(';')
            .find_map(|s| s.trim().strip_prefix("filename*=UTF-8''"))
            .map(|s| {
                percent_encoding::percent_decode_str(s)
                    .decode_utf8_lossy()
                    .into_owned()
            })
            .or_else(|| {
                disposition
                    .split(';')
                    .find_map(|s| s.trim().strip_prefix("filename="))
                    .map(|n| n.trim_matches('"').into())
            })
            .unwrap_or_else(|| {
                if file["image"] == true {
                    "图片".into()
                } else {
                    "文件".into()
                }
            });
        let mut bytes = vec![];
        while let Some(chunk) = r.chunk().await.map_err(lost)? {
            if bytes.len() + chunk.len() > FILE_LIMIT + 65536 {
                return Err(CoreError::TooLarge);
            }
            bytes.extend_from_slice(&chunk);
        }
        return Ok(File {
            name,
            data: decrypt(&mut bytes, secret)?,
        });
    }
    Err(CoreError::Forbidden)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn unsent_queue_can_be_cancelled_but_started_send_is_unknown() {
        let (out, mut requests) = mpsc::channel(1);
        let payload = json!({"markdown":"x"});
        let send_one = || send(&out, "u", "r", &payload, ("part", Uuid::new_v4()));
        assert!(matches!(send_one().await, Outcome::NotSent));
        assert!(matches!(send_one().await, Outcome::NotSent));
        let queued = requests.recv().await.unwrap();
        assert!(queued.claimed.swap(true, Ordering::AcqRel));
        let writer = async {
            let req = requests.recv().await.unwrap();
            assert!(!req.claimed.swap(true, Ordering::AcqRel));
            drop(req);
        };
        let (outcome, ()) = tokio::join!(send_one(), writer);
        assert!(matches!(outcome, Outcome::Unknown));
        drop(requests);
        assert!(matches!(send_one().await, Outcome::NotSent));
    }
    #[tokio::test]
    async fn subscribe_throttle_is_not_credential_rejection() {
        let server = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let url = format!("ws://{}", server.local_addr().unwrap());
        let peer = tokio::spawn(async move {
            let mut ws = tokio_tungstenite::accept_async(server.accept().await.unwrap().0)
                .await
                .unwrap();
            let frame = ws.next().await.unwrap().unwrap();
            let req: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
            ws.send(packet(json!({"headers":req["headers"],"errcode":429})))
                .await
                .unwrap();
        });
        assert!(matches!(
            connect(&url, "fixture", "fixture").await,
            Err(CoreError::Busy)
        ));
        peer.await.unwrap();
    }
    #[tokio::test]
    async fn socket_ack_and_attachment() {
        use aes::cipher::BlockEncryptMut;
        let mut bytes = [31; 32];
        bytes[0] = 1;
        let key = [5u8; 32];
        cbc::Encryptor::<aes::Aes256>::new_from_slices(&key, &key[..16])
            .unwrap()
            .encrypt_padded_mut::<NoPadding>(&mut bytes, 32)
            .unwrap();
        assert_eq!(decrypt(&mut bytes, &STANDARD.encode(key)).unwrap(), [1]);
        assert!(!public("::ffff:127.0.0.1".parse().unwrap()));
        assert!(!public("169.254.169.254".parse().unwrap()));
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", server.local_addr().unwrap());
        let peer = tokio::spawn(async move {
            let mut ws = tokio_tungstenite::accept_async(server.accept().await.unwrap().0)
                .await
                .unwrap();
            for cmd in ["aibot_subscribe", "aibot_respond_msg", "aibot_send_msg"] {
                let m = ws.next().await.unwrap().unwrap();
                let v: Value = serde_json::from_str(m.to_text().unwrap()).unwrap();
                assert_eq!(v["cmd"], cmd);
                if cmd == "aibot_subscribe" {
                    ws.send(packet(json!({"headers":{"req_id":"other"},"errcode":429})))
                        .await
                        .unwrap();
                }
                ws.send(packet(json!({"headers":v["headers"],"errcode":if cmd=="aibot_respond_msg"{10}else{0}}))).await.unwrap();
            }
            let _ = ws.next().await;
        });
        let socket = connect(&url, "b", "s").await.unwrap();
        let (out, requests) = mpsc::channel(4);
        let (events, _) = mpsc::channel(8);
        let stream = tokio::spawn(pump(socket, events, requests));
        assert!(matches!(
            send(
                &out,
                "u",
                "r",
                &json!({"markdown":"x"}),
                ("key", Uuid::new_v4())
            )
            .await,
            Outcome::Rejected
        ));
        assert!(matches!(
            send(
                &out,
                "u",
                "",
                &json!({"markdown":"x"}),
                ("key", Uuid::new_v4())
            )
            .await,
            Outcome::Sent(None)
        ));
        stream.abort();
        peer.await.unwrap();
    }
}
