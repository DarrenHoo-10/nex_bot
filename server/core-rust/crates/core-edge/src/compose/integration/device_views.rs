//! Loopback G -> signed W -> live synthetic DCP connection.
use super::*;
use core_domain::access::{WorkspaceContext, WriteFence};
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream,
    tungstenite::{Message, client::IntoClientRequest},
};

type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

async fn next(ws: &mut Socket) -> Message {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let m = ws.next().await.expect("socket closed").unwrap();
            if m.is_text() || m.is_binary() {
                return m;
            }
            if m.is_close() {
                panic!("unexpected close: {m:?}")
            }
        }
    })
    .await
    .unwrap()
}
async fn text(ws: &mut Socket) -> Value {
    serde_json::from_str(next(ws).await.to_text().unwrap()).unwrap()
}

pub(super) async fn preview(
    db: &Database,
    ctx: &WorkspaceContext,
    f: &WriteFence,
    addr: SocketAddr,
    token: &str,
    socket: &mut Socket,
) {
    // D04 permits only one live lease per device. The earlier click was
    // delivered but its acknowledgement was lost before "pending" started.
    db.seed(&db.other,ctx,f,r#"
        INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at,result_json,result_hash)
        SELECT wid,k,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,k,'device.computer',tool_version,target_kind,target_id,
        '{"operation":"click","parameters":{"x":8,"y":12}}','{}',repeat('d',64),CASE WHEN k='screen' THEN 'unknown' ELSE 'failed' END,CASE WHEN k='screen' THEN 5 ELSE 6 END,
        CASE WHEN k='unsent' THEN '{"error":"busy"}' END,CASE WHEN k='unsent' THEN repeat('e',64) END
        FROM app.tool_calls CROSS JOIN unnest(ARRAY['screen','unsent']) k WHERE id='pending';
        INSERT INTO app.device_calls(wid,id,workspace_id,owner_user_id,bot_id,target_kind,device_id,grant_id,local_grant_id,grant_version,local_policy_version,status,delivery_count,lease_seq,lease_issued_at,lease_expires_at,deadline_at,created_at,version,result_in_tool)
        SELECT wid,'screen',workspace_id,owner_user_id,bot_id,target_kind,device_id,grant_id,local_grant_id,grant_version,local_policy_version,'unknown',delivery_count,lease_seq,5,30005,30005,5,version,result_in_tool
        FROM app.device_calls WHERE id='pending'"#).await;
    let connect = |task: &str| {
        let mut request = format!("ws://{addr}/api/computer/stream?taskId={task}")
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("authorization", format!("Bearer {token}").parse().unwrap());
        tokio_tungstenite::connect_async(request)
    };
    let (mut missing, _) = connect("absent").await.unwrap();
    assert_eq!(text(&mut missing).await["reason"], "not_found");
    let (mut view, _) = connect("device-task").await.unwrap();
    let initial = text(&mut view).await;
    assert_eq!(initial["status"], "waiting", "{initial}");
    assert_eq!(initial["devicePlatform"], "linux");
    let step = text(&mut view).await;
    assert_eq!(step["callId"], "screen");
    assert_eq!(step["text"], "点击 (8, 12)");
    assert_eq!(text(&mut view).await["status"], "failed");
    let control = text(socket).await;
    assert_eq!(control["allowedCallIds"], json!(["screen"]));
    for (id, seq) in [("unsent", 1), ("screen", 2)] {
        let picture = json!({"type":"computer.frame","streamId":control["streamId"],"callId":id,"seq":seq,"capturedAt":120,"window":{"pid":1,"windowId":2},"width":1,"height":1,"jpeg":"/9j/wAAHCAABAAE="});
        socket
            .send(Message::text(picture.to_string()))
            .await
            .unwrap();
    }
    assert_eq!(text(&mut view).await["status"], "live");
    let frame = next(&mut view).await.into_data();
    assert_eq!(&frame[..5], &[0x21, 2, 0, 0, 0]);
    view.send(Message::text(r#"{"type":"click"}"#))
        .await
        .unwrap();
    let closed = tokio::time::timeout(Duration::from_secs(3), view.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(closed,Message::Close(Some(c)) if u16::from(c.code)==1008));
    db.seed(
        &db.other,
        ctx,
        f,
        "INSERT INTO app.memory_forgotten_tasks VALUES(app.current_wid(),'device-task')",
    )
    .await;
    let (mut forgotten, _) = connect("device-task").await.unwrap();
    assert_eq!(text(&mut forgotten).await["reason"], "not_found");
}

pub(super) async fn pair(
    db: &Database,
    ctx: &WorkspaceContext,
    f: &WriteFence,
    origin: &str,
    client: &reqwest::Client,
) {
    let mut tx = db.other.write(ctx, f).await.unwrap();
    tx.lock_workflow().await.unwrap();
    let ticket = tx.pairing_code("").await.unwrap();
    tx.commit().await.unwrap();
    // Claim immediately upon delivery. The same issuance path as CLI and
    // D08 must guarantee reachability, without test-side polling or retry.
    let code = core_service::domains::devices::confirmed_pairing(&db.other, ctx, ticket, &call())
        .await
        .unwrap();
    let claim = || {
        client
            .post(format!("{origin}/api/devices/claim"))
            .json(&json!({"code":code,"name":"offline"}))
    };
    assert_eq!(
        claim()
            .header("sec-fetch-site", "cross-site")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let first = claim().send().await.unwrap();
    assert_eq!(first.status(), 200);
    let pair = first.json::<Value>().await.unwrap();
    assert!(pair["deviceId"].is_string() && pair["token"].is_string());
    assert_eq!(pair["coreId"], "core");
    assert_eq!(claim().send().await.unwrap().status(), 404);
}

pub(super) async fn upgrade(
    client: &reqwest::Client,
    origin: &str,
    token: &str,
    id: &str,
    socket: &mut Socket,
) {
    let post = |action: &str, refresh: bool| {
        client
            .post(format!("{origin}/api/devices/nexbot/{action}"))
            .bearer_auth(token)
            .json(&json!({"deviceId":id,"refresh":refresh}))
    };
    for (refresh, version) in [(false, "1.2.3"), (true, "1.2.4")] {
        let response = post("status", refresh).send().await.unwrap();
        let status = response.status();
        let info = response.json::<Value>().await.unwrap();
        assert_eq!(status, 200, "{info}");
        assert_eq!(info["nexbot"]["latestVersion"], version, "{info}");
        assert_eq!(info["nexbot"]["updateAvailable"], true);
        assert_eq!(info["nexbot"]["canRemoteUpgrade"], true);
        if refresh {
            assert_eq!(info["nexbot"]["releaseNotes"], "fake");
        }
        assert!(info["nexbot"].get("url").is_none());
    }
    let mut request = Value::Null;
    for i in 0..2 {
        let response = post("upgrade", false).send().await.unwrap();
        let status = response.status();
        let reply = response.json::<Value>().await.unwrap();
        assert_eq!(status, 200, "{reply}");
        let state = &reply["nexbot"]["upgrade"];
        if i == 0 {
            let frame = text(socket).await;
            assert_eq!(frame["type"], "nexbot.upgrade");
            assert_eq!(frame["targetVersion"], "1.2.4");
            request = frame["requestId"].clone();
            assert!(request.is_string());
        }
        assert_eq!(state["requestId"], request, "{reply}");
    }
    // The next frame must be the collector's response, never a second upgrade.
    let report = json!({"type":"nexbot.upgrade.status","requestId":request,"phase":"failed","error":"fixture"});
    socket
        .send(Message::text(report.to_string()))
        .await
        .unwrap();
}
