//! Two independent loopback listeners. Neither test server accepts a real
//! credential. The private side allocates a fresh synthetic session per wid.
use super::*;
use axum::{
    Json, Router,
    body::Body,
    extract::{
        Path as Route, State,
        ws::{Message, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};
use tokio::{net::TcpListener, sync::mpsc};

#[derive(Default)]
pub(super) struct Records {
    sessions: BTreeMap<String, Uuid>,
    pub logins: BTreeMap<Uuid, Value>,
    todo: Option<Value>,
    message: Option<Value>,
    events: Option<mpsc::UnboundedSender<String>>,
    pub handshakes: usize,
    voice_closed: usize,
    pub unexpected: usize,
    pub saves: usize,
    pub messages: usize,
    pub closes: usize,
    pub deletes: usize,
}
impl Records {
    pub fn clean(&self) -> bool {
        self.todo.is_none()
            && self.message.is_none()
            && self.sessions.is_empty()
            && self.closes == 1
            && self.unexpected == 0
    }
}
#[derive(Clone)]
struct Server {
    primary: Uuid,
    traffic: Traffic,
    fault: &'static str,
    state: Arc<Mutex<Records>>,
    voice: Arc<tokio::sync::Notify>,
}
impl Server {
    fn hold(&self) -> bool {
        self.fault == "hold" || self.fault == "false-hold"
    }
    fn who(&self, headers: &HeaderMap) -> Uuid {
        let token = headers["cookie"]
            .to_str()
            .unwrap()
            .strip_prefix("nex=")
            .unwrap();
        self.state.lock().unwrap().sessions[token]
    }
    fn event(&self, cursor: u64) -> String {
        let snapshot = json!({"cursor":cursor,"privacyEpoch":1,"coreId":"fixture","workspaceCoreId":"isolated",
            "bootId":self.primary,"revision":1,"at":now()});
        format!("id: {cursor}\nevent: change\ndata: {snapshot}\n\n")
    }
}

async fn listen(router: Router) -> u16 {
    let tcp = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = tcp.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(tcp, router).await.unwrap() });
    port
}

pub(super) async fn exercise(
    ctx: &Context,
    action: Action,
    fault: &'static str,
) -> (Result<Value>, Arc<Mutex<Records>>) {
    let server = Server {
        primary: ctx.wid,
        traffic: ctx.traffic.unwrap_or(Traffic::Gateway),
        fault,
        state: Arc::default(),
        voice: Arc::default(),
    };
    let private = listen(
        Router::new()
            .route("/v1/probes/{op}", post(adapter))
            .with_state(server.clone()),
    )
    .await;
    let public = listen(
        Router::new()
            .route("/health", get(health))
            .route("/api/auth/status", get(read))
            .route("/api/cli-agents", get(read))
            .route("/api/todos", get(read))
            .route("/api/todos/save", post(todo))
            .route("/api/todos/action", post(todo))
            .route("/api/agents/messages", get(read))
            .route("/api/events", get(events))
            .route("/api/dictation/stream", get(dictation))
            .fallback(|State(s): State<Server>| async move {
                s.state.lock().unwrap().unexpected += 1;
                StatusCode::NOT_FOUND
            })
            .with_state(server.clone()),
    )
    .await;
    let local = if action == Action::Admission {
        Local::new(ctx, public, None).unwrap()
    } else {
        Local::fixture(ctx, public, private).unwrap()
    };
    let result = execute(&local, action).await;
    if result.is_ok() {
        timeout(Duration::from_secs(2), async {
            loop {
                let closed = {
                    let state = server.state.lock().unwrap();
                    state.voice_closed == state.handshakes
                };
                if closed {
                    break;
                }
                server.voice.notified().await;
            }
        })
        .await
        .expect("all handshakes closed without audio");
    }
    (result, server.state)
}

