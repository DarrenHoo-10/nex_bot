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
mod device_views;
mod standalone;
enum End {
    Collector,
    Occupied,
    Flows,
    ToolFlow,
    CliFlow,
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
        _retired_handoff: None,
        wecom_inventory: None,
        wecom_inventory_sha256: None,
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
        .route("/nexbot/releases/manifest.json",axum::routing::get(||async{
            Json(json!({"version":1,"tag":"fixture","platforms":{"linux-x64":{"version":"1.2.4","file":"fixture.bin","key":"nexbot/releases/fixture/fixture.bin","size":7,"sha256":"a".repeat(64),"notes":"fake"}}}))
        }))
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
        // A failed bind must not repair a journal belonging to the live writer.
        let logs = [
            ProtectionLog::path(&dir.0, db.cut, None),
            ProtectionLog::path(&dir.0, db.cut, Some(primary)),
        ];
        // Programs::blocked creates both partial frames with create_new and checks
        // them after each failed start. Verify them again when both children exit.
        standalone::Programs::new(&db, &dir, &cfg, addr, callback)
            .await
            .blocked(&db, public, internal, workspace)
            .await;
        for path in &logs {
            assert_eq!(std::fs::read(path).unwrap(), [1, 2, 3]);
        }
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
    db.seed(&db.other, &wctx,&wf,&format!("INSERT INTO app.bots(wid,id,name,owner_user_id,status) VALUES(app.current_wid(),'external','External fixture','local-owner','active');
        INSERT INTO app.inbox(wid,bot_id,owner_id,workspace_id) VALUES(app.current_wid(),'external','local-owner','personal');
        INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,created_at,updated_at) VALUES(app.current_wid(),'external','grok','{}',1,1)",
        core_domain::legacy_digest::hash("nbext_fixture"))).await;
    let mut tx = gstore.write(&ctx, &f).await.unwrap();
    tx.register_resource(
        "ext",
        &core_domain::legacy_digest::hash("nbext_fixture"),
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
    if matches!(end, End::CliFlow) {
        drop((public, internal, workspace));
        standalone::Programs::new(&db, &dir, &cfg, addr, callback)
            .await
            .cli_flow(addr, callback, w, &db, &device)
            .await;
        old_server.abort();
        upstream.abort();
        return;
    }
    if matches!(end, End::Flows | End::ToolFlow) {
        let key = std::fs::read(dir.key("workspace")).unwrap();
        let cipher = WorkspaceCipher::from_root(&key, None).unwrap();
        let encrypted = cipher.encrypt(&Uuid::new_v4().to_string()).unwrap();
        db.seed(&db.other,&wctx,&wf,&format!("INSERT INTO app.secrets(wid,id,ciphertext) VALUES(app.current_wid(),'fixture-model','{encrypted}');
            INSERT INTO app.model_connections(wid,id,workspace_id,owner_user_id,display_name,provider_id,endpoint,default_model,credential_ref,status,is_default,created_at)
            VALUES(app.current_wid(),'fixture','personal','local-owner','Model test','openai','https://model.example.invalid/v1','mock','fixture-model','active',true,1)")).await;
        drop((public, internal, workspace));
        let programs = standalone::Programs::new(&db, &dir, &cfg, addr, callback).await;
        if matches!(end, End::ToolFlow) {
            programs.tools(addr, callback, w, &db).await;
        } else {
            programs.flows(addr, callback, w).await;
        }
        old_server.abort();
        upstream.abort();
        return;
    }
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
        channel_keys: workspace::ChannelKeys::from_root(&root).unwrap(),
        shared_feishu: None,
        files_key: WorkspaceCipher::from_root(&root, None).unwrap(),
        apple: None,
        collector: collector.as_ref().map(collector::Probe::client),
        vault: VaultKey::from_root(&root, None).unwrap(),
    };
    let shutdown = CancellationToken::new();
    let worker = workspace::assemble(db.other.clone(), wcfg, shutdown.child_token())
        .await
        .unwrap();
    let mut edge = assemble(gstore.clone(), cfg, shutdown.child_token())
        .await
        .unwrap();
    if matches!(end, End::Logout) {
        let downloads = crate::domains::public_assets::Downloads::fixture(p).await;
        edge.internal = edge.internal.with_service(std::sync::Arc::new(downloads));
    }
    let edge_log = ProtectionLog::path(&dir.0, db.cut, None);
    assert!(!edge_log.exists());
    let edge_gateway = edge
        .public
        .service::<std::sync::Arc<crate::domains::identity::Gateway>>()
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
    assert!(edge_log.is_file());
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
    // D02 rejects a plain GET before looking up either account.
    assert_eq!(old_d05.status(), 404);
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
        404
    );
    let ext = get("/api/ext/v1/tasks/task1")
        .bearer_auth("nbext_fixture")
        .send()
        .await
        .unwrap();
    assert_eq!(ext.status(), 404);
    let me = get("/api/ext/v1/me")
        .bearer_auth("nbext_fixture")
        .send()
        .await
        .unwrap();
    assert_eq!(me.status(), 200);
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
    assert_eq!(registration.status(), 200);
    assert_eq!(
        registration.json::<Value>().await.unwrap(),
        json!({"enabled":false})
    );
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
    assert_eq!(upload.status(), 200);
    let uploaded = upload.json::<Value>().await.unwrap();
    let file = uploaded["id"].as_str().unwrap();
    let download = get(&format!("/api/attachments/{file}"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(download.status(), 200);
    assert_eq!(download.bytes().await.unwrap().as_ref(), b"a");
    let list = get("/api/todos").bearer_auth(token).send().await.unwrap();
    assert_eq!(list.status(), 200);
    assert_eq!(list.json::<Value>().await.unwrap(), json!({"items":[]}));
    // A workspace request without settings does not need the D17 catalog.
    let scoped = get("/api/state?view=workspace&page=chat&bot=b")
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(scoped.status(), 200, "{}", scoped.text().await.unwrap());
    assert!(scoped.json::<Value>().await.unwrap()["bots"].is_array());
    let state = get("/api/state?view=summary")
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(state.status(), 200, "{}", state.text().await.unwrap());
    let snapshot = state.json::<Value>().await.unwrap();
    assert!(snapshot["bots"].is_array());
    assert!(snapshot["connectorCatalog"].is_array());
    assert!(snapshot["userProfile"].is_object());
    let denied = post("/api/todos/save")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 401);
    // The edge serves updates directly. Missing platform must fail validation
    // before any manifest lookup, even when the workspace has no mirror.
    let invalid_update = get("/api/client/update")
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(invalid_update.status(), 400);
    assert_eq!(
        invalid_update.json::<Value>().await.unwrap()["error"],
        "不支持的平台"
    );
    for (path, domain) in [
        ("/api/memory/items", "D27"),
        ("/api/memory/library/book", "D26"),
    ] {
        let missing = get(path).bearer_auth(token).send().await.unwrap();
        assert_eq!(missing.status(), 503, "{path}");
        assert!(missing.text().await.unwrap().contains(domain), "{path}");
    }
    assert_eq!(
        get("/api/finance/channel")
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    let accounts = get("/api/feishu/accounts")
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(accounts.status(), 200);
    assert_eq!(accounts.json::<Value>().await.unwrap(), json!([]));
    for (path, status) in [
        ("/api/cli-agents", 200),
        ("/api/cli-agents/dirs", 400),
        ("/api/bots/collaborations", 200),
        ("/api/jobs/detail", 400),
        ("/api/routines/occurrence", 400),
    ] {
        assert_eq!(
            get(path).bearer_auth(token).send().await.unwrap().status(),
            status,
            "{path}"
        );
    }
    for path in [
        "/api/approvals",
        "/api/cancel",
        "/api/resume",
        "/api/todos/save",
        "/api/jobs/input",
    ] {
        assert_eq!(
            post(path)
                .bearer_auth(token)
                .json(&json!({}))
                .send()
                .await
                .unwrap()
                .status(),
            400,
            "{path}"
        );
    }
    let clients = get("/api/clients").bearer_auth(token).send().await.unwrap();
    assert_eq!(clients.status(), 200);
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
        if matches!(path, "/api/cli-agents/supervision" | "/api/cli-agents/hide") {
            // Invalid local commands reach D25 validation after auth and CSRF.
            assert_eq!(response.status(), 400);
            assert!(response.json::<Value>().await.unwrap()["error"].is_string());
        } else {
            // The store verifies the run before looking up the retry receipt.
            let expected = 404;
            assert_eq!(response.status(), expected, "{method} {path}");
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
    assert_eq!(
        post("/api/groups/list")
            .bearer_auth(token)
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    for path in ["/api/feishu/stickers/import", "/api/feishu/stickers/create"] {
        let invalid = post(path)
            .bearer_auth(token)
            .json(&json!({"items":[null]}))
            .send()
            .await
            .unwrap();
        assert_eq!(invalid.status(), 400, "{path}");
    }
    let retired_summary = client
        .put(format!("{origin}/api/cli-agents/summary-settings"))
        .bearer_auth(token)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(retired_summary.status(), 503);
    assert!(retired_summary.text().await.unwrap().contains("D25"));
    for path in [
        "/api/connections/save",
        "/api/connectors/save",
        "/api/bots/lifecycle/preview",
        "/api/wecom/save",
        "/api/wecom/bind/start",
        "/api/wecom/delete",
        "/api/cli-agents/translate",
        "/api/cli-agents/fork",
        "/api/cli-agents/fork-message",
        "/api/cli-agents/attach",
        "/api/cli-agents/images",
    ] {
        assert_eq!(
            post(path)
                .bearer_auth(token)
                .json(&json!({}))
                .send()
                .await
                .unwrap()
                .status(),
            400,
            "{path}"
        );
    }
    let secrets = get("/api/secrets").bearer_auth(token).send().await.unwrap();
    assert_eq!(secrets.status(), 200);
    assert_eq!(secrets.json::<Value>().await.unwrap()["items"], json!([]));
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
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    let hello = json!({
        "type":"hello", "policyVersion":1, "platform":"linux",
        "nexbot":{"version":"1.0.0","canRemoteUpgrade":true,"updatePlatform":"linux-x64","installKind":"linux-node"},
        "computer":true, "computerPreview":true, "computerPreviewVersion":1,
        "identity":{"supported":["device.info","device.computer"]}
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
    if matches!(end, End::Logout) {
        for invalid in ["no-device", token] {
            assert_eq!(
                get("/api/devices/hold-status")
                    .bearer_auth(invalid)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                401
            );
        }
        let hold = get("/api/devices/hold-status?startedAt=1&seq=1")
            .bearer_auth(&device.token)
            .send()
            .await
            .unwrap();
        assert_eq!(hold.status(), 200);
        let status = hold.json::<Value>().await.unwrap();
        assert_eq!(status["online"], true);
        assert_eq!(status["release"], true);
        assert_eq!(status["superseded"], true);
        device_views::upgrade(&client, &origin, token, &device.device_id, &mut socket).await;
        device_views::pair(&db, &wctx, &wf, &origin, &client).await;
        for n in [1, 0] {
            let cleared = post("/api/devices/clean-offline")
                .bearer_auth(token)
                .json(&json!({"sessionId":sid}))
                .send()
                .await
                .unwrap();
            let status = cleared.status();
            let reply = cleared.json::<Value>().await.unwrap();
            assert_eq!(status, 200, "{reply}");
            assert_eq!(reply["removed"], n, "{reply}");
        }
    }
    if matches!(end, End::Collector | End::Logout) {
        collector::check_dashboard(&client, &origin, token, collector.is_some()).await;
    }
    if let Some(probe) = collector.as_ref() {
        probe.check(&mut socket, &db, primary, &device.token).await;
    } else {
        let result = collector::request(&mut socket).await;
        assert_eq!(result["error"], "not_configured");
        assert_eq!(collector::counts(&db, primary).await, (0, 0, 0, 0));
    }
    if matches!(end, End::Logout) {
        let id = &device.device_id;
        let issued = now();
        let expires = issued + 30_000;
        db.seed(&db.other,&wctx,&wf,&format!(
            "INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status)
             VALUES(app.current_wid(),'device-conv','b','local-owner','open');
             INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,storage_key,sdk_version,format_version,status,created_at)
             VALUES(app.current_wid(),'device-session','personal','local-owner','device-conv','b','fixture','1','1','active',1);
             INSERT INTO app.tasks(wid,id,workspace_id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at)
             VALUES(app.current_wid(),'device-task','personal','b','local-owner','device-conv','awaiting_approval',1,4102444800000);
             INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at)
             VALUES(app.current_wid(),'device-run','device-task','personal','local-owner','device-conv','b','device-session',1,'worker','connection',1,'model','active',1);
             INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at)
             VALUES(app.current_wid(),'pending','device-task','device-run','personal','local-owner','device-conv','b','device-session','entry','pending','device.exec','1','device','{id}','{{}}','{{}}',repeat('a',64),'unknown',2);
             INSERT INTO app.device_local_grants VALUES(app.current_wid(),'{id}','local','personal','local-owner',1,'{{}}','active',1);
             INSERT INTO app.device_grants VALUES(app.current_wid(),'test-grant','personal','local-owner','b','{id}','local',1,'{{}}','active',1,1000,1);
             INSERT INTO app.device_calls(wid,id,workspace_id,owner_user_id,bot_id,target_kind,device_id,grant_id,local_grant_id,grant_version,local_policy_version,status,delivery_count,lease_seq,lease_issued_at,lease_expires_at,deadline_at,created_at,version,result_in_tool)
             VALUES(app.current_wid(),'pending','personal','local-owner','b','device','{id}','test-grant','local',1,1,'running',1,1,{issued},{expires},{expires},{issued},1,false)"
        )).await;
        device_views::preview(&db, &wctx, &wf, addr, token, &mut socket).await;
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
        // This workspace includes DeviceRecovery. A disconnected call cannot be reissued.
        let intact:bool = sqlx::query_scalar("SELECT d.status='bound' AND d.connection IS NULL AND c.status='unknown'
            FROM app.devices d JOIN app.device_calls c ON d.wid=c.wid AND d.id=c.device_id WHERE d.wid=$1 AND d.id=$2 AND c.id='pending'")
            .bind(primary).bind(id).fetch_one(&db.admin).await.unwrap();
        assert!(intact);
    }
    match end {
        End::Collector => {}
        End::Occupied | End::Processes(_) | End::Flows | End::ToolFlow | End::CliFlow => {
            unreachable!()
        }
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
            let _active = edge_gateway.subscribe_fixture(&speech_pool, db.wid, &sid, token);
            let _other = edge_gateway.subscribe_fixture(&speech_pool, db.wid, "unrelated", "other");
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
