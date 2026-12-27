//! Real TCP listeners, independent scoped PG pools and real login/return
//! authorization. Only the two external peers run as fixture servers.
use super::*;
use axum::{
    Json, Router,
    http::HeaderMap,
    routing::{get, post},
};
use core_domain::{
    access::Session,
    domains::{
        identity::{Proof, now, sha},
        vault::VaultKey,
    },
    legacy_crypto::WorkspaceCipher,
};
use core_service::{
    compose as workspace,
    domains::identity::{EdgeEndpoint, WorkspaceAuth},
};
use core_store::{
    Store, WriteTx,
    domains::identity::Locator,
    postgres::fixture::{Database, call, isolated},
};
use core_wire::{
    domains::identity::{ENVELOPE, SIGNATURE},
    internal::{RouteEnvelope, RouteTarget, Target},
};
use serde_json::{Value, json};

struct Folder(PathBuf);
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
impl Folder {
    fn new() -> Self {
        let dir = Self(std::env::temp_dir().join(format!("nex-compose-{}", Uuid::new_v4())));
        std::fs::create_dir(&dir.0).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir.0, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        dir
    }
    fn key(&self, name: &str) -> PathBuf {
        let p = self.0.join(name);
        std::fs::write(&p, core_domain::domains::identity::random::<32>().unwrap()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        p
    }
}
async fn socket() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    (listener, addr)
}
fn change_request(
    client: &reqwest::Client,
    w: SocketAddr,
    wid: Uuid,
    key: &Key,
    body: &str,
) -> reqwest::RequestBuilder {
    use core_domain::domains::identity::{envelope, hash};
    let path = "/internal/compose/identity";

    let proof = envelope(
        RouteTarget {
            wid,
            target: Target::Workspace,
        },
        1,
        Uuid::new_v4(),
        None,
        format!("POST {path}"),
        &format!("{path}#{}", hash(body)),
    )
    .unwrap();
    let (env, sig) = key.sign(&proof).unwrap().encode();
    client
        .post(format!("http://{w}{path}"))
        .header(ENVELOPE, env)
        .header(SIGNATURE, sig)
        .body(body.to_owned())
}
async fn verify_identity_delivery(
    client: &reqwest::Client,
    w: SocketAddr,
    wid: Uuid,
    key: &Key,
) -> String {
    let post = |body: &str| change_request(client, w, wid, key, body);
    let id = Uuid::new_v4().to_string();
    let change = |kind: &str, reference: &str| {
        json!({"type":"change","kind":kind,"id":id,"reference":reference}).to_string()
    };
    let body = change("rotated", "synthetic:1");
    let first = post(&body);
    let replay = first.try_clone().unwrap();
    let tampered = first
        .try_clone()
        .unwrap()
        .body(change("revoked", "synthetic"));
    // The private endpoint rejects invalid proofs without signalling a
    // browser session expiry. The original valid delivery must still work.
    assert_eq!(tampered.send().await.unwrap().status(), 503);
    let invalid = post(&body).body(vec![0xff]).send().await.unwrap();
    assert_eq!(invalid.status(), 503);
    assert!(invalid.headers().contains_key("x-request-id"));
    assert_eq!(invalid.headers()["x-content-type-options"], "nosniff");
    let unsupported = post(&change("deleted", "synthetic")).send().await.unwrap();
    assert_eq!(unsupported.status(), 503);
    assert!(unsupported.text().await.unwrap().contains("D02"));
    assert_eq!(first.send().await.unwrap().status(), 200);
    assert_eq!(replay.send().await.unwrap().status(), 503);
    // Lost response. A fresh proof for the same delivery recovers its receipt.
    let retry = post(&body)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(retry.json::<Value>().await.unwrap()["receipt"], id);
    let mismatch = post(&change("revoked", "synthetic")).send().await.unwrap();
    assert_eq!(mismatch.status(), 400);
    assert_eq!(
        post(&change("deleted", "synthetic"))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    body
}

// TCP chunks can split an SSE event or contain multiple events. In-memory
// login notifications can also arrive between two persistent revisions.
async fn change_cursor(stream: &mut reqwest::Response, pending: &mut Vec<u8>) -> i64 {
    loop {
        if let Some(end) = pending.windows(2).position(|s| s == b"\n\n") {
            let bytes = pending.drain(..end + 2).collect::<Vec<_>>();
            let mut lines = std::str::from_utf8(&bytes).unwrap().lines();
            let cursor: i64 = lines
                .next()
                .unwrap()
                .strip_prefix("id: ")
                .unwrap()
                .parse()
                .unwrap();
            assert_eq!(lines.next(), Some("event: change"));
            let data = lines.next().unwrap().strip_prefix("data: ").unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(data).unwrap()["cursor"],
                cursor
            );
            return cursor;
        }
        pending.extend_from_slice(&stream.chunk().await.unwrap().expect("SSE ended early"));
        assert!(pending.len() < 131072);
    }
}

