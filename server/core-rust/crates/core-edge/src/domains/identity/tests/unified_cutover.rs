//! Real G and multi-W dispatch over TCP, with isolated PG roles. Only the W
//! business handlers, original Node, IdP and prior verify-import receipt are fixtures.
use super::*;
use axum::extract::WebSocketUpgrade;
use core_admin::unified_cutover::{Config, execute};
use core_domain::legacy_crypto::WorkspaceCipher;
use core_service::compose::{Application, fixture_routers};
use futures_util::{SinkExt, StreamExt};
use std::{fs, path::PathBuf, sync::OnceLock, time::Duration};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};

struct Files(PathBuf);
impl Drop for Files {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}
impl Files {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("unified-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
    fn put(&self, name: &str, bytes: impl AsRef<[u8]>) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, bytes).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        path
    }

    fn config(
        &self,
        wid: Uuid,
        issuer: &str,
        edge: SocketAddr,
        service: SocketAddr,
        subject: &str,
    ) -> Config {
        let account = hash(&json!([issuer, subject]).to_string());
        let cipher = WorkspaceCipher::from_root(&[7; 32], Some(&account)).unwrap();
        let path = self.put("core.db", []);
        let at = now();
        let expiry = at + MONTH;
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(&format!("
            CREATE TABLE users(id,status,email);
            INSERT INTO users VALUES('local-owner','active',' {subject}@EXAMPLE.ORG ');
            CREATE TABLE workspaces(id,status,owner_user_id);
            INSERT INTO workspaces VALUES('personal','active','local-owner');
            CREATE TABLE memberships(workspace_id,user_id,status);
            INSERT INTO memberships VALUES('personal','local-owner','active');
            CREATE TABLE identity_provider(connected,base_url,external_identity_id);
            INSERT INTO identity_provider VALUES(1,'{issuer}','ext');
            CREATE TABLE external_identities(id,user_id,issuer,subject,status,revoked_at);
            INSERT INTO external_identities VALUES('ext','local-owner','{issuer}','{subject}','active',NULL);
            CREATE TABLE deleted_subjects(issuer,subject);
            CREATE TABLE identity_revocations(session_id);
            CREATE TABLE secrets(id,ciphertext);
            CREATE TABLE client_sessions(session_id,name,last_seen_at,client_instance_hash);
            CREATE TABLE user_sessions(id,workspace_id,user_id,token_hash,protocol,external_identity_id,upstream_session_ref,
                revocation_mode,status_checked_at,created_at,expires_at,revoked_at,version);
            CREATE TABLE devices(id,version,status,workspace_id,owner_user_id);
            INSERT INTO devices VALUES('desktop',3,'bound','personal','local-owner');
            CREATE TABLE device_credentials(device_id,access_hash,status,access_expires_at);
            INSERT INTO device_credentials VALUES('desktop','{}','active',{expiry});
            CREATE TABLE external_bots(token_hash,signal_key_hash,bot_id);
            CREATE TABLE bots(id,status);
            INSERT INTO bots VALUES('bot','active');
            INSERT INTO external_bots VALUES('{}','{}','bot');
            CREATE TABLE personal_connector_monitors(id,enabled);
            INSERT INTO personal_connector_monitors VALUES('{wid}',1);
            CREATE TABLE external_bot_pairing_codes(code_hash,status,expires_at);
            INSERT INTO external_bot_pairing_codes VALUES('{}','pending',{expiry});
            CREATE TABLE cli_agent_images(id,device_id,published);
            INSERT INTO cli_agent_images VALUES('{wid}','desktop',1);",
            hash(&format!("device-{subject}")),hash(&format!("ext-{subject}")),hash(&format!("signal-{subject}")),hash(&subject.to_uppercase())
        )).unwrap();
        for (id, token) in [
            ("browser", format!("cookie-{subject}")),
            ("app", format!("nxf1_{subject}")),
            ("retired", "retired".into()),
        ] {
            let upstream = Upstream {
                subject: subject.into(),
                cookie: format!(
                    "nexbot_{}",
                    if subject == "one" { "1" } else { "4" }.repeat(64)
                ),
                csrf: "csrf".into(),
                display_name: "fixture".into(),
                email: None,
                is_internal: false,
                expires_at: expiry,
            };
            db.execute(
                "INSERT INTO secrets VALUES(?,?)",
                [
                    format!("identity-session:{id}"),
                    cipher.encrypt_json(&upstream).unwrap(),
                ],
            )
            .unwrap();
            db.execute("INSERT INTO user_sessions VALUES(?1,'personal','local-owner',?2,'native-v1','ext','identity-session:'||?1,
                'native_status',?3,1,?4,?5,7)",rusqlite::params![id,hash(&token),at,expiry,(id=="retired").then_some(at)]).unwrap();
        }
        db.execute(
            "INSERT INTO client_sessions VALUES('app','Laptop',?,?)",
            rusqlite::params![at, hash(subject)],
        )
        .unwrap();
        drop(db);
        let digest = hex(&sha(&fs::read(&path).unwrap()));
        let preview = if subject == "new" {
            let file = self.put("preview.db", fs::read(&path).unwrap());
            let db = rusqlite::Connection::open(&file).unwrap();
            db.execute_batch(
                "UPDATE user_sessions SET revoked_at=NULL WHERE id='retired';
                DELETE FROM user_sessions WHERE id='app';",
            )
            .unwrap();
            drop(db);
            Some(json!({"path":file,"sha256":hex(&sha(&fs::read(&file).unwrap())),"atMs":at}))
        } else {
            None
        };
        let cut = Uuid::new_v4();
        let manifest =
            json!({"cut":cut,"epoch":1,"kind":"primary","entries":{"core.db":digest}}).to_string();
        self.put("manifest.json", &manifest);
        let proof = |id: Uuid| {
            json!({"wid":id,"cut_id":cut,"cut_epoch":1,"snapshot":hash(&manifest),"batch":Uuid::new_v4(),
            "source_hash":digest,"tables":1,"verified_tables":1,"sealed":true,"mismatches":0,"ciphertext":true,
            "objects":true,"projections":true,"chains":true})
        };
        let watermark = |src: &str| json!({"source":src,"workspace_key":account,"generation":"a".repeat(32),"schema_version":1,"seq":1});
        let prior = Uuid::new_v4();
        let sealed=self.put("proof.json",json!({"source_scope":"sub_account","cut_id":cut,"cut_epoch":1,
            "edge_wid":prior,"app_wid":wid,"shadow_wid":Uuid::new_v4(),"checkpoint":{"core":watermark("core"),"runtime":watermark("runtime")},
            "stage_digest":digest,"public_proof":proof(prior),"primary_proof":proof(wid),"activated":false}).to_string());
        let volatile: Vec<_> = [
            "device_pair",
            "google_oauth",
            "github_oauth",
            "feishu_scan",
            "site",
        ]
        .iter()
        .map(|kind| {
            let digest = if *kind == "device_pair" {
                key(5).routing_digest(kind, &hash(&subject.to_uppercase()))
            } else {
                hash(&format!("{kind}-{subject}"))
            };
            json!({"kind":kind,"principal":kind,"digest":digest,"expiresAt":expiry})
        })
        .collect();
        serde_json::from_value(json!({"accountWid":wid,"accountSha256":account,"primary":false,"edgeAdminListen":edge,
            "edgeAdminKey":self.put("edge",[8;32]),"edgeCutEpoch":1,"serviceAdminListen":service,"serviceAdminKey":self.put("service",[6;32]),
            "workspaceEpoch":1,"edgeRoot":self.put("root",[4;32]),"edgeIndex":self.put("index",[5;32]),"nodeRoot":self.put("node",[7;32]),
            "sealed":sealed,"preview":preview,"frozen":{"path":path,"sha256":digest,"atMs":at,"volatile":volatile}})).unwrap()
    }
}

