use super::*;
use axum::extract::WebSocketUpgrade;
use core_wire::internal::{RouteEnvelope, RouteTarget, Target};
use futures_util::{SinkExt, StreamExt};
use std::time::Duration;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};

fn node() -> Router {
    let echo = get(|socket: WebSocketUpgrade| async move {
        socket.on_upgrade(|mut ws| async move {
            while let Some(Ok(msg)) = ws.recv().await {
                if ws.send(msg).await.is_err() {
                    break;
                }
            }
        })
    });
    Router::new()
        .route("/api/events",get(||async{([("content-type","text/event-stream")],"data: node\n\n")}))
        .route("/dcp/v1/connect",echo.clone())
        .route("/api/cli-agents/stream",echo.clone())
        .route("/api/computer/stream",echo.clone())
        .route("/api/dictation/stream",echo)
        .fallback(|req:Request|async move{
            let (parts,body)=req.into_parts();
            let h=parts.headers;
            let field=|k:&str|h.get(k).and_then(|v|v.to_str().ok()).unwrap_or_default();
            let body=to_bytes(body,10000).await.unwrap();
            Json(json!({"node":true,"body":String::from_utf8(body.to_vec()).unwrap(),"path":parts.uri.to_string(),
                "host":field("host"),"auth":field("authorization"),"cookie":field("cookie"),
                "ip":field("x-real-ip"),"xff":field("x-forwarded-for"),"proto":field("x-forwarded-proto"),
                "hop":field("x-hop"),"private":field(ENVELOPE)}))
        })
}