mod collector;
mod compare;
mod standalone;
enum End {
    Collector,
    Occupied,
    Processes(compare::Peer),
    Compare(compare::Peer),
    Logout,
    Drain,
    RevokeLease,
    Rotate,
}

async fn scenario(db: Database, end: End) {
    let (public, addr) = socket().await;
    let (internal, callback) = socket().await;
    let (workspace, w) = socket().await;
    let (legacy, n) = socket().await;
    let (provider, p) = socket().await;
    let origin = format!("http://{addr}");
    let primary = sqlx::query_scalar("SELECT wid FROM control.workspace WHERE legacy_key='two'")
        .fetch_one(&db.admin)
        .await
        .unwrap();
    let old = Uuid::new_v4();
    sqlx::query("INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id) VALUES($1,'old','old','core')").bind(old).execute(&db.admin).await.unwrap();
    let dir = Folder::new();
    let cfg = Settings {
        wid: db.wid,
        cut_id: db.cut,
        cut_epoch: 1,
        core_id: "core".into(),
        primary,
        workspace_epoch: 1,
        legacy: [old].into(),
        workspace: w,
        node: n,
        #[cfg(unix)]
        workspace_socket: None,
        #[cfg(unix)]
        node_socket: None,
        issuer: p,
        origin: origin.clone(),
        ui: None,
        protection: dir.0.clone(),
        g_to_w: dir.key("gw"),
        w_to_g: dir.key("wg"),
        g_to_n: dir.key("gn"),
        bridge: dir.key("bridge"),
        index: dir.key("index"),
        root: dir.key("root"),
    };
    let control_key = Key::load(&cfg.bridge).unwrap();
    let user = || json!({"userId":"one","displayName":"Local","isInternal":false});
    let issuer = Router::new()
        .route(
            "/v1/nexbot/login",
            post(move |Json(v): Json<Value>| async move {
                assert_eq!(v["email"], "owner@example.org");
                let cookie = format!(
                    "nexbot_session=nexbot_{}; HttpOnly; Max-Age=600000",
                    "a".repeat(64)
                );
                (
                    [("set-cookie", cookie)],
                    Json(json!({"user":user(),"csrfToken":"local-csrf"})),
                )
            }),
        )
        .route(
            "/v1/nexbot/session",
            get(move || async move { Json(json!({"user":user()})) }),
        )
        .route("/v1/nexbot/logout", post(|| async { Json(json!({})) }));
    let legacy_key = Key::load(&cfg.g_to_n).unwrap();
    let speech_key = legacy_key.clone();
    let node = Router::new()
        .route(
            "/api/todos",
            get(move |h: HeaderMap| async move {
                let proof = Proof::decode(
                    h[ENVELOPE].to_str().unwrap(),
                    h[SIGNATURE].to_str().unwrap(),
                )
                .unwrap();
                let env: RouteEnvelope = serde_json::from_slice(proof.signed().raw).unwrap();
                legacy_key
                    .verify(
                        proof.signed(),
                        &env,
                        RouteTarget {
                            target: Target::Legacy,
                            wid: old,
                        },
                        1,
                        "/api/todos",
                    )
                    .unwrap();
                assert_eq!(env.route, "GET /api/todos");
                Json(json!({"legacy":true}))
            }),
        )
        .route(
            "/api/dictation/stream",
            get(
                move |h: HeaderMap, upgrade: axum::extract::WebSocketUpgrade| async move {
                    let proof = Proof::decode(
                        h[ENVELOPE].to_str().unwrap(),
                        h[SIGNATURE].to_str().unwrap(),
                    )
                    .unwrap();
                    let env: RouteEnvelope = serde_json::from_slice(proof.signed().raw).unwrap();
                    speech_key
                        .verify(
                            proof.signed(),
                            &env,
                            RouteTarget {
                                target: Target::Legacy,
                                wid: old,
                            },
                            1,
                            "/api/dictation/stream",
                        )
                        .unwrap();
                    assert_eq!(env.route, "GET /api/dictation/stream");
                    assert_eq!(env.session_id.as_deref(), Some("old"));
                    assert_eq!(env.session_version, Some(1));
                    assert!(!h.contains_key("cookie"));
                    assert!(h.get("authorization").is_some());
                    upgrade.on_upgrade(|mut socket| async move {
                        if let Some(Ok(frame)) = socket.recv().await {
                            socket.send(frame).await.unwrap();
                        }
                    })
                },
            ),
        );
    let upstream = tokio::spawn(async move { axum::serve(provider, issuer).await.unwrap() });
    let old_server = tokio::spawn(async move { axum::serve(legacy, node).await.unwrap() });
    let gstore = db.edge_store().await;
    let ctx = identity::job_context(db.wid, 1, &call()).await.unwrap();
    let f = ctx.claim(&gstore, &call()).await.unwrap();
    let base = format!("http://{p}");
    db.seed(&gstore,&ctx,&f,&format!("
        INSERT INTO control.users VALUES('{0}','local-owner','owner','active',1,1,NULL,'owner@example.org');
        INSERT INTO control.workspaces VALUES('{0}','personal','core',1,'local-owner','local','active',1,1);
        INSERT INTO control.memberships VALUES('{0}','personal','local-owner','active',1,1);
        INSERT INTO control.external_identities VALUES('{0}','ext','local-owner','native-v1','{base}','one','active',1,NULL);
        INSERT INTO control.identity_provider VALUES('{0}',1,'nex-user','{base}','Local','ext',TRUE,1);
        INSERT INTO control.identity VALUES('{0}','{base}','old','{old}',clock_timestamp(),NULL,1);",db.wid)).await;
    let mut tx = gstore.write(&ctx, &f).await.unwrap();
    tx.record_legacy(
        &Locator {
            wid: old,
            issuer: base,
            subject: "old".into(),
            session: Session {
                id: "old".into(),
                version: 1,
            },
        },
        &sha(b"old-token"),
        now() + 60000,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let (wctx, _) = core_store::test_support::workspace(primary, 1);
    let wf = wctx.claim(&db.other, &call()).await.unwrap();
    db.seed(
        &db.other,
        &wctx,
        &wf,
        "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
         INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
         INSERT INTO app.memberships VALUES(app.current_wid(),'personal','local-owner','active')",
    )
    .await;
    if let End::Compare(peer) | End::Processes(peer) = &end {
        peer.seed(&db, &wctx, &wf).await;
    }
    if matches!(end, End::Occupied) {
        db.seed(
            &gstore,
            &ctx,
            &f,
            "INSERT INTO control.identity_effect(wid,id,kind,ref,state,updated_at)
             VALUES(app.current_wid(),'event','rotated','synthetic:1','ready',1)",
        )
        .await;
        db.seed(&db.other, &wctx, &wf,
            "INSERT INTO app.outbox(wid,effect_key,kind,payload_ref,state,due_at,claim_epoch,attempt_id,claim_until,attempts)
             VALUES(app.current_wid(),'probe','fixture','local','sending',now(),1,gen_random_uuid(),now(),1)").await;
        standalone::Programs::new(&db, &dir, &cfg, addr, callback)
            .await
            .blocked(&db, public, internal, workspace)
            .await;
        old_server.abort();
        upstream.abort();
        return;
    }
    // Imported devices already have an issued credential and G index.
    // New pairing is kept unavailable until the versioned publisher is wired.
    let owner = core_domain::domains::devices::Owner {
        workspace: "personal".into(),
        user: "local-owner".into(),
        core: "personal".into(),
        public_core: "core".into(),
        host: None,
        nex_user: None,
    };
    let mut tx = db.other.write(&wctx, &wf).await.unwrap();
    let device = tx
        .pair_device(&owner, "synthetic", None, "linux", None, &[])
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut tx = gstore.write(&ctx, &f).await.unwrap();
    tx.register_resource(
        "device",
        &core_domain::legacy_digest::hash(&device.token),
        &core_store::domains::identity::Resource {
            destination: RouteTarget {
                wid: primary,
                target: Target::Workspace,
            },
            version: 1,
            principal: device.device_id.clone(),
        },
        now() + 60000,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let mut tx = gstore.write(&ctx, &f).await.unwrap();
    tx.register_resource(
        "ext",
        &core_domain::legacy_digest::hash("fixture-ext"),
        &core_store::domains::identity::Resource {
            destination: RouteTarget {
                wid: primary,
                target: Target::Workspace,
            },
            version: 1,
            principal: "external".into(),
        },
        now() + 60000,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    if let End::Processes(peer) = &end {
        let programs = standalone::Programs::new(&db, &dir, &cfg, addr, callback).await;
        drop((public, internal, workspace));
        programs.compare(peer, addr, callback, &cfg, &db).await;
        old_server.abort();
        upstream.abort();
        return;
    }
    let root = core_domain::domains::identity::random::<32>().unwrap();
    let collector = if matches!(end, End::Collector) {
        Some(collector::Probe::start().await)
    } else {
        None
    };
    let wcfg = workspace::Settings {
        protection: ProtectionLog::open_workspace(&dir.0, db.cut, primary).unwrap(),
        auth: WorkspaceAuth {
            store: db.other.clone(),
            wid: primary,
            epoch: 1,
            incoming: Key::load(&cfg.g_to_w).unwrap(),
            outgoing: Key::load(&cfg.w_to_g).unwrap(),
            endpoint: EdgeEndpoint::Loopback(callback),
        },
        bridge: Key::load(&cfg.bridge).unwrap(),
        public_core: "core".into(),
        workspace_core: "personal".into(),
        origin: origin.clone(),
        cipher: WorkspaceCipher::from_root(&root, None).unwrap(),
        files_key: WorkspaceCipher::from_root(&root, None).unwrap(),
        apple: None,
        collector: collector.as_ref().map(collector::Probe::client),
        vault: VaultKey::from_root(&root, None).unwrap(),
    };
    let shutdown = CancellationToken::new();
    let worker = workspace::assemble(db.other.clone(), wcfg, shutdown.child_token())
        .await
        .unwrap();
    let edge = assemble(gstore.clone(), cfg, shutdown.child_token())
        .await
        .unwrap();
    let speech_pool = edge
        .public
        .service::<crate::domains::dictation::Gate>()
        .unwrap()
        .permits
        .clone();
    let wtask = tokio::spawn(worker.serve(workspace));
    let gtask = tokio::spawn(edge.serve(public, internal));
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap();
    let get = |path: &str| client.get(format!("{origin}{path}"));
    assert_eq!(get("/health").send().await.unwrap().status(), 200);
    let rotation = verify_identity_delivery(&client, w, primary, &control_key).await;
    assert_eq!(get("/api/todos").send().await.unwrap().status(), 401);
    assert_eq!(get("/api/auth/status").send().await.unwrap().status(), 200);
    assert_eq!(
        get("/api/todos")
            .bearer_auth("old-token")
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()["legacy"],
        true
    );
    assert_eq!(
        client
            .get(format!("http://{w}/api/todos"))
            .bearer_auth("old-token")
            .send()
            .await
            .unwrap()
            .status(),
        // W cannot classify a direct, unsigned bearer as a revoked session.
        503
    );
    let old_d05 = get("/api/dictation/stream")
        .bearer_auth("old-token")
        .send()
        .await
        .unwrap();
    assert_eq!(old_d05.status(), 400);
    let legacy_socket = || {
        let mut request = format!("ws://{addr}/api/dictation/stream")
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("authorization", "Bearer old-token".parse().unwrap());
        request
            .headers_mut()
            .insert("cookie", "nex-bootstrap=ignored".parse().unwrap());
        request
    };
    let mut rejected = legacy_socket();
    rejected
        .headers_mut()
        .insert("origin", "https://other.example".parse().unwrap());
    assert!(matches!(tokio_tungstenite::connect_async(rejected).await,
        Err(tokio_tungstenite::tungstenite::Error::Http(r)) if r.status() == 403));
    assert_eq!(
        get("/api/dictation/stream").send().await.unwrap().status(),
        401
    );
    let ext = get("/api/ext/v1/tasks/task1")
        .bearer_auth("fixture-ext")
        .send()
        .await
        .unwrap();
    assert_eq!(ext.status(), 503);
    assert!(ext.text().await.unwrap().contains("D22"));
    assert_eq!(
        get("/api/cli-agents/stream").send().await.unwrap().status(),
        401
    );
    let post = |path: &str| client.post(format!("{origin}{path}"));
    let mut challenge = post("/api/auth/start")
        .json(&json!({"account":"owner@example.org"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    challenge["password"] = json!("temporary");
    let login = post("/api/auth/respond")
        .json(&challenge)
        .send()
        .await
        .unwrap();
    assert_eq!(login.status(), 200);
    let login = login.json::<Value>().await.unwrap();
    let token = login["token"].as_str().unwrap();
    // Leave exactly one global slot for N. The W handshake must see it
    // as occupied, then succeed as soon as a different slot is released.
    let mut occupied = Vec::new();
    if matches!(end, End::Logout) {
        for _ in 1..core_domain::domains::dictation::GLOBAL_LIMIT {
            let ticket = speech_pool
                .acquire(Uuid::new_v4(), "other", Uuid::new_v4(), 2)
                .unwrap();
            ticket.activate().unwrap();
            occupied.push(ticket);
        }
    }
    let (mut legacy_stream, response) = tokio_tungstenite::connect_async(legacy_socket())
        .await
        .unwrap();
    assert_eq!(response.status(), 101);
    if matches!(end, End::Logout) {
        let primary_socket = || {
            let mut request = format!("ws://{addr}/api/dictation/stream")
                .into_client_request()
                .unwrap();
            request
                .headers_mut()
                .insert("authorization", format!("Bearer {token}").parse().unwrap());
            tokio_tungstenite::connect_async(request)
        };
        assert!(
            matches!(primary_socket().await, Err(tokio_tungstenite::tungstenite::Error::Http(r)) if r.status()==429)
        );
        drop(occupied.pop().unwrap());
        let (main, response) = primary_socket().await.unwrap();
        assert_eq!(response.status(), 101);
        drop(main);
        drop(occupied);
    }
    let frame = Message::Binary(vec![1, 2, 3, 4].into());
    legacy_stream.send(frame.clone()).await.unwrap();
    let echo = tokio::time::timeout(Duration::from_secs(5), legacy_stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(echo, frame);
    drop(legacy_stream);
    if let End::Compare(peer) = &end {
        compare::replay(&client, &peer.origin, &origin, token).await;
    }
    for request in [
        post("/api/client/push/register"),
        post("/api/connectors/save"),
        client.patch(format!("{origin}/api/secrets/fixture")),
    ] {
        let response = request
            .bearer_auth(token)
            .header("sec-fetch-site", "cross-site")
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 403, "{}", response.url());
    }
    assert_eq!(
        post("/api/client/push/register")
            .bearer_auth(token)
            .body("{}")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let registration = post("/api/client/push/register")
        .bearer_auth(token)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    if std::env::var_os("NEXBOT_APNS_TOPIC").is_some() {
        assert_eq!(registration.status(), 503);
        assert!(registration.text().await.unwrap().contains("D03"));
    } else {
        assert_eq!(registration.status(), 200);
        assert_eq!(
            registration.json::<Value>().await.unwrap(),
            json!({"enabled":false})
        );
    }
    for path in ["/api/client/push/register", "/api/client/push/unregister"] {
        let browser = post(path)
            .header("cookie", format!("nex={token}"))
            .header("native-bearer", "true")
            .header("x-nex-native-bearer", "1")
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(browser.status(), 403);
        assert_eq!(
            browser.json::<Value>().await.unwrap()["error"],
            "仅限本人登录的客户端"
        );
    }
    let sid: String = sqlx::query_scalar(
        "SELECT id FROM control.user_sessions WHERE wid=$1 AND revoked_at IS NULL",
    )
    .bind(db.wid)
    .fetch_one(&db.admin)
    .await
    .unwrap();
    if matches!(end, End::Logout) {
        let list = || get("/api/secrets").bearer_auth(token).send();
        assert_eq!(list().await.unwrap().status(), 200);
        db.seed(&db.other, &wctx, &wf, &format!(
            "INSERT INTO app.stock_finance_bindings(wid,instance_id,issuer,subject,grant_id,lease,expires_at,connector_id)
            VALUES(app.current_wid(),'fixture','local','fixture','g','fixture',4102444800000,'local');
            INSERT INTO app.stock_finance_sessions(wid,session_id,instance_id,grant_id,lease)
            VALUES(app.current_wid(),'{sid}','fixture','g','fixture')"
        )).await;
        assert_eq!(list().await.unwrap().status(), 403);
        for path in ["/api/agents/skills", "/api/cli-agents/dispatch-defaults"] {
            assert_eq!(
                get(path).bearer_auth(token).send().await.unwrap().status(),
                403,
                "{path}"
            );
        }
        assert_eq!(
            post("/api/bots/model")
                .bearer_auth(token)
                .json(&json!({"id":"other"}))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        db.seed(
            &db.other,
            &wctx,
            &wf,
            "DELETE FROM app.stock_finance_sessions WHERE instance_id='fixture';
            DELETE FROM app.stock_finance_bindings WHERE instance_id='fixture'",
        )
        .await;
        assert_eq!(list().await.unwrap().status(), 200);
    }
    let file = Uuid::new_v4();
    db.seed(&db.other,&wctx,&wf,&format!("INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'b','local-owner','active');
        INSERT INTO app.chat_attachments(wid,id,name,mime,size,session_id,bot_id,created_at) VALUES(app.current_wid(),'{file}','fixture.txt','text/plain',4,'{sid}','b',1);
        INSERT INTO app.attachment_objects VALUES(app.current_wid(),'{file}','objects/test',repeat('a',64))")).await;
    for path in [
        "/api/preview/raw?botId=b&path=test".to_owned(),
        format!("/api/attachments/{file}"),
    ] {
        let r = get(&path).bearer_auth(token).send().await.unwrap();
        assert_eq!(r.status(), 503, "{path}: {}", r.text().await.unwrap());
        assert!(r.text().await.unwrap().contains("D14"));
    }
    let upload = post("/api/attachments")
        .bearer_auth(token)
        .json(&json!({"botId":"b","name":"one.txt","data":"YQ=="}))
        .send()
        .await
        .unwrap();
    assert_eq!(upload.status(), 503);
    assert!(upload.text().await.unwrap().contains("D25"));
    let list = get("/api/todos").bearer_auth(token).send().await.unwrap();
    assert_eq!(list.status(), 200);
    assert_eq!(list.json::<Value>().await.unwrap(), json!({"items":[]}));
    let state = get("/api/state?view=summary")
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(state.status(), 503);
    assert!(state.text().await.unwrap().contains("D03"));
    let denied = post("/api/todos/save")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 401);
    for (path, domain) in [
        ("/api/client/update", "D01"),
        ("/api/cli-agents/stream", "D25"),
        ("/api/cli-agents", "D25"),
        ("/api/cli-agents/dirs", "D24"),
        ("/api/memory/items", "D27"),
        ("/api/memory/library/book", "D26"),
        ("/api/bots/collaborations", "D23"),
        ("/api/feishu/accounts", "D19"),
        ("/api/finance/channel", "D21"),
        ("/api/jobs/visual", "D12"),
    ] {
        let missing = get(path).bearer_auth(token).send().await.unwrap();
        assert_eq!(missing.status(), 503, "{path}");
        assert!(missing.text().await.unwrap().contains(domain), "{path}");
    }
    let clients = get("/api/clients").bearer_auth(token).send().await.unwrap();
    assert_eq!(clients.status(), 503);
    assert_eq!(
        clients.json::<Value>().await.unwrap()["code"],
        "domain_unavailable"
    );
    assert_eq!(
        get("/api/routines/occurrence")
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        get("/api/jobs/detail")
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    let supervision = get("/api/cli-agents/supervision")
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(supervision.status(), 200);
    let prefs = supervision.json::<Value>().await.unwrap();
    assert_eq!(prefs["defaults"]["transientRetry"], true);
    assert!(prefs["actions"].is_array());
    for (method, path) in [
        ("PUT", "/api/cli-agents/supervision"),
        ("POST", "/api/cli-agents/hide"),
        ("POST", "/api/cli-agents/teams/run1/pause"),
        ("POST", "/api/cli-agents/teams/run1/resume"),
        ("POST", "/api/cli-agents/teams/run1/cancel"),
        ("POST", "/api/cli-agents/teams/run1/workers/worker1/stop"),
        ("POST", "/api/cli-agents/teams/run1/workers/worker1/retry"),
    ] {
        let req = || {
            client
                .request(method.parse().unwrap(), format!("{origin}{path}"))
                .json(&json!({}))
        };
        assert_eq!(req().send().await.unwrap().status(), 401);
        assert_eq!(
            req()
                .bearer_auth(token)
                .header("sec-fetch-site", "cross-site")
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        let response = req().bearer_auth(token).send().await.unwrap();
        if path == "/api/cli-agents/supervision" {
            // A missing settings object reaches D25 validation after auth and CSRF.
            assert_eq!(response.status(), 400);
            assert!(response.json::<Value>().await.unwrap()["error"].is_string());
        } else {
            assert_eq!(response.status(), 503, "{method} {path}");
            assert!(response.text().await.unwrap().contains("D25"));
        }
    }
    for path in ["/api/node", "/api/node/reconcile"] {
        let response = post(path)
            .bearer_auth(token)
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 403);
        assert_eq!(
            response.json::<Value>().await.unwrap()["error"],
            "此账号没有配置后端设备能力的权限"
        );
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM app.outbox WHERE wid=$1 AND kind='device.node'"
        )
        .bind(primary)
        .fetch_one(&db.admin)
        .await
        .unwrap(),
        0
    );
    for (path, domain) in [
        ("/api/cancel", "D08"),
        ("/api/cli-agents/attach", "D25"),
        ("/api/cli-agents/images", "D25"),
        ("/api/feishu/stickers/import", "D19"),
        ("/api/feishu/stickers/create", "D19"),
        ("/api/resume", "D08"),
        ("/api/wecom/save", "D20"),
        ("/api/bots/lifecycle/preview", "D06"),
        ("/api/approvals", "D09"),
        ("/api/todos/save", "D10"),
        ("/api/secret-requests/fixture/submit", "D16"),
        ("/api/secret-requests/fixture/dismiss", "D16"),
        ("/api/jobs/input", "D12"),
        ("/api/connectors/test", "D17"),
        ("/api/routines/run", "D11"),
        ("/api/groups/send", "D13"),
        ("/api/connections/save", "D15"),
    ] {
        let missing = post(path)
            .bearer_auth(token)
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), 503, "{path}");
        assert!(missing.text().await.unwrap().contains(domain), "{path}");
    }
    assert_eq!(
        get("/api/agents/skills")
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let history = get("/api/cli-agents/auto-approval/history")
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(history.status(), 200);
    assert_eq!(history.json::<Value>().await.unwrap(), json!([]));
    let limits = post("/api/models/limits")
        .bearer_auth(token)
        .json(&json!({"provider":"openai", "endpoint":format!("http://{p}"),"model":"local"}))
        .send()
        .await
        .unwrap();
    assert_eq!(limits.status(), 200);
    assert!(limits.json::<Value>().await.unwrap()["automatic"].is_object());
    let mut stream = get("/api/events")
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let mut pending = Vec::new();
    let before = change_cursor(&mut stream, &mut pending).await;
    let mutation = post("/api/todos/daily-panel")
        .bearer_auth(token)
        .json(&json!({"action":"disable"}))
        .send()
        .await
        .unwrap();
    assert_eq!(mutation.status(), 200);
    loop {
        let cursor = change_cursor(&mut stream, &mut pending).await;
        assert!(cursor >= before);
        if cursor > before {
            break;
        }
    }
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};
    let mut request = format!("ws://{addr}/dcp/v1/connect")
        .into_client_request()
        .unwrap();
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {}", device.token).parse().unwrap(),
    );
    let (mut socket, _) = tokio_tungstenite::connect_async(request.clone())
        .await
        .unwrap();
    let hello = json!({
        "type":"hello", "policyVersion":1, "platform":"linux",
        "identity":{"supported":["device.info"]}
    });
    socket.send(Message::text(hello.to_string())).await.unwrap();
    let frame = tokio::time::timeout(Duration::from_secs(5), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let bound: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
    assert_eq!(bound["type"], "bound");
    assert_eq!(bound["deviceId"], device.device_id);
    if let Some(probe) = collector.as_ref() {
        probe.check(&mut socket, &db, primary, &device.token).await;
    } else {
        let result = collector::request(&mut socket).await;
        assert_eq!(result["error"], "not_configured");
        assert_eq!(collector::counts(&db, primary).await, (0, 0, 0, 0));
    }
    if matches!(end, End::Logout) {
        let id = &device.device_id;
        db.seed(&db.other,&wctx,&wf,&format!(
            "INSERT INTO app.device_local_grants VALUES(app.current_wid(),'{id}','local','personal','local-owner',1,'{{}}','active',1);
             INSERT INTO app.device_grants VALUES(app.current_wid(),'test-grant','personal','local-owner','b','{id}','local',1,'{{}}','active',1,1000,1);
             INSERT INTO app.device_calls(wid,id,workspace_id,owner_user_id,bot_id,target_kind,device_id,grant_id,local_grant_id,grant_version,local_policy_version,status,delivery_count,lease_seq,lease_issued_at,lease_expires_at,deadline_at,created_at,version,result_in_tool)
             VALUES(app.current_wid(),'pending','personal','local-owner','b','device','{id}','test-grant','local',1,1,'running',1,1,1,100,1000,1,1,false)"
        )).await;
        socket.close(None).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let detached: bool = sqlx::query_scalar(
                    "SELECT connection IS NULL FROM app.devices WHERE wid=$1 AND id=$2",
                )
                .bind(primary)
                .bind(id)
                .fetch_one(&db.admin)
                .await
                .unwrap();
                if detached {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("task adapter failure retained a disconnected socket");
        for (path, input) in [
            ("/api/devices/clean-offline", json!({})),
            ("/api/devices/revoke", json!({"id":id})),
            ("/api/devices/delete", json!({"deviceId":id})),
        ] {
            let response = post(path)
                .bearer_auth(token)
                .json(&input)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 503, "{path}");
            assert_eq!(
                response.json::<Value>().await.unwrap()["code"],
                "domain_unavailable",
                "{path}"
            );
        }
        let Err(tokio_tungstenite::tungstenite::Error::Http(response)) =
            tokio_tungstenite::connect_async(request).await
        else {
            panic!("unsettled device should fail before upgrade")
        };
        assert_eq!(response.status(), 503);
        let body: Value = serde_json::from_slice(response.body().as_deref().unwrap()).unwrap();
        assert_eq!(body["code"], "domain_unavailable");
        let intact:bool = sqlx::query_scalar("SELECT d.status='bound' AND d.connection IS NULL AND c.status='running'
            FROM app.devices d JOIN app.device_calls c ON d.wid=c.wid AND d.id=c.device_id WHERE d.wid=$1 AND d.id=$2 AND c.id='pending'")
            .bind(primary).bind(id).fetch_one(&db.admin).await.unwrap();
        assert!(intact);
    }
    match end {
        End::Collector => {}
        End::Occupied | End::Processes(_) => unreachable!(),
        End::Rotate => {
            // Simulate losing the wake after the receipt was committed. Only
            // the repeated control message should prompt an immediate recheck.
            db.seed(
                &gstore,
                &ctx,
                &f,
                "UPDATE control.user_sessions SET version=version+1 WHERE revoked_at IS NULL",
            )
            .await;
            let receipt = change_request(&client, w, primary, &control_key, &rotation)
                .send()
                .await
                .unwrap();
            assert_eq!(receipt.status(), 200);
            tokio::time::timeout(Duration::from_secs(3), async {
                while stream.chunk().await.unwrap().is_some() {}
            })
            .await
            .expect("rotated session stayed live until heartbeat");
        }
        End::Drain => {
            shutdown.cancel();
            tokio::time::timeout(Duration::from_secs(5), async {
                while stream.chunk().await.unwrap().is_some() {}
            })
            .await
            .expect("active SSE did not drain");
        }
        End::RevokeLease => {
            // Both stores in this fixture share the same controller token.
            db.other.revoke();
            for task in [wtask, gtask] {
                let error = tokio::time::timeout(Duration::from_secs(14), task)
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap_err();
                assert_eq!(error.to_string(), "workspace lease lost");
            }
            old_server.abort();
            upstream.abort();
            return;
        }
        End::Logout | End::Compare(_) => {
            // No W stream owns these tickets. Only a G-side post-commit
            // revocation can release them, independent of delivery retries.
            let active = speech_pool
                .acquire(db.wid, &sid, Uuid::new_v4(), 2)
                .unwrap();
            active.activate().unwrap();
            let other = speech_pool
                .acquire(db.wid, "unrelated", Uuid::new_v4(), 2)
                .unwrap();
            other.activate().unwrap();
            let logout = post("/api/auth/logout")
                .bearer_auth(token)
                .json(&json!({}))
                .send()
                .await
                .unwrap();
            assert_eq!(logout.status(), 200);
            tokio::time::timeout(Duration::from_secs(1), active.cancelled.cancelled())
                .await
                .unwrap();
            assert!(!other.cancelled.is_cancelled());
            let _replacement = speech_pool
                .acquire(db.wid, "replacement", Uuid::new_v4(), 2)
                .unwrap();
            assert_eq!(
                get("/api/todos")
                    .bearer_auth(token)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                401
            );
        }
    }
    drop(stream);
    shutdown.cancel();
    for task in [gtask, wtask] {
        tokio::time::timeout(Duration::from_secs(14), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
    old_server.abort();
    upstream.abort();
}

#[tokio::test]
async fn real_listeners_and_signed_workspace_round_trip() {
    isolated(|db| scenario(db, End::Logout)).await
}
#[tokio::test]
async fn active_sse_drains_on_shutdown() {
    isolated(|db| scenario(db, End::Drain)).await
}
#[tokio::test]
async fn lease_revocation_stops_live_workspace() {
    isolated(|db| scenario(db, End::RevokeLease)).await
}
#[tokio::test]
async fn repeated_rotation_wakes_live_session() {
    isolated(|db| scenario(db, End::Rotate)).await
}