fn application(auth: Arc<WorkspaceAuth>, stop: CancellationToken) -> Application {
    let state = wh::AppState::new(
        stop,
        wh::Config {
            core_id: "core".into(),
            now: std::time::SystemTime::now,
        },
        auth.store.clone(),
        auth,
    );
    let router = wh::router(
        &[&[
            wh::Route::new("/api/thing/{id}", wh::Timeout::Normal, || {
                get(
                    |wh::Required(ctx): wh::Required<WorkspaceContext>| async move {
                        assert_eq!(ctx.session().unwrap().version, 7);
                        Json(json!({"wid":ctx.wid(),"session":ctx.session().unwrap().id}))
                    },
                )
            }),
            wh::Route::new("/dcp/v1/connect", wh::Timeout::Stream, || {
                get(
                    |wh::Required(ctx): wh::Required<WorkspaceContext>,
                     ws: WebSocketUpgrade,
                     h: HeaderMap| async move {
                        assert!(matches!(ctx.principal(),Principal::Device(d) if d=="desktop"));
                        let token = h["authorization"].to_str().unwrap().to_owned();
                        ws.on_upgrade(move |mut socket| async move {
                            while let Some(Ok(axum::extract::ws::Message::Text(msg))) =
                                socket.recv().await
                            {
                                if socket
                                    .send(axum::extract::ws::Message::Text(
                                        format!("{}:{token}:{msg}", ctx.wid()).into(),
                                    ))
                                    .await
                                    .is_err()
                                {
                                    break;
                                }
                            }
                        })
                    },
                )
            }),
        ]],
        state.clone(),
    );
    Application {
        state: Arc::new(state),
        router,
    }
}

