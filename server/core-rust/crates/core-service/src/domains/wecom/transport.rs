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
fn clean_frame(frame: &Value) -> bool {
    let body = &frame["body"];
    let id = s(&frame["headers"]["req_id"]);
    if id.len() > 512 || id.chars().any(char::is_control) {
        return false;
    }
    for value in [
        &frame["cmd"],
        &body["from"]["userid"],
        &body["chatid"],
        &body["msgid"],
        &body["aibotid"],
        &body["event"]["event_key"],
        &body["event"]["task_id"],
    ] {
        if s(value).chars().any(char::is_control) {
            return false;
        }
    }
    // JSON-escaped control bytes must never reach a PostgreSQL text field.
    fn safe(v: &Value) -> bool {
        match v {
            Value::String(t) => !t
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r')),
            Value::Array(a) => a.iter().all(safe),
            Value::Object(o) => o.values().all(safe),
            _ => true,
        }
    }
    safe(body)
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
                // The caller can cancel while the socket is backpressured.
                std::future::poll_fn(|cx|socket.poll_ready_unpin(cx)).await.map_err(lost)?;
                if req.claimed.swap(true,Ordering::AcqRel){continue}
                pending.insert(id,(Instant::now(),req));
                socket.start_send_unpin(frame).map_err(lost)?;
                socket.flush().await.map_err(lost)?;
            }
            message=socket.next()=>{
                match message.ok_or(CoreError::Timeout)?.map_err(lost)?{
                    Message::Text(raw)=>{
                        let Ok(frame)=serde_json::from_str::<Value>(&raw) else{continue};
                        if !clean_frame(&frame){continue}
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
fn attachment_name(disposition: &str, image: bool) -> String {
    let mut plain = None;
    let mut encoded = None;
    for part in disposition.split(';') {
        let Some((key, raw)) = part.trim().split_once('=') else {
            continue;
        };
        let raw = raw.trim().trim_matches('"').trim();
        if key.trim().eq_ignore_ascii_case("filename*") {
            if let Some((encoding, tail)) = raw.split_once('\'')
                && encoding.eq_ignore_ascii_case("utf-8")
                && let Some((_, value)) = tail.split_once('\'')
            {
                encoded = percent_encoding::percent_decode_str(value)
                    .decode_utf8()
                    .ok();
            }
        } else if key.trim().eq_ignore_ascii_case("filename") {
            plain = Some(raw)
        }
    }
    for candidate in [encoded.as_deref(), plain].into_iter().flatten() {
        let name: String = candidate
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or_default()
            .trim()
            .chars()
            .filter(|c| !c.is_control() && !matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|'))
            .collect();
        let name = name.trim().trim_matches('.').trim();
        if !name.is_empty() && name.encode_utf16().count() <= 200 {
            return name.into();
        }
    }
    if image {
        "图片".into()
    } else {
        "文件".into()
    }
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
        if core_domain::domains::models::network::private_name(host) {
            return Err(CoreError::Forbidden);
        }
        let addresses: Vec<_> = tokio::net::lookup_host((host, url.port().unwrap_or(443)))
            .await
            .map_err(lost)?
            .collect();
        if addresses.is_empty() || !addresses.iter().all(|addr| public(addr.ip())) {
            return Err(CoreError::Forbidden);
        }
        let client = core_domain::outbound::direct_client_builder()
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
        let name = attachment_name(disposition, file["image"] == true);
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
    #[tokio::test]
    async fn replacement_and_shutdown_drain_unsent_and_keep_started_writes_unknown() {
        use core_store::{
            postgres::fixture::{Database, call, isolated},
            test_support::workspace,
        };
        async fn scenario(db: Database) {
            let store = Arc::new(db.store().await);
            let ctx = Arc::new(workspace(db.wid, 1).0);
            let fence = Arc::new(ctx.claim(&*store, &call()).await.unwrap());
            db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
             INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
             INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name) VALUES(app.current_wid(),'a','personal','local-owner','active','first');
             INSERT INTO app.personal_connectors(wid,id,workspace_id,owner_user_id,kind,name,enabled,version,url,transport,created_at)
               VALUES(app.current_wid(),'a','personal','local-owner','wecom','a',1,1,'wss://example.test','http',1);
             INSERT INTO app.personal_wecom_apps(wid,connector_id,wecom_bot_id,bot_secret,bot_id,connection,created_at)
               VALUES(app.current_wid(),'a','w1','synthetic','a','connected',1);").await;
            for (key, replace, started) in [
                ("notice:replace", true, false),
                ("notice:stop", false, false),
                ("notice:replace-started", true, true),
                ("notice:stop-started", false, true),
            ] {
                let mut r = Receiver::from_row(
                    &store
                        .read(&ctx)
                        .await
                        .unwrap()
                        .wecom_app("a")
                        .await
                        .unwrap(),
                )
                .unwrap();
                let mut tx = store.write(&ctx, &fence).await.unwrap();
                let message = || Outgoing {
                    key,
                    chat: "chat",
                    card: false,
                    answer: None,
                };
                let Reservation::New(attempt) = tx.wecom_reserve(&r, message()).await.unwrap()
                else {
                    panic!()
                };
                tx.commit().await.unwrap();
                let (out, mut queue) = mpsc::channel::<Request>(1);
                let (queued, waiting) = oneshot::channel();
                let mut workers = JoinSet::new();
                let stop = CancellationToken::new();
                let token = stop.clone();
                let pump = async move {
                    let request = queue.recv().await.unwrap();
                    if started {
                        assert!(!request.claimed.swap(true, Ordering::AcqRel));
                    }
                    queued.send(()).unwrap();
                    std::future::pending::<Result<()>>().await
                };
                let process = {
                    let (store, ctx, fence) = (store.clone(), ctx.clone(), fence.clone());
                    async move {
                        let outcome = send(
                            &out,
                            "chat",
                            "",
                            &json!({"markdown":"fixture"}),
                            (key, attempt),
                        )
                        .await;
                        sleep(Duration::from_millis(20)).await;
                        store
                            .register_result(
                                &ctx,
                                &fence,
                                &ChannelResult::Receipt {
                                    key,
                                    attempt,
                                    outcome,
                                },
                            )
                            .await
                    }
                };
                let handle =
                    workers.spawn(async move { drive_socket(&token, pump, process).await });
                let mut active = HashMap::from([(
                    "a".into(),
                    Running {
                        receiver: r.clone(),
                        stop,
                        handle,
                    },
                )]);
                waiting.await.unwrap();
                let mut desired = HashMap::new();
                if replace {
                    db.seed(
                        &store,
                        &ctx,
                        &fence,
                        "UPDATE app.personal_connectors SET version=version+1 WHERE id='a'",
                    )
                    .await;
                    r.version += 1;
                    desired.insert("a".into(), r.clone());
                }
                timeout(
                    CHANNEL_STOP,
                    stop_obsolete(&mut workers, &mut active, &desired),
                )
                .await
                .unwrap()
                .unwrap();
                assert!(active.is_empty() && workers.is_empty());
                let status: String = sqlx::query_scalar(
                    "SELECT state FROM app.personal_wecom_outbound WHERE source_key=$1",
                )
                .bind(key)
                .fetch_one(&db.admin)
                .await
                .unwrap();
                assert_eq!(status, if started { "unknown" } else { "retry" });
                let mut tx = store.write(&ctx, &fence).await.unwrap();
                tx.wecom_maintain(true).await.unwrap();
                tx.commit().await.unwrap();
                let mut tx = store.write(&ctx, &fence).await.unwrap();
                let blocked = matches!(
                    tx.wecom_reserve(&r, message()).await.unwrap(),
                    Reservation::Blocked
                );
                assert_eq!(blocked, started);
            }
        }
        isolated(scenario).await;
    }

    #[test]
    fn hostile_control_bytes_do_not_reach_the_receiver() {
        assert!(!clean_frame(&json!({"body":{"from":{"userid":"u\n"}}})));
        assert!(!clean_frame(&json!({"headers":{"req_id":"r\r"}})));
        assert!(!clean_frame(&json!({"body":{"text":{"content":"x\0"}}})));
        assert!(clean_frame(&json!({"body":{"text":{"content":"a\nb\tc"}}})));
    }
    #[test]
    fn disposition_always_produces_a_valid_d14_filename() {
        let key = WorkspaceCipher::from_root(&[5; 32], None).unwrap();
        for (raw, image, expected) in [
            (r#"attachment; filename="""#, false, "文件"),
            (
                "attachment; filename*=utf-8''%2e%2e%2f%E5%9B%BE.png",
                true,
                "图.png",
            ),
            (
                "filename=backup; FILENAME*=UtF-8'zh'..%5Cnote%00.txt",
                false,
                "note.txt",
            ),
            ("filename=../../", true, "图片"),
            ("filename*=UTF-8''%FF; filename=other", false, "other"),
            ("filename=..", true, "图片"),
            (&format!("filename={}", "x".repeat(201)), false, "文件"),
        ] {
            let name = attachment_name(raw, image);
            assert_eq!(name, expected);
            assert!(
                files::prepare(
                    File {
                        name,
                        data: vec![1]
                    },
                    "bot",
                    &key
                )
                .is_ok()
            );
        }
    }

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

    #[tokio::test]
    async fn download_stays_direct_pinned_and_rejects_private_or_http_urls() {
        let key = STANDARD.encode([7u8; 32]);
        for bad_url in [
            "http://example.com/file.bin",
            "https://127.0.0.1/file.bin",
            "https://169.254.169.254/latest/meta-data",
            "https://localhost/file.bin",
            "https://user:pass@example.com/file.bin",
        ] {
            let err = match download(&json!({"aeskey": key, "url": bad_url})).await {
                Ok(_) => panic!("expected Forbidden for {bad_url}"),
                Err(err) => err,
            };
            assert!(
                matches!(err, CoreError::Forbidden),
                "expected Forbidden for {bad_url}, got {err:?}"
            );
        }
    }
}
