//! Synthetic DCP peer, real client requests through independently running G and W.
//! Frame shapes follow cac6ae04 cli-agents/hub.ts (onReply, onTurn and sendCli).
use super::*;
use core_wire::domains::devices::Paired;
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn connect(addr: SocketAddr, path: &str, token: &str) -> Socket {
    let mut request = format!("ws://{addr}{path}").into_client_request().unwrap();
    request
        .headers_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    connect_async(request).await.expect("signed websocket").0
}
async fn send(ws: &mut Socket, v: Value) {
    ws.send(Message::text(v.to_string())).await.unwrap();
}
async fn receive(ws: &mut Socket, kind: &str) -> Value {
    timeout(Duration::from_secs(10), async {
        loop {
            match ws.next().await.expect("socket ended").unwrap() {
                Message::Text(text) => {
                    let v: Value = serde_json::from_str(&text).unwrap();
                    assert_ne!(v["type"], "error", "error while awaiting {kind}");
                    if v["type"] == kind {
                        return v;
                    }
                    assert_ne!(
                        v["type"], "cli.op",
                        "unexpected operation while awaiting {kind}"
                    );
                }
                Message::Ping(p) => ws.send(Message::Pong(p)).await.unwrap(),
                Message::Close(_) => panic!("socket closed while awaiting {kind}"),
                _ => {}
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {kind}"))
}
async fn hello(public: SocketAddr, device: &Paired) -> (Socket, Value) {
    let mut ws = connect(public, "/dcp/v1/connect", &device.token).await;
    send(
        &mut ws,
        json!({"type":"hello","policyVersion":1,"platform":"linux",
        "identity":{"supported":["device.info","cli.agents"]},
        "cliAgents":{"version":1,"engines":["codex"],"features":["accounts"],
        "terminal":{"name":"herdr-core","version":"1","ready":true}}}),
    )
    .await;
    assert_eq!(
        receive(&mut ws, "bound").await["deviceId"],
        device.device_id
    );
    let page = receive(&mut ws, "cli.resync").await;
    (ws, page)
}
async fn command(ws: &mut Socket, op: &str, result: Value) -> Value {
    let task = receive(ws, "cli.op").await;
    assert_eq!(task["op"], op);
    assert!(task["opId"].is_string());
    send(
        ws,
        json!({"type":"cli.reply","opId":task["opId"],"ok":true,"result":result}),
    )
    .await;
    task
}
async fn request(req: reqwest::RequestBuilder) -> Value {
    let response = req.send().await.unwrap();
    let status = response.status();
    let payload = response.json::<Value>().await.unwrap();
    assert_eq!(status, 200, "code {:?}", payload["code"]);
    payload
}

impl Programs {
    pub(in crate::compose::integration) async fn cli_flow(
        mut self,
        public: SocketAddr,
        internal: SocketAddr,
        workspace: SocketAddr,
        db: &Database,
        device: &Paired,
    ) {
        let mut worker = self.worker.spawn().unwrap();
        listening(&mut worker, workspace).await;
        let mut edge = self.edge.spawn().unwrap();
        listening(&mut edge, internal).await;
        listening(&mut edge, public).await;
        let origin = format!("http://{public}");
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap();
        let token = login(&client, &origin).await;
        let post = |path: &str, v: Value| {
            client
                .post(format!("{origin}/api/cli-agents/{path}"))
                .bearer_auth(&token)
                .json(&v)
        };
        let mut viewer = connect(public, "/api/cli-agents/stream", &token).await;
        send(&mut viewer, json!({"type":"sub.list"})).await;
        receive(&mut viewer, "list").await;
        let (mut ws, first) = hello(public, device).await;
        assert!(first["reconcileOps"].is_null());
        send(
            &mut ws,
            json!({"type":"cli.sessions","full":true,"seq":1,"upserts":[],"removes":[]}),
        )
        .await;
        receive(&mut viewer, "list.delta").await;
        let reference = "codex:fixture";
        let key = format!("{}:{reference}", device.device_id);
        let start = json!({"deviceId":device.device_id,"engine":"codex","cwd":"/demo","requestId":"launch-1"});
        let (created, launch) = tokio::join!(
            request(post("start", start.clone())),
            command(&mut ws, "start", json!({"ref":reference,"cwd":"/demo"}))
        );
        assert_eq!(created["key"], key);
        assert_eq!(launch["args"]["engine"], "codex");
        assert_eq!(request(post("start", start)).await, created);
        let directory = json!({"type":"cli.sessions","seq":2,"full":true,"removes":[],"upserts":[{
            "engine":"codex","nativeId":"fixture","title":"Synthetic","cwd":"/demo","configDir":"",
            "state":"idle","liveIn":"nexbot","terminal":"term","lastActivityAt":now()}]});
        send(&mut ws, directory.clone()).await;
        assert_eq!(
            receive(&mut viewer, "list.delta").await["upserts"][0]["key"],
            key
        );
        // Exercise both incoming DCP routing and the socket-pinned result writer.
        send(&mut ws,json!({"type":"cli.todo.call","ref":reference,"callId":"tasks-1","command":"list","args":{}})).await;
        let tasks = receive(&mut ws, "cli.todo.result").await;
        assert_eq!(tasks["callId"], "tasks-1");
        assert_eq!(tasks["ok"], true);
        send(&mut viewer, json!({"type":"sub.session","key":key})).await;
        command(&mut ws, "read", json!({"epoch":1,"items":[],"more":false})).await;
        assert_eq!(receive(&mut ws, "cli.op").await["op"], "watch");
        assert_eq!(receive(&mut viewer, "items").await["key"], key);
        receive(&mut viewer, "requests").await;
        let (sent, input) = tokio::join!(
            request(post(
                "send",
                json!({"key":key,"text":"synthetic input","requestId":"msg-1","clientMessageId":"msg-1","delivery":"send"})
            )),
            command(
                &mut ws,
                "send",
                json!({"turn":1,"started":true,"delivery":"confirmed"})
            )
        );
        assert_eq!(input["args"]["ref"], reference);
        assert_eq!(input["args"]["text"], "synthetic input");
        assert_ne!(sent["uncertain"], true);
        send(&mut ws,json!({"type":"cli.request","ref":reference,"id":"approval-1","tool":"Write","kind":"permission","summary":"test"})).await;
        assert_eq!(
            receive(&mut viewer, "requests").await["requests"][0]["id"],
            "approval-1"
        );
        let (_, decision) = tokio::join!(
            request(post("answer", json!({"id":"approval-1","decision":"deny"}))),
            command(&mut ws, "answer", json!({"outcome":"ok"}))
        );
        assert_eq!(decision["args"]["decision"], "deny");
        send(&mut ws,json!({"type":"cli.items","ref":reference,"epoch":1,"items":[{"id":"item-1","turnId":"turn-1","kind":"assistant","text":"synthetic output","ts":now()}]})).await;
        let output = receive(&mut viewer, "items").await;
        assert_eq!(output["key"], key);
        assert_eq!(output["items"][0]["text"], "synthetic output");
        send(
            &mut ws,
            json!({"type":"cli.turn","ref":reference,"turn":1,"endedAt":now(),"reason":"end"}),
        )
        .await;
        let (stopped, stop) = tokio::join!(
            request(post("interrupt", json!({"key":key,"requestId":"stop-1"}))),
            command(&mut ws, "interrupt", json!({"outcome":"interrupted"}))
        );
        assert_eq!(stop["args"]["ref"], reference);
        assert_eq!(stopped["outcome"], "interrupted");
        let ended: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.cli_turn_end WHERE session_key=$1 AND turn=1)",
        )
        .bind(&key)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(ended);
        // Drop the connection after a second interrupt reached the peer but
        // before it replied. Only reconcileOps may request that operation again.
        let lost = json!({"key":key,"requestId":"stop-lost"});
        let (response, pending) = tokio::join!(post("interrupt", lost.clone()).send(), async {
            let op = receive(&mut ws, "cli.op").await;
            assert_eq!(op["op"], "interrupt");
            ws.close(None).await.unwrap();
            op
        });
        assert!(!response.unwrap().status().is_success());
        let (mut replacement, page) = hello(public, device).await;
        assert_eq!(page["reconcileOps"], json!([pending["opId"]]));
        send(&mut replacement, directory).await;
        receive(&mut viewer, "list.delta").await;
        assert!(
            !post("interrupt", lost.clone())
                .send()
                .await
                .unwrap()
                .status()
                .is_success()
        );
        send(&mut replacement,json!({"type":"cli.reply","opId":pending["opId"],"ok":true,"result":{"outcome":"interrupted"}})).await;
        timeout(Duration::from_secs(5), async {
            loop {
                let done: bool = sqlx::query_scalar(
                    "SELECT status='succeeded' FROM app.cli_agent_ops WHERE id=$1",
                )
                .bind(pending["opId"].as_str().unwrap())
                .fetch_one(&db.admin)
                .await
                .unwrap();
                if done {
                    break;
                }
                sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            request(post("interrupt", lost)).await["outcome"],
            "interrupted"
        );
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM app.cli_agent_ops WHERE device_id=$1 AND op IN ('start','send','answer','interrupt')").bind(&device.device_id).fetch_one(&db.admin).await.unwrap();
        assert_eq!(count, 5);
        edge.kill().await.unwrap();
        worker.kill().await.unwrap();
    }
}
#[tokio::test]
#[ignore = "requires the two local-compose binaries and isolated PostgreSQL"]
async fn cli_device_turn_stream_and_reconcile() {
    isolated(|db| scenario(db, End::CliFlow)).await
}