fn node() -> Router {
    Router::new()
        .route(
            "/api/thing/42",
            get(|h: HeaderMap| async move {
                assert!(!h.contains_key(ENVELOPE));
                Json(json!({"node":h["cookie"].to_str().unwrap()}))
            }),
        )
        .route(
            "/dcp/v1/connect",
            get(|ws: WebSocketUpgrade, h: HeaderMap| async move {
                let token = h["authorization"].to_str().unwrap().to_owned();
                assert!(!h.contains_key(ENVELOPE));
                ws.on_upgrade(move |mut socket| async move {
                    while let Some(Ok(axum::extract::ws::Message::Text(msg))) = socket.recv().await
                    {
                        if socket
                            .send(axum::extract::ws::Message::Text(
                                format!("node:{token}:{msg}").into(),
                            ))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                })
            }),
        )
}

type Stream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
async fn connect(addr: SocketAddr, subject: &str) -> Stream {
    let mut req = format!("ws://{addr}/dcp/v1/connect")
        .into_client_request()
        .unwrap();
    req.headers_mut()
        .insert("host", "example.org".parse().unwrap());
    req.headers_mut().insert(
        "authorization",
        format!("Bearer device-{subject}").parse().unwrap(),
    );
    connect_async(req).await.unwrap().0
}
async fn echo(ws: &mut Stream, subject: &str, server: &str) {
    ws.send(Message::Text("ping".into())).await.unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        Message::Text(format!("{server}:Bearer device-{subject}:ping").into())
    );
}
async fn browser(addr: SocketAddr, subject: &str, wid: Option<Uuid>) {
    let cookie = format!("nex=cookie-{subject}");
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://{addr}/api/thing/42"))
        .header("host", "example.org")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body = response.json::<Value>().await.unwrap();
    assert_eq!(
        body,
        match wid {
            Some(w) => json!({"wid":w,"session":"browser"}),
            None => json!({"node":cookie}),
        }
    );
}

async fn unaffected(addr: SocketAddr, a: Uuid, wa: &mut Stream, wc: &mut Stream) {
    browser(addr, "one", Some(a)).await;
    browser(addr, "other", None).await;
    echo(wa, "one", &a.to_string()).await;
    echo(wc, "other", "node").await;
}

#[tokio::test]
async fn unified_cutover_keeps_browser_and_device_credentials() {
    isolated(
        |db| async move { isolated(move |second| async move { scenario(db, second).await }).await },
    )
    .await
}