async fn health(State(s): State<Server>) -> Response {
    if s.fault == "redirect" {
        return (StatusCode::FOUND, [("location", "/bad")]).into_response();
    }
    Json(json!({"app":"NexBot","backend":"personal-os"})).into_response()
}
async fn adapter(
    State(s): State<Server>,
    Route(op): Route<String>,
    Json(j): Json<Value>,
) -> Response {
    let mut state = s.state.lock().unwrap();
    let id = serde_json::from_value::<Uuid>(j["wid"].clone()).unwrap();
    let primary = id == s.primary;
    let gateway = s.traffic == Traffic::Gateway;
    let hold = s.hold();
    let fault = s.fault;
    let detail = &j["details"];
    let marker = format!("cut-probe-{}", j["run"].as_str().unwrap());
    let data = match op.as_str() {
        "measure" => {
            json!({"listener_pid":42,"traffic":s.traffic,"primary_writer":if hold{Traffic::Hold}else{s.traffic},
            "public_writer":s.traffic,"node":"healthy","workspace":if gateway&&!hold{"healthy"}else{"disabled"},
            "gateway":if gateway{"healthy"}else{"disabled"},"postgres":"healthy",
            "node_tasks":0,"node_outbox":2,"node_unknown":3,"permit_live":gateway,
            "wrong_routes":0,"dual_writers":u8::from(fault=="dual")})
        }
        "login" => {
            let token = Uuid::new_v4().simple().to_string();
            state.sessions.insert(token.clone(), id);
            state.logins.insert(id, detail["directory"].clone());
            json!({"session_id":id,"token":token,"expires_ms":now()+30_000,"isolated":detail["isolated"]==true&&fault!="unsafe","observed_online":["d"]})
        }
        "finance-login" => {
            assert!(!primary);
            json!({"status":if fault=="finance"{200}else{403}})
        }
        "route" => {
            json!({"target":if fault=="route"{Traffic::Gateway}else if !primary{Traffic::Node}else if hold{Traffic::Hold}else{s.traffic},
            "session_id":id,"reads":2})
        }
        "message" => {
            assert!(primary);
            assert_eq!(detail["marker"], marker);
            state.messages += 1;
            state.message =
                Some(json!({"id":"m1","content":if fault=="history"{"stale"}else{&marker}}));
            let out = state.events.take().unwrap();
            if fault != "silent" {
                out.send(": keep-alive\n\n".into()).unwrap();
                let event = s.event(if fault == "unrelated" { 9 } else { 8 });
                out.send(event[..5].into()).unwrap();
                out.send(event[5..].into()).unwrap();
            }
            if fault == "lost" {
                return StatusCode::BAD_GATEWAY.into_response();
            }
            json!({"marker":marker,"message_id":"m1","cursor":8,"dispatched":u8::from(fault=="dispatch")})
        }
        "resources" => {
            json!({"snapshot":"d".repeat(64),"legacy_primary_handles":u8::from(fault=="open"),
            "usage":{"rss":if fault=="limit"{101}else{50}},"limits":{"rss":100}})
        }
        "close" => {
            state.closes += 1;
            state.sessions.clear();
            state.todo = None;
            state.message = None;
            if fault == "lost-close" && state.closes == 1 {
                return StatusCode::BAD_GATEWAY.into_response();
            }
            json!({"sealed":true,"remaining_rows":u8::from(fault=="dirty"),"live_sessions":0,"external_effects":0})
        }
        _ => panic!("unexpected private operation"),
    };
    Json(json!({"cut_id":j["cut_id"],"epoch":j["epoch"],"release":j["release"],"wid":id,"run":j["run"],
        "observed_ms":if fault=="stale"&&op=="measure"{now()-11_000}else{now()},"data":data})).into_response()
}

async fn read(State(s): State<Server>, headers: HeaderMap, uri: Uri) -> Response {
    let id = s.who(&headers);
    let state = s.state.lock().unwrap();
    let legacy = id != s.primary;
    if !legacy && s.fault == "hold" && uri.path() != "/api/auth/status" {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let v = match uri.path() {
        "/api/auth/status" => {
            json!({"authenticated":!(legacy && s.fault=="login"),"sessionId":id,"expiresAt":now()+30_000})
        }
        "/api/cli-agents" => json!({"devices":[{"id":"d","online":s.fault!="offline"}],
            "sessions":[{"key":if s.fault=="session"{""}else{"s1"}}]}),
        "/api/todos" => {
            json!({"items":state.todo.iter().filter(|_|!legacy && s.fault!="todo").collect::<Vec<_>>()})
        }
        "/api/agents/messages" => {
            assert!(uri.query().unwrap().starts_with("bot=cut-probe-"));
            json!({"messages":[state.message]})
        }
        _ => unreachable!(),
    };
    Json(v).into_response()
}
async fn todo(
    State(s): State<Server>,
    headers: HeaderMap,
    uri: Uri,
    Json(mut j): Json<Value>,
) -> Response {
    assert_eq!(s.who(&headers), s.primary);
    let mut state = s.state.lock().unwrap();
    if uri.path().ends_with("save") {
        assert_eq!(j["owner"], "me");
        assert_eq!(j["version"], 0);
        assert_eq!(j["id"], j["title"]);
        assert!(j["id"].as_str().unwrap().starts_with("cut-probe-"));
        state.saves += 1;
        j["version"] = json!(1);
        state.todo = Some(j.clone());
        if s.fault == "lost-save" {
            return StatusCode::BAD_GATEWAY.into_response();
        }
        Json(j).into_response()
    } else {
        assert_eq!(j["id"], state.todo.take().unwrap()["id"]);
        assert_eq!(j["version"], 1);
        assert_eq!(j["action"], "delete");
        state.deletes += 1;
        Json(json!({"deleted":true})).into_response()
    }
}
async fn events(State(s): State<Server>, headers: HeaderMap) -> Response {
    assert_eq!(s.who(&headers), s.primary);
    let (tx, rx) = mpsc::unbounded_channel();
    tx.send(s.event(7)).unwrap();
    s.state.lock().unwrap().events = Some(tx);
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|data| (Ok::<_, Infallible>(data), rx))
    });
    (
        [("content-type", "text/event-stream")],
        Body::from_stream(stream),
    )
        .into_response()
}
async fn dictation(State(s): State<Server>, headers: HeaderMap, ws: WebSocketUpgrade) -> Response {
    assert_ne!(s.who(&headers), s.primary);
    if s.fault == "voice" {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    s.state.lock().unwrap().handshakes += 1;
    ws.on_upgrade(move |mut socket| async move {
        let frame = socket.recv().await;
        let mut state = s.state.lock().unwrap();
        state.voice_closed += 1;
        s.voice.notify_one();
        if !matches!(frame, Some(Ok(Message::Close(_)))) {
            state.unexpected += 1;
        }
    })
}