pub(super) async fn setup(db: &Database, mock: Option<Router>) -> (Fixture, Uuid) {
    let f = fixture_full(
        db,
        Arc::new(Dependencies),
        Some(node()),
        true,
        mock,
        &[("GET", "/api/thing/{id}")],
        Some(&[9; 32]),
        true,
    )
    .await;
    let other = sqlx::query_scalar("SELECT wid FROM control.workspace WHERE legacy_key='legacy'")
        .fetch_one(&db.admin)
        .await
        .unwrap();
    let mut tx = f.g.write(&call()).await.unwrap();
    for (wid, subject, email) in [
        (f.g.network.primary, "one", "dev@example.org"),
        (other, "new", "new@example.org"),
    ] {
        tx.upsert_account_route(&UpsertAccountRoute {
            issuer: &f.g.provider.base,
            subject,
            account_wid: wid,
            state: AccountRouteState::Active,
            email_sha256: Some(&hash(email)),
        })
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
    (f, other)
}

fn proof(key: Key, wid: Uuid, method: &str, path: &str, session: Option<&Session>) -> Request {
    let e = envelope(
        RouteTarget {
            wid,
            target: Target::Workspace,
        },
        u64::from(!wid.is_nil()),
        Uuid::new_v4(),
        session,
        format!("{method} {path}"),
        path,
    )
    .unwrap();
    let (raw, sig) = key.sign(&e).unwrap().encode();
    HttpRequest::builder()
        .uri(path)
        .method(method)
        .header(ENVELOPE, raw)
        .header(SIGNATURE, sig)
        .body(Body::empty())
        .unwrap()
}

async fn control(g: &Arc<Gateway>, wid: Uuid, action: &str) -> Value {
    let path = format!("/internal/admin/accounts/{wid}/{action}");
    run(
        &g.admin_router(key(8)),
        proof(key(8), wid, "POST", &path, None),
        200,
    )
    .await
    .1
}

async fn login_as(f: &Fixture, email: &str) -> Value {
    let (_, mut challenge) = run(
        &f.public,
        req("/api/auth/start", "", Some(json!({"account":email}))),
        200,
    )
    .await;
    assert!(challenge["transactionId"].is_string());
    challenge["password"] = json!("synthetic");
    run(
        &f.public,
        req("/api/auth/respond", "", Some(challenge)),
        200,
    )
    .await
    .1
}

async fn issue(g: &Gateway, wid: Uuid, id: &str, token: &str, seen: i64) {
    let primary = wid == g.network.primary;
    let user = Upstream {
        cookie: format!("nexbot_{}", if primary { "1" } else { "4" }.repeat(64)),
        csrf: "csrf".into(),
        display_name: "test".into(),
        email: None,
        subject: if primary { "one" } else { "new" }.into(),
        expires_at: now() + MONTH * 2,
        is_internal: false,
    };
    let mut tx = g.write(&call()).await.unwrap();
    tx.issue_account_session(
        wid,
        IssueAccountSession {
            issuer: &g.provider.base,
            upstream: &user,
            vault: &g.vault,
            session_id: id,
            token_hash: &hash(token),
            workspace_id: "personal",
            user_id: "local-owner",
            external_identity_id: &user.subject,
            expires_at: now() + 600_000,
            client: Some(AccountClient {
                name: "browser",
                last_seen_at: seen,
                client_instance_hash: None,
            }),
        },
    )
    .await
    .unwrap();
    g.commit_login(tx, &hash(token)).await.unwrap();
}

#[tokio::test]
async fn account_refresh_retries_promotes_once_and_logout_cancels_pending_delivery() {
    isolated(|db| async move {
        let (f, other) = setup(&db, Some(workspace())).await;
        let primary = f.g.network.primary;
        issue(&f.g, primary, "same:id", "primary", now()).await;
        issue(&f.g, other, "same:id", "other", now()).await;
        let refresh = |token| req("/api/auth/refresh", token, Some(json!({})));
        let (headers, first) = run(&f.public, refresh("other"), 200).await;
        let replacement = first["token"].as_str().unwrap();
        assert_eq!(replacement.len(), 43);
        assert!(
            headers["set-cookie"]
                .to_str()
                .unwrap()
                .contains(replacement)
        );
        assert!(first["expiresAt"].as_i64().unwrap() > now() + MONTH / 2);
        assert_eq!(run(&f.public, refresh("other"), 200).await.1, first);
        let open = || req("/api/thing/42", replacement, None);
        control(&f.g, other, "drain").await;
        run(&f.public, open(), 503).await;
        control(&f.g, other, "activate").await;
        let (a, b) = tokio::join!(run(&f.public, open(), 200), run(&f.public, open(), 200));
        for (_, response) in [a, b] {
            assert_eq!(response["wid"], json!(other));
        }
        run(&f.public, refresh("other"), 401).await;
        let mut read = f.g.read().await.unwrap();
        for (token, wid, version) in [("primary", primary, 1), (replacement, other, 2)] {
            let s = read
                .lookup_account_session_by_digest(&hash(token))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(s.account_wid, wid);
            assert_eq!(s.active.session.version, version);
        }
        assert!(read.revoked_digest(&hash("other")).await.unwrap());
        drop(read);
        let (_, pending) = run(&f.public, refresh(replacement), 200).await;
        run(
            &f.public,
            req("/api/auth/logout", replacement, Some(json!({}))),
            200,
        )
        .await;
        run(
            &f.public,
            req("/api/thing/42", pending["token"].as_str().unwrap(), None),
            401,
        )
        .await;
        let (id, state): (String, String) = sqlx::query_as(
            "SELECT id,state FROM control.identity_effect WHERE kind='revoked' AND ref='same:id'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(id.starts_with(&format!("account:{other}:")));
        assert_eq!(state, "done"); // no maintenance tick required
        assert_eq!(
            run(&f.public, req("/api/thing/42", "primary", None), 200)
                .await
                .1["wid"],
            json!(primary)
        );
    })
    .await
}

#[tokio::test]
async fn login_caps_each_account_and_revokes_the_oldest_client() {
    isolated(|db| async move {
        let (f, other) = setup(&db, Some(workspace())).await;
        issue(&f.g, f.g.network.primary, "c0", "primary", 1).await;
        for i in 0..11 {
            let id = format!("c{i}");
            issue(&f.g, other, &id, &id, i + 1).await;
        }
        let mut read = f.g.read().await.unwrap();
        let clients = read.account_clients(other).await.unwrap();
        assert_eq!(clients.len(), 10);
        assert!(clients.iter().all(|c| c.session_id != "c0"));
        assert!(read.revoked_digest(&hash("c0")).await.unwrap());
        assert_eq!(
            read.account_clients(f.g.network.primary)
                .await
                .unwrap()
                .len(),
            1
        );
        drop(read);
        delivery::edge_tick(&f, false).await;
        assert_eq!(f.counts.logout.load(SeqCst), 0); // retained upstream cookie
    })
    .await
}

#[tokio::test]
async fn browser_disconnect_is_scoped_by_namespace_and_account() {
    isolated(|db| async move {
        let (mut f, other) = setup(&db, Some(workspace())).await;
        let (listener, addr) = socket().await;
        f.servers.push(serve(listener, f.public.clone()));
        let mut streams = Vec::new();
        for path in [
            "/api/cli-agents/stream",
            "/api/computer/stream",
            "/dcp/v1/connect",
        ] {
            let mut request = format!("ws://{addr}{path}").into_client_request().unwrap();
            if path == "/dcp/v1/connect" {
                request
                    .headers_mut()
                    .insert("authorization", "Bearer browser".parse().unwrap());
            } else {
                request
                    .headers_mut()
                    .insert("cookie", "nex=browser".parse().unwrap());
            }
            streams.push(connect_async(request).await.unwrap().0);
        }
        issue(&f.g, other, "old", "browser", now()).await;
        assert_eq!(
            control(&f.g, f.g.network.primary, "disconnect-ws").await["disconnectedWs"],
            0
        );
        assert_eq!(
            control(&f.g, other, "disconnect-ws").await["disconnectedWs"],
            2
        );
        let mut device = streams.pop().unwrap();
        for mut ws in streams {
            assert!(!matches!(
                tokio::time::timeout(Duration::from_secs(3), ws.next())
                    .await
                    .unwrap(),
                Some(Ok(Message::Text(_)))
            ));
        }
        let message = Message::Text("alive".into());
        device.send(message.clone()).await.unwrap();
        assert_eq!(device.next().await.unwrap().unwrap(), message);
    })
    .await
}

#[cfg(feature = "site")]
#[tokio::test]
async fn dictation_targets_the_session_workspace_and_shares_the_node_budget() {
    use core_wire::domains::dictation::PATH;
    use tokio_tungstenite::tungstenite::Error;
    isolated(|db| async move {
        let w = Router::new().route(
            PATH,
            get(|h: HeaderMap, socket: WebSocketUpgrade| async move {
                let proof = Proof::decode(
                    h[ENVELOPE].to_str().unwrap(),
                    h[SIGNATURE].to_str().unwrap(),
                )
                .unwrap();
                let env: RouteEnvelope = serde_json::from_slice(proof.signed().raw).unwrap();
                key(1)
                    .verify(
                        proof.signed(),
                        &env,
                        RouteTarget {
                            wid: env.wid,
                            target: Target::Workspace,
                        },
                        1,
                        PATH,
                    )
                    .unwrap();
                assert!(!h.contains_key("authorization") && !h.contains_key("cookie"));
                assert_eq!(env.session_id.as_deref(), Some("shared"));
                socket.on_upgrade(move |mut ws| async move {
                    ws.send(axum::extract::ws::Message::Text(env.wid.to_string().into()))
                        .await
                        .unwrap();
                    let _ = ws.recv().await;
                })
            }),
        );
        let (mut f, other) = setup(&db, Some(w)).await;
        let (listener, addr) = socket().await;
        f.servers.push(serve(listener, f.public.clone()));
        let primary = f.g.network.primary;
        issue(&f.g, primary, "shared", "first", now()).await;
        issue(&f.g, other, "shared", "second", now()).await;
        let connect = |token: &str, origin: bool| {
            let mut r = format!("ws://{addr}{PATH}").into_client_request().unwrap();
            r.headers_mut()
                .insert("host", "example.org".parse().unwrap());
            r.headers_mut()
                .insert("cookie", format!("nex={token}").parse().unwrap());
            if origin {
                r.headers_mut()
                    .insert("origin", "https://example.org".parse().unwrap());
            }
            connect_async(r)
        };
        assert!(matches!(connect("second",false).await,Err(Error::Http(r)) if r.status()==403));
        let mut held = Vec::new();
        for (token, wid) in [("first", primary), ("second", other), ("second", other)] {
            let (mut ws, _) = connect(token, true).await.unwrap();
            assert_eq!(
                ws.next().await.unwrap().unwrap(),
                Message::text(wid.to_string())
            );
            held.push(ws);
        }
        assert!(matches!(connect("second",true).await,Err(Error::Http(r)) if r.status()==429));
        for _ in 0..5 {
            held.push(connect("node", true).await.unwrap().0);
        }
        assert!(matches!(connect("first",true).await,Err(Error::Http(r)) if r.status()==429));
        issue(&f.g, other, "migrated", "node", now()).await;
        assert_eq!(control(&f.g, other, "activate").await["disconnectedWs"], 5);
        let (_, rotated) = run(
            &f.public,
            req("/api/auth/refresh", "second", Some(json!({}))),
            200,
        )
        .await;
        let next = rotated["token"].as_str().unwrap();
        run(&f.public, req("/api/auth/status", next, None), 200).await;
        run(
            &f.public,
            req("/api/auth/logout", next, Some(json!({}))),
            200,
        )
        .await;
        for ws in &mut held[1..3] {
            let msg = tokio::time::timeout(Duration::from_secs(2), ws.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert!(msg.into_text().unwrap().contains("unauthorized"));
        }
    })
    .await
}

#[tokio::test]
async fn transparent_node_and_local_login_with_real_workspace_check() {
    isolated(|db|async move{
        let (f,_)=setup(&db,None).await;
        let raw=r#"{ "account": "node@example.org" }"#;
        let path="/api/auth/start?x=%2F&x=2";
        let request=HttpRequest::post(path).header("host","example.org")
            .header("cookie","a=1; nex=unmapped").header("authorization","Bearer node")
            .header("x-real-ip","192.0.2.1").header("x-forwarded-for","192.0.2.1, 127.0.0.1")
            .header("x-forwarded-proto","https").header("connection","x-hop").header("x-hop","remove")
            .header(ENVELOPE,"untrusted").body(Body::from(raw)).unwrap();
        let (_,v)=run(&f.public,request,200).await;
        assert_eq!(v,json!({"node":true,"path":path,"body":raw,"host":"example.org","auth":"Bearer node",
            "cookie":"a=1; nex=unmapped","ip":"192.0.2.1","xff":"192.0.2.1, 127.0.0.1","proto":"https","hop":"","private":""}));
        for path in ["/api/auth/respond","/api/auth/verify","/api/auth/continue","/api/auth/poll"] {
            assert_eq!(run(&f.public,req(path,"",Some(json!({"transactionId":"node"}))),200).await.1["node"],true);
        }
        for path in ["/","/health","/assets/a.js","/api/client/update","/api/thing/42"]{
            assert_eq!(run(&f.public,req(path,"unknown",None),200).await.1["node"],true);
        }
        let sse=f.public.clone().oneshot(req("/api/events","node",None)).await.unwrap();
        assert_eq!(sse.headers()["x-accel-buffering"],"no");
        assert_eq!(to_bytes(sse.into_body(),100).await.unwrap(),"data: node\n\n");
        let login=login_as(&f," DEV@example.org ").await;
        let token=login["token"].as_str().unwrap();
        assert_eq!(token.len(),43);
        assert_eq!(run(&f.public,req("/api/thing/42",token,None),200).await.1["version"],1);
        let (cookie,v)=run(&f.public,req("/api/session","",Some(json!({"token":token}))),200).await;
        assert!(cookie["set-cookie"].to_str().unwrap().contains(token));
        assert_eq!(v["sessionId"],login["sessionId"]);
        assert_eq!(run(&f.public,req("/api/auth/sessions",token,None),200).await.1["sessions"][0]["session_id"],login["sessionId"]);
        run(&f.public,req("/api/auth/logout",token,Some(json!({}))),200).await;
        run(&f.public,req("/api/thing/42",token,None),401).await;
        assert!(f.g.read().await.unwrap().lookup_account_session_by_digest(&hash(token)).await.unwrap().is_none());
    }).await;
}

fn workspace() -> Router {
    Router::new().fallback(|req: Request| async move {
        let h = req.headers();
        let p = Proof::decode(
            h[ENVELOPE].to_str().unwrap(),
            h[SIGNATURE].to_str().unwrap(),
        )
        .unwrap();
        let e: RouteEnvelope = serde_json::from_slice(p.signed().raw).unwrap();
        key(1)
            .verify(
                p.signed(),
                &e,
                RouteTarget {
                    wid: e.wid,
                    target: Target::Workspace,
                },
                1,
                req.uri().path_and_query().unwrap().as_str(),
            )
            .unwrap();
        assert!(!h.contains_key("cookie"));
        (
            [("content-security-policy", "sandbox; default-src 'none'")],
            Json(json!({"wid":e.wid,"session":e.session_id,"kind":e.nonce.split('~').nth(1)})),
        )
    })
}

async fn resource(g: &Gateway, wid: Uuid, kind: &str, value: &str) {
    let mut tx = g.write(&call()).await.unwrap();
    let digest = g.resource_digest(kind, value).unwrap();
    let bytes: Vec<u8> = (0..64)
        .step_by(2)
        .map(|i| u8::from_str_radix(&digest[i..i + 2], 16).unwrap())
        .collect();
    tx.upsert_account_resource_route(wid, kind, &bytes, "owner", now() + MONTH)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn account_scope_drain_legacy_tokens_and_resource_priority() {
    isolated(|db| async move {
        let (f, other) = setup(&db, Some(workspace())).await;
        let g = &f.g;
        let old = format!("nxf1_{}", "a".repeat(43));
        let mut tx = g.write(&call()).await.unwrap();
        for (wid, subject, n, token) in [
            (g.network.primary, "one", "1", "plain"),
            (other, "new", "4", old.as_str()),
        ] {
            let upstream = Upstream {
                cookie: format!("nexbot_{}", n.repeat(64)),
                csrf: "csrf".into(),
                display_name: "test".into(),
                email: None,
                subject: subject.into(),
                expires_at: now() + MONTH,
                is_internal: false,
            };
            tx.issue_account_session(
                wid,
                IssueAccountSession {
                    issuer: &g.provider.base,
                    upstream: &upstream,
                    vault: &g.vault,
                    session_id: "same",
                    token_hash: &hash(token),
                    workspace_id: "personal",
                    user_id: "local-owner",
                    external_identity_id: subject,
                    expires_at: now() + MONTH,
                    client: None,
                },
            )
            .await
            .unwrap();
        }
        tx.commit().await.unwrap();
        for (token, wid) in [("plain", g.network.primary), (old.as_str(), other)] {
            let (_, v) = run(&f.public, req("/api/thing/42", token, None), 200).await;
            assert_eq!(v["wid"], json!(wid));
            let s = Session {
                id: "same".into(),
                version: 1,
            };
            run(&f.private, proof(key(3), wid, "POST", CHECK, Some(&s)), 200).await;
        }
        assert_eq!(f.counts.status.load(SeqCst), 2);
        let fresh = login_as(&f, "new@example.org").await;
        assert_eq!(
            run(
                &f.public,
                req("/api/thing/42", fresh["token"].as_str().unwrap(), None),
                200
            )
            .await
            .1["wid"],
            json!(other)
        );
        resource(g, other, "device_pair", "ABCD-EFGH").await;
        let pair = || {
            req(
                "/api/devices/claim",
                "plain",
                Some(json!({"code":"abcd-efgh"})),
            )
        };
        assert_eq!(run(&f.public, pair(), 200).await.1["wid"], json!(other));
        let path = "/internal/admin/accounts";
        run(
            &f.public,
            proof(key(8), Uuid::nil(), "GET", path, None),
            404,
        )
        .await;
        run(
            &g.admin_router(key(8)),
            proof(key(1), Uuid::nil(), "GET", path, None),
            401,
        )
        .await;
        let list = run(
            &g.admin_router(key(8)),
            proof(key(8), Uuid::nil(), "GET", path, None),
            200,
        )
        .await
        .1;
        assert_eq!(list["accounts"].as_array().unwrap().len(), 2);
        let action = format!("{path}/{other}/drain");
        let request = proof(key(8), other, "POST", &action, None);
        let mut retry = HttpRequest::post(&action).body(Body::empty()).unwrap();
        *retry.headers_mut() = request.headers().clone();
        let admin = g.admin_router(key(8));
        assert_eq!(run(&admin, request, 200).await.1["routeEpoch"], 2);
        run(&admin, retry, 401).await;
        assert_eq!(control(g, other, "drain").await["routeEpoch"], 2);
        for r in [
            pair(),
            req("/api/thing/42", &old, None),
            req(
                "/api/auth/start",
                "",
                Some(json!({"account":"new@example.org"})),
            ),
        ] {
            assert_eq!(run(&f.public, r, 503).await.0["retry-after"], "3");
        }
        run(&f.public, req("/api/thing/42", "plain", None), 200).await;
        let mut tx = g.write(&call()).await.unwrap();
        tx.set_account_route_state(other, AccountRouteState::Disabled)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        run(&f.public, pair(), 403).await;
        run(&f.public, req("/api/thing/42", &old, None), 403).await;
    })
    .await;
}

#[tokio::test]
async fn activate_only_disconnects_migrated_device_streams() {
    isolated(|db| async move {
        let (mut f, other) = setup(&db, Some(workspace())).await;
        let (listener, addr) = socket().await;
        f.servers.push(serve(listener, f.public.clone()));
        let connect = |token: &str| {
            let mut req = format!("ws://{addr}/dcp/v1/connect")
                .into_client_request()
                .unwrap();
            req.headers_mut()
                .insert("authorization", format!("Bearer {token}").parse().unwrap());
            connect_async(req)
        };
        let (mut a, _) = connect("device-a").await.unwrap();
        let (mut b, _) = connect("device-b").await.unwrap();
        let msg = Message::Text("hello".into());
        a.send(msg.clone()).await.unwrap();
        assert_eq!(a.next().await.unwrap().unwrap(), msg);
        control(&f.g, other, "drain").await;
        resource(&f.g, other, "device", "device-a").await;
        assert_eq!(control(&f.g, other, "activate").await["disconnectedWs"], 1);
        assert!(!matches!(
            tokio::time::timeout(Duration::from_secs(3), a.next())
                .await
                .unwrap(),
            Some(Ok(Message::Text(_)))
        ));
        assert_eq!(
            control(&f.g, other, "disconnect-ws").await["disconnectedWs"],
            0
        );
        b.send(msg.clone()).await.unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(3), b.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap(),
            msg
        );
        let mut request = req("/dcp/v1/connect", "", None);
        request
            .headers_mut()
            .insert("authorization", "Bearer device-a".parse().unwrap());
        assert_eq!(run(&f.public, request, 200).await.1["wid"], json!(other));
    })
    .await;
}

#[tokio::test]
async fn browser_login_resolves_provider_subject_and_preserves_draining_challenge() {
    isolated(|db| async move {
        let (f, _) = setup(&db, None).await;
        for code in ["old-account-12345", "zyxwvutsrqponmlk"] {
            let (_, pending) = run(
                &f.public,
                req(
                    "/api/auth/start",
                    "",
                    Some(json!({"method":"browser","provider":"google"})),
                ),
                200,
            )
            .await;
            let url = url::Url::parse(pending["authorizeUrl"].as_str().unwrap()).unwrap();
            let state = url.query_pairs().find(|(k, _)| k == "state").unwrap().1;
            assert_eq!(state.len(), 43);
            let path = format!("/api/auth/callback?state={state}&code={code}");
            run(&f.public, req(&path, "", None), 200).await;
            let poll = || req("/api/auth/poll", "", Some(pending.clone()));
            if code.starts_with("old") {
                let (_, body) = run(&f.public, poll(), 409).await;
                assert!(body.to_string().contains("邮箱密码登录"));
            } else {
                let wid = f.g.network.primary;
                control(&f.g, wid, "drain").await;
                assert_eq!(run(&f.public, poll(), 503).await.0["retry-after"], "3");
                control(&f.g, wid, "activate").await;
                assert_eq!(
                    run(&f.public, poll(), 200).await.1["token"]
                        .as_str()
                        .unwrap()
                        .len(),
                    43
                );
            }
        }
    })
    .await;
}

#[tokio::test]
async fn all_resource_namespaces_precede_session_lookup() {
    isolated(|db| async move {
        let (f, other) = setup(&db, Some(workspace())).await;
        let file = Uuid::new_v4().to_string();
        let scan = format!("nxf1_{}", "b".repeat(22));
        let site = "a".repeat(43);
        let pair = Some(json!({"code":"ABCD-EFGH"}));
        for (kind, value, mut r) in [
            (
                "device",
                "device-key",
                req("/api/devices/hold-status", "", None),
            ),
            (
                "device_pair",
                "ABCD-EFGH",
                req("/api/devices/claim", "", pair.clone()),
            ),
            ("ext", "nbext_ext", req("/api/ext/v1/messages", "", None)),
            ("ext_pair", "ABCD-EFGH", req("/api/ext/v1/pair", "", pair)),
            ("signal", "nbsig_key", req("/api/ext/v1/signal", "", None)),
            (
                "github",
                file.as_str(),
                req(&format!("/hooks/github/{file}"), "", Some(json!({}))),
            ),
            (
                "google_oauth",
                "s",
                req("/api/connectors/oauth/google/callback?state=s", "", None),
            ),
            (
                "github_oauth",
                "s",
                req("/api/connectors/oauth/github/callback?state=s", "", None),
            ),
            (
                "feishu_scan",
                scan.as_str(),
                req(&format!("/feishu/s/{scan}"), "", None),
            ),
            (
                "cli_image",
                file.as_str(),
                req(&format!("/api/cli-agents/images/{file}?ticket=x"), "", None),
            ),
            (
                "site",
                site.as_str(),
                req(&format!("/api/cli-agents/site/{site}/index.html"), "", None),
            ),
        ] {
            r.headers_mut().remove("cookie");
            if matches!(kind, "device" | "ext") {
                r.headers_mut()
                    .insert("authorization", format!("Bearer {value}").parse().unwrap());
            }
            if kind == "signal" {
                r.headers_mut()
                    .insert("x-nexbot-signal-key", value.parse().unwrap());
            }
            resource(&f.g, other, kind, value).await;
            let (_, body) = run(&f.public, r, 200).await;
            assert_eq!(body["wid"], json!(other), "{kind}");
            assert_eq!(body["kind"], kind);
        }
    })
    .await;
}

#[tokio::test]
async fn unified_account_routes_state_profile_status_and_install_script() {
    isolated(|db| async move {
        let (f, other) = setup(&db, Some(workspace())).await;
        let primary_login = login_as(&f, "dev@example.org").await;
        let other_login = login_as(&f, "new@example.org").await;
        let primary_token = primary_login["token"].as_str().unwrap();
        let other_token = other_login["token"].as_str().unwrap();

        // 1. /api/client/linux/install.sh (GET & HEAD) passes through to Node even with a migrated cookie.
        let (_, install_get) = run(
            &f.public,
            req("/api/client/linux/install.sh", primary_token, None),
            200,
        )
        .await;
        assert_eq!(install_get["node"], true);
        let head_req = HttpRequest::builder()
            .method("HEAD")
            .uri("/api/client/linux/install.sh")
            .header("cookie", format!("nex={other_token}"))
            .header("host", "example.org")
            .body(Body::empty())
            .unwrap();
        run(&f.public, head_req, 200).await;

        // 2. /api/client/login and /api/clients/invite return 410 matching Standard Edge.
        for token in ["", primary_token, other_token] {
            let (_, body) = run(
                &f.public,
                req("/api/client/login", token, Some(json!({"code":"x"}))),
                410,
            )
            .await;
            assert_eq!(body["error"], "请使用 NexorAI 账号登录");
        }
        for token in [primary_token, other_token] {
            let (_, body) = run(
                &f.public,
                req("/api/clients/invite", token, Some(json!({}))),
                410,
            )
            .await;
            assert_eq!(body["error"], "请在其他设备使用同一账号登录");
        }

        // 3. Per-account profile, nickname rename, quota isolation, /api/auth/status, /api/session, and /api/state userProfile.
        let (_, p0) = run(
            &f.public,
            req("/api/user/profile", primary_token, None),
            200,
        )
        .await;
        let (_, o0) = run(&f.public, req("/api/user/profile", other_token, None), 200).await;
        assert_eq!(p0["isCustom"], false);
        assert_eq!(o0["isCustom"], false);

        let (_, p1) = run(
            &f.public,
            req(
                "/api/user/nickname",
                primary_token,
                Some(json!({"nickname": "主号新昵称"})),
            ),
            200,
        )
        .await;
        assert_eq!(p1["nickname"], "主号新昵称");
        assert_eq!(p1["isCustom"], true);
        assert_eq!(p1["quota"]["used"], 1);

        let (_, o1) = run(
            &f.public,
            req(
                "/api/user/nickname",
                other_token,
                Some(json!({"nickname": "副号新昵称"})),
            ),
            200,
        )
        .await;
        assert_eq!(o1["nickname"], "副号新昵称");
        assert_eq!(o1["isCustom"], true);
        assert_eq!(o1["quota"]["used"], 1);

        let (_, p_after) = run(
            &f.public,
            req("/api/user/profile", primary_token, None),
            200,
        )
        .await;
        let (_, o_after) = run(&f.public, req("/api/user/profile", other_token, None), 200).await;
        assert_eq!(p_after["nickname"], "主号新昵称");
        assert_eq!(p_after["quota"]["used"], 1);
        assert_eq!(o_after["nickname"], "副号新昵称");
        assert_eq!(o_after["quota"]["used"], 1);

        for path in ["/api/auth/status", "/api/session"] {
            let (_, st_p) = run(&f.public, req(path, primary_token, None), 200).await;
            assert_eq!(st_p["account"]["nickname"], "主号新昵称");
            assert_eq!(st_p["account"]["nicknameIsCustom"], true);
            assert_eq!(st_p["account"]["nicknameVersion"], p_after["version"]);
            assert_eq!(st_p["account"]["nicknameQuota"]["used"], 1);
            assert_eq!(st_p["account"]["needsNickname"], false);

            let (_, st_o) = run(&f.public, req(path, other_token, None), 200).await;
            assert_eq!(st_o["account"]["nickname"], "副号新昵称");
            assert_eq!(st_o["account"]["nicknameIsCustom"], true);
            assert_eq!(st_o["account"]["nicknameVersion"], o_after["version"]);
            assert_eq!(st_o["account"]["nicknameQuota"]["used"], 1);
            assert_eq!(st_o["account"]["needsNickname"], false);
        }

        let (_, state_p) = run(&f.public, req("/api/state", primary_token, None), 200).await;
        assert_eq!(state_p["wid"], json!(f.g.network.primary));
        assert_eq!(state_p["userProfile"]["nickname"], "主号新昵称");
        assert_eq!(state_p["userProfile"]["isCustom"], true);

        let (_, state_o) = run(&f.public, req("/api/state", other_token, None), 200).await;
        assert_eq!(state_o["wid"], json!(other));
        assert_eq!(state_o["userProfile"]["nickname"], "副号新昵称");
        assert_eq!(state_o["userProfile"]["isCustom"], true);

        // 4. /api/account/methods & /api/account/link/{start,poll,confirm} with cross-account ticket isolation.
        let (_, methods) = run(
            &f.public,
            req("/api/account/methods", other_token, Some(json!({}))),
            200,
        )
        .await;
        assert_eq!(methods["canBind"], true);

        let (_, started_primary) = run(
            &f.public,
            req(
                "/api/account/link/start",
                primary_token,
                Some(json!({"provider":"google","password":"secret"})),
            ),
            200,
        )
        .await;
        let ticket_primary = started_primary["ticket"].as_str().unwrap();

        let (_, started_other) = run(
            &f.public,
            req(
                "/api/account/link/start",
                other_token,
                Some(json!({"provider":"google","password":"secret"})),
            ),
            200,
        )
        .await;
        let ticket_other = started_other["ticket"].as_str().unwrap();
        assert_ne!(ticket_primary, ticket_other);

        let (_, polled) = run(
            &f.public,
            req(
                "/api/account/link/poll",
                other_token,
                Some(json!({"ticket": ticket_other})),
            ),
            200,
        )
        .await;
        assert_eq!(polled["status"], "pending");

        // Primary cannot confirm other's link ticket.
        run(
            &f.public,
            req(
                "/api/account/link/confirm",
                primary_token,
                Some(json!({"ticket": ticket_other})),
            ),
            410,
        )
        .await;

        let (_, confirmed) = run(
            &f.public,
            req(
                "/api/account/link/confirm",
                other_token,
                Some(json!({"ticket": ticket_other})),
            ),
            200,
        )
        .await;
        assert_eq!(confirmed["status"], "linked");

        // 5. /api/account/delete: bad confirm -> 400; primary -> 403; non-primary -> 503 (never 403 primary or 404).
        run(
            &f.public,
            req(
                "/api/account/delete",
                primary_token,
                Some(json!({"confirm":"NO"})),
            ),
            400,
        )
        .await;
        let (_, del_primary) = run(
            &f.public,
            req(
                "/api/account/delete",
                primary_token,
                Some(json!({"confirm":"DELETE"})),
            ),
            403,
        )
        .await;
        assert!(del_primary["error"].as_str().unwrap().contains("主账号"));

        let (_, del_other) = run(
            &f.public,
            req(
                "/api/account/delete",
                other_token,
                Some(json!({"confirm":"DELETE"})),
            ),
            503,
        )
        .await;
        assert!(!del_other["error"].as_str().unwrap().contains("主账号"));
    })
    .await;
}