async fn scenario(db: Database, second: Database) {
    let auth = Arc::new(OnceLock::<[Arc<WorkspaceAuth>; 2]>::new());
    let slots = auth.clone();
    let b = second.wid;
    let fail = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let unavailable = fail.clone();
    let (business, admin) = fixture_routers(key(1), key(2), key(6), move |wid, epoch, stop| {
        if wid == b && unavailable.load(SeqCst) {
            return Err(CoreError::Busy);
        }
        let entry = slots
            .get()
            .unwrap()
            .iter()
            .find(|s| s.wid == wid && s.epoch == epoch)
            .ok_or(CoreError::Forbidden)?;
        Ok(application(entry.clone(), stop))
    })
    .unwrap();
    let mut f = fixture_full(
        &db,
        Arc::new(Dependencies),
        Some(node()),
        true,
        Some(business),
        &[("GET", "/api/thing/{id}"), ("GET", "/dcp/v1/connect")],
        Some(&[9; 32]),
        true,
    )
    .await;
    let a = f.auth.wid;
    let EdgeEndpoint::Loopback(internal) = f.auth.endpoint else {
        unreachable!()
    };
    sqlx::query("INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id) VALUES($1,'b','personal','core')")
        .bind(b).execute(&db.admin).await.unwrap();
    let store = second.store().await;
    let ctx = core_store::test_support::workspace(b, 1).0;
    let fence = ctx.claim(&store, &call()).await.unwrap();
    second
        .seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
             INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
        INSERT INTO app.memberships VALUES(app.current_wid(),'personal','local-owner','active')",
        )
        .await;
    assert!(
        auth.set([
            f.auth.clone(),
            Arc::new(WorkspaceAuth {
                wid: b,
                epoch: 1,
                store,
                incoming: key(1),
                outgoing: key(3),
                endpoint: EdgeEndpoint::Loopback(internal)
            })
        ])
        .is_ok()
    );
    let (g, edge) = socket().await;
    let (w, service) = socket().await;
    let (public, addr) = socket().await;
    f.servers.extend([
        serve(g, f.g.admin_router(key(8))),
        serve(w, admin),
        serve(public, f.public.clone()),
    ]);
    let first = Files::new();
    let next = Files::new();
    let ca = first.config(a, &f.g.provider.base, edge, service, "one");
    let cb = next.config(b, &f.g.provider.base, edge, service, "new");
    assert!(execute(&ca, "run").await.unwrap().workspace_ready);
    let mut wa = connect(addr, "one").await;
    let mut wc = connect(addr, "other").await;
    let mut old = connect(addr, "new").await;
    unaffected(addr, a, &mut wa, &mut wc).await;
    browser(addr, "new", None).await;
    echo(&mut old, "new", "node").await;
    assert!(matches!(
        execute(&cb, "run").await,
        Err(core_admin::unified_cutover::Error::Rejected(503))
    ));
    assert_eq!(execute(&cb, "status").await.unwrap().state, "node");
    browser(addr, "new", None).await;
    echo(&mut old, "new", "node").await;
    fail.store(false, SeqCst);
    assert_eq!(
        execute(&cb, "stage-edge-drain").await.unwrap().state,
        "draining"
    );
    assert!(
        f.g.read()
            .await
            .unwrap()
            .lookup_account_session_by_digest(&hash("retired"))
            .await
            .unwrap()
            .is_some()
    );
    let drained = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://{addr}/api/thing/42"))
        .header("host", "example.org")
        .header("cookie", "nex=cookie-new")
        .send()
        .await
        .unwrap();
    assert_eq!(drained.status(), 503);
    assert_eq!(drained.headers()["retry-after"], "3");
    unaffected(addr, a, &mut wa, &mut wc).await;
    for _ in 0..2 {
        let r = execute(&cb, "import-edge").await.unwrap();
        assert_eq!(
            (r.imported_sessions, r.imported_resources, r.route_epoch),
            (2, 11, 1)
        );
    }
    let r = execute(&cb, "flip-active").await.unwrap();
    assert!(r.workspace_ready);
    assert_eq!((r.route_epoch, r.disconnected_ws), (2, 1));
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(3), old.next())
            .await
            .unwrap(),
        None | Some(Err(_)) | Some(Ok(Message::Close(_)))
    ));
    browser(addr, "new", Some(b)).await;
    let mut new = connect(addr, "new").await;
    echo(&mut new, "new", &b.to_string()).await;
    unaffected(addr, a, &mut wa, &mut wc).await;
    let mut tx = f.g.read().await.unwrap();
    assert_eq!(
        tx.lookup_account_resource("device", &hash("device-new"))
            .await
            .unwrap()
            .unwrap()
            .resource
            .version,
        1
    );
    assert_eq!(
        tx.account_route_by_wid(b)
            .await
            .unwrap()
            .unwrap()
            .email_sha256,
        Some(hash("new@example.org"))
    );
    assert_eq!(tx.account_clients(b).await.unwrap()[0].name, "Laptop");
    assert!(
        tx.lookup_account_session_by_digest(&hash("retired"))
            .await
            .unwrap()
            .is_none()
    );
    drop(tx);
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://{addr}/api/thing/42"))
        .header("host", "example.org")
        .bearer_auth("nxf1_new")
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        json!({"wid":b,"session":"app"})
    );
    assert!(f.counts.status.load(SeqCst) >= 2);
    assert_eq!(execute(&cb, "run").await.unwrap().route_epoch, 2);
    new.close(None).await.unwrap();
    assert_eq!(
        execute(&cb, "rollback-to-node").await.unwrap().state,
        "node"
    );
    browser(addr, "new", None).await;
    unaffected(addr, a, &mut wa, &mut wc).await;
}
