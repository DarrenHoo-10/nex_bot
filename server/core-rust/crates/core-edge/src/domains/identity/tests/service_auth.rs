use super::*;
use core_domain::{domains::wecom::Inventory, ports::Authorize};
use core_wire::{domains::identity::COLLECTOR_OWNER, internal::RouteEnvelope, public::RouteId};
use std::collections::{BTreeMap, BTreeSet};

const BIND: &str = "/internal/push/bind";
const CURRENT: &str = "/internal/push/check";
const REGISTRY: &str = "/internal/wecom/registry";

fn signed(g: &Gateway, path: &str, role: &str, data: &Value) -> RouteEnvelope {
    let mut e = envelope(
        g.network.main(),
        g.network.epoch,
        Uuid::new_v4(),
        None,
        format!("POST {path}"),
        path,
    )
    .unwrap();
    let (salt, uri) = e.nonce.split_once('.').unwrap();
    e.nonce = format!("{salt}~{role}~{}.{uri}", hash(&data.to_string()));
    e
}
fn request(path: &str, e: &RouteEnvelope, body: &Value) -> Request {
    let (raw, sig) = key(3).sign(e).unwrap().encode();
    HttpRequest::post(path)
        .header(ENVELOPE, raw)
        .header(SIGNATURE, sig)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}
fn binding(wid: Uuid) -> Value {
    json!({"target":wid,"version":Uuid::new_v4(),"hashes":[hash("local-device")]})
}

fn from_account(g: &Gateway, wid: Uuid, path: &str, role: &str, data: &Value) -> Request {
    let mut e = signed(g, path, role, data);
    e.wid = wid;
    request(path, &e, data)
}

#[tokio::test]
async fn unified_services_require_the_active_sender_and_its_own_target() {
    isolated(|db| async move {
        let (f, other) = super::unified_edge::setup(&db, None).await;
        let primary = f.auth.wid;
        let sender = |path, role, body: &Value| from_account(&f.g, other, path, role, body);
        let query = json!({"target":other});
        let owner = || sender(COLLECTOR_OWNER, "collector", &query);
        let (_, result) = run(&f.private, owner(), 200).await;
        assert_eq!(result["owner"], json!({"subject":"new","display":null}));
        run(
            &f.private,
            sender(COLLECTOR_OWNER, "collector", &json!({"target":primary})),
            403,
        )
        .await;

        let b = binding(other);
        run(&f.private, sender(BIND, "push", &binding(primary)), 403).await;
        run(&f.private, sender(BIND, "push", &b), 200).await;
        assert_eq!(
            run(&f.private, sender(CURRENT, "push", &b), 200).await.1["current"],
            true
        );
        run(
            &f.private,
            from_account(&f.g, primary, CURRENT, "push", &b),
            403,
        )
        .await;
        run(
            &f.private,
            from_account(&f.g, Uuid::new_v4(), CURRENT, "push", &b),
            503,
        )
        .await;
        for state in [AccountRouteState::Draining, AccountRouteState::Disabled] {
            let mut tx = f.g.write(&call()).await.unwrap();
            tx.set_account_route_state(other, state).await.unwrap();
            tx.commit().await.unwrap();
            run(&f.private, owner(), 503).await;
            run(&f.private, sender(CURRENT, "push", &b), 503).await;
        }
    })
    .await
}

#[tokio::test]
async fn native_unified_registry_enrolls_each_sender_without_resetting_other_bots() {
    isolated(|db| async move {
        let (f, other) = super::unified_edge::setup(&db, None).await;
        let op = |wid, action: &str, bot: &str| {
            from_account(
                &f.g,
                wid,
                REGISTRY,
                "wecom",
                &json!({
                    "action":action, "botId":bot, "connectorId":"same", "target":f.auth.wid
                }),
            )
        };
        for (wid, bot) in [(other, "second"), (f.auth.wid, "first")] {
            for action in ["claim", "verify", "held"] {
                run(&f.private, op(wid, action, bot), 200).await;
            }
        }
        for (wid, bot) in [(other, "second"), (f.auth.wid, "first")] {
            let (_, answer) = run(&f.private, op(wid, "verified", bot), 200).await;
            assert_eq!(answer["items"], json!([[bot, "same"]]));
        }
        run(&f.private, op(f.auth.wid, "claim", "second"), 400).await;
    })
    .await
}

#[tokio::test]
async fn unified_scan_registers_only_the_signing_workspace() {
    use crate::composition::feishu::SharedFeishu;
    use core_domain::domains::shared_feishu::{Link, sign};
    use core_wire::domains::shared_feishu::{REGISTER_SCAN, ScanRoute};
    isolated(|db| async move {
        let (f, other) = super::unified_edge::setup(&db, None).await;
        let mut target = f.g.network.main();
        let link = Link::new(target, 1, key(1), key(3), "127.0.0.1:1").unwrap();
        let (_, internal) = f.g.clone().install(CancellationToken::new());
        let router = crate::internal_router(
            internal
                .with_shared_feishu(Arc::new(SharedFeishu { link }))
                .unwrap(),
        );
        target.wid = other;
        let scan = ScanRoute {
            digest: hash("private-scan"),
            expires: now() + 60_000,
        };
        let packet = sign(&key(3), target, 1, REGISTER_SCAN, &scan).unwrap();
        let post = |packet| {
            HttpRequest::post(REGISTER_SCAN)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(packet).unwrap()))
                .unwrap()
        };
        run(&router, post(&packet), 200).await;
        assert_eq!(
            f.g.read()
                .await
                .unwrap()
                .lookup_account_resource("feishu_scan", &scan.digest)
                .await
                .unwrap()
                .unwrap()
                .account_wid,
            other
        );
        let mut tx = f.g.write(&call()).await.unwrap();
        tx.set_account_route_state(other, AccountRouteState::Disabled)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let denied = sign(&key(3), target, 1, REGISTER_SCAN, &scan).unwrap();
        run(&router, post(&denied), 403).await;
    })
    .await
}

#[tokio::test]
async fn unified_directory_uses_the_signed_account_for_overlapping_client_ids() {
    isolated(|db| async move {
        let (f, other) = super::unified_edge::setup(&db, None).await;
        let mut tx = f.g.write(&call()).await.unwrap();
        for (wid, subject, digit) in [(f.auth.wid, "one", "1"), (other, "new", "4")] {
            let upstream = Upstream {
                cookie: format!("nexbot_{}", digit.repeat(64)),
                csrf: "csrf".into(),
                display_name: subject.into(),
                email: None,
                subject: subject.into(),
                expires_at: now() + MONTH,
                is_internal: false,
            };
            tx.issue_account_session(
                wid,
                IssueAccountSession {
                    issuer: &f.g.provider.base,
                    upstream: &upstream,
                    vault: &f.g.vault,
                    session_id: "same",
                    token_hash: &hash(subject),
                    workspace_id: "personal",
                    user_id: "local-owner",
                    external_identity_id: subject,
                    expires_at: now() + MONTH,
                    client: Some(AccountClient {
                        name: subject,
                        last_seen_at: now(),
                        client_instance_hash: None,
                    }),
                },
            )
            .await
            .unwrap();
        }
        tx.commit().await.unwrap();
        let command = |op| {
            let data = serde_json::to_value(op).unwrap();
            let mut e = signed(&f.g, DIRECTORY, "directory", &data);
            e.wid = other;
            e.session_id = Some("same".into());
            e.session_version = Some(1);
            request(DIRECTORY, &e, &data)
        };
        let rename = DirectoryOp::Rename {
            session: Some("same".into()),
            machine: None,
            name: "Laptop".into(),
        };
        assert_eq!(
            run(&f.private, command(rename), 200).await.1["name"],
            "Laptop"
        );
        assert_eq!(
            run(&f.private, command(DirectoryOp::Offline), 200).await.1["offline"],
            json!([{"deviceId":other,"sessionId":null}])
        );
        let mut read = f.g.read().await.unwrap();
        assert_eq!(read.account_clients(other).await.unwrap()[0].name, "Laptop");
        assert_eq!(
            read.account_clients(f.auth.wid).await.unwrap()[0].name,
            "one"
        );
    })
    .await
}

#[tokio::test]
async fn push_grant_is_bound_to_sender_body_and_one_request() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        assert_ne!(db.wid, f.auth.wid);
        let b = binding(f.auth.wid);
        let check = || request(CURRENT, &signed(&f.g, CURRENT, "push", &b), &b);
        let (_, before) = run(&f.private, check(), 200).await;
        assert_eq!(before["current"], false);
        let other = binding(db.wid);
        run(
            &f.private,
            request(BIND, &signed(&f.g, BIND, "push", &other), &other),
            403,
        )
        .await;
        let altered = binding(f.auth.wid);
        run(
            &f.private,
            request(BIND, &signed(&f.g, BIND, "push", &altered), &b),
            403,
        )
        .await;
        assert_eq!(run(&f.private, check(), 200).await.1["current"], false);
        let proof = signed(&f.g, BIND, "push", &b);
        assert_eq!(
            run(&f.private, request(BIND, &proof, &b), 200).await.1["current"],
            true
        );
        run(&f.private, request(BIND, &proof, &b), 503).await;
        assert_eq!(run(&f.private, check(), 200).await.1["current"], true);
    })
    .await;
}

#[tokio::test]
async fn registry_uses_verified_peer_on_edge_transactions() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let primary = f.auth.wid;
        let inventory = Inventory {
            cut_id: db.cut,
            cut_epoch: 1,
            accounts: BTreeMap::from([(primary, vec![])]),
        };
        f.g.write(&call())
            .await
            .unwrap()
            .install_wecom_inventory(&BTreeSet::from([primary]), &inventory)
            .await
            .unwrap();
        // An extra target supplied in the payload cannot select the edge.
        let op = |action: &str| {
            json!({
                "action": action, "botId": "local-bot",
                "connectorId": "local-app", "target": db.wid
            })
        };
        let request_for = |v: &Value| request(REGISTRY, &signed(&f.g, REGISTRY, "wecom", v), v);
        let mut changed = request_for(&op("verified"));
        *changed.body_mut() = Body::from(op("claim").to_string());
        run(&f.private, changed, 403).await;
        for action in ["claim", "verify", "held"] {
            let (_, result) = run(&f.private, request_for(&op(action)), 200).await;
            assert_eq!(result["ok"], true);
        }
        let (_, answer) = run(&f.private, request_for(&op("verified")), 200).await;
        assert_eq!(answer["items"], json!([["local-bot", "local-app"]]));
        let mut tx = f.g.read().await.unwrap();
        assert!(tx.wecom_verified(db.wid, "").await.unwrap().is_empty());
    })
    .await;
}

#[tokio::test]
async fn valid_signature_with_wrong_service_identity_is_denied_before_dispatch() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let b = binding(f.auth.wid);
        for (path, role) in [
            (BIND, "wecom"),
            (CURRENT, "wecom"),
            (REGISTRY, "push"),
            (COLLECTOR_OWNER, "push"),
            (COLLECTOR_OWNER, "wecom"),
            (BIND, "collector"),
            (REGISTRY, "collector"),
            (BIND, "directory"),
            (DIRECTORY, "push"),
            (CHECK, "wecom"),
            (BIND, "other"),
            (REGISTRY, "push~wecom"),
        ] {
            let body = if path == REGISTRY {
                json!({"action":"verified"})
            } else {
                b.clone()
            };
            let proof = signed(&f.g, path, role, &body);
            run(&f.private, request(path, &proof, &body), 503).await;
        }
        let mut switched = signed(&f.g, CHECK, "wecom", &b);
        switched.session_id = Some("s".into());
        switched.session_version = Some(9);
        run(&f.private, request(CHECK, &switched, &b), 503).await;
        let mut e = signed(&f.g, BIND, "push", &b);
        e.session_id = Some("s".into());
        e.session_version = Some(9);
        run(&f.private, request(BIND, &e, &b), 503).await;
        let mut stale = signed(&f.g, BIND, "push", &b);
        stale.cut_epoch += 1;
        run(&f.private, request(BIND, &stale, &b), 503).await;
        let mut other = signed(&f.g, BIND, "push", &b);
        other.wid = db.wid;
        run(&f.private, request(BIND, &other, &b), 503).await;
        let e = signed(&f.g, BIND, "push", &b);
        run(&f.private, request(CURRENT, &e, &b), 503).await;
        run(&f.private, request("/internal/push/bind?q=1", &e, &b), 503).await;
        let mut with_cookie = request(BIND, &e, &b);
        with_cookie
            .headers_mut()
            .insert("cookie", "nex=fixture".parse().unwrap());
        run(&f.private, with_cookie, 503).await;
        assert!(
            !f.g.read()
                .await
                .unwrap()
                .current_push_binding(&serde_json::from_value(b.clone()).unwrap())
                .await
                .unwrap()
        );
        // Exercise the verifier directly as well. An unregistered service
        // endpoint must not fall back to the regular session check.
        let unknown = "/internal/push/list";
        let e = signed(&f.g, unknown, "push", &b);
        let proof = key(3).sign(&e).unwrap();
        assert!(
            InternalAuth(f.g.clone())
                .check(proof.signed(), "POST", RouteId(unknown), &call())
                .await
                .is_err()
        );
    })
    .await;
}

#[tokio::test]
async fn service_nonce_does_not_activate_a_cold_edge() {
    isolated(|db| async move {
        let primary: Uuid =
            sqlx::query_scalar("SELECT wid FROM control.workspace WHERE legacy_key='two'")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        let backend = |b| {
            Backend::new(
                Endpoint::Loopback(SocketAddr::from(([127, 0, 0, 1], 1))),
                key(b),
                1,
            )
            .unwrap()
        };
        let network = Network::new(
            primary,
            1,
            Default::default(),
            backend(1),
            backend(2),
            key(3),
            &[],
        )
        .unwrap();
        let g = Arc::new(
            Gateway::new(
                db.edge_store().await,
                job_context(db.wid, 1, &call()).await.unwrap(),
                network,
                ProviderClient::new(None).unwrap(),
                Vault::new(&[4; 32], None).unwrap(),
                ("core", "https://example.org"),
                Bindings {
                    events: Arc::new(Dependencies),
                    legacy: Arc::new(Dependencies),
                    devices: Arc::new(Dependencies),
                    protection: ProtectionLog::memory(db.cut, db.wid),
                    index_key: key(5),
                },
            )
            .unwrap(),
        );
        let (_, private) = g.clone().install(CancellationToken::new());
        let router = crate::internal_router(private);
        for (path, role, data) in [
            (CURRENT, "push", binding(primary)),
            (REGISTRY, "wecom", json!({"action":"verified"})),
        ] {
            run(
                &router,
                request(path, &signed(&g, path, role, &data), &data),
                503,
            )
            .await;
        }
        let cold: bool =
            sqlx::query_scalar("SELECT owner_boot IS NULL FROM control.authority WHERE wid=$1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert!(cold);
    })
    .await;
}

#[tokio::test]
async fn workspace_push_client_verifies_global_binding_and_replacement() {
    use core_domain::domains::sync_push::Directory as _;
    use core_wire::domains::sync_push::Binding;
    isolated(|db| async move {
        let f = fixture(&db).await;
        let mut b: Binding = serde_json::from_value(binding(f.auth.wid)).unwrap();
        assert!(!f.auth.current(&b, &call()).await.unwrap());
        f.auth.bind(&b, &call()).await.unwrap();
        assert!(f.auth.current(&b, &call()).await.unwrap());
        let old = b.clone();
        b.version = Uuid::new_v4();
        f.auth.bind(&b, &call()).await.unwrap();
        assert!(!f.auth.current(&old, &call()).await.unwrap());
        // A stale delivery check must not transfer ownership back. Verify
        // directly through G rather than trusting the client's next reply.
        let mut read = f.g.read().await.unwrap();
        assert!(read.current_push_binding(&b).await.unwrap());
        assert!(!read.current_push_binding(&old).await.unwrap());
        drop(read);
        b.target = db.wid;
        assert_eq!(f.auth.bind(&b, &call()).await, Err(CoreError::Forbidden));
        assert_eq!(f.auth.current(&b, &call()).await, Err(CoreError::Forbidden));
        b.target = f.auth.wid;
        assert!(f.auth.current(&b, &call()).await.unwrap());
        let cancelled = call();
        cancelled.cancel.cancel();
        assert_eq!(f.auth.current(&b, &cancelled).await, Err(CoreError::Busy));
        assert_eq!(f.auth.bind(&old, &cancelled).await, Err(CoreError::Busy));
        assert!(f.auth.current(&b, &call()).await.unwrap());
    })
    .await
}

#[tokio::test]
async fn registry_endpoint_serves_verified_pages_and_checks_ownership() {
    use core_domain::domains::wecom::{DUPLICATE, Registration};
    isolated(|db| async move {
        let f = fixture(&db).await;
        let wid = f.auth.wid;
        let items = (0..65)
            .map(|n| Registration {
                bot: format!("bot-{n:03}-{}", "a".repeat(90)),
                connector: format!("config-{n:03}"),
                created_at: 1,
                verified: true,
            })
            .collect();
        let inventory = Inventory {
            cut_id: db.cut,
            cut_epoch: 1,
            accounts: BTreeMap::from([(wid, items)]),
        };
        f.g.write(&call())
            .await
            .unwrap()
            .install_wecom_inventory(&BTreeSet::from([wid]), &inventory)
            .await
            .unwrap();
        let query = |body: Value| request(REGISTRY, &signed(&f.g, REGISTRY, "wecom", &body), &body);
        let verified = |after: &str| query(json!({"action":"verified","after":after}));
        let (_, first) = run(&f.private, verified(""), 200).await;
        let page = first["items"].as_array().unwrap();
        assert_eq!(page.len(), 64);
        let (_, last) = run(&f.private, verified(page[63][0].as_str().unwrap()), 200).await;
        assert_eq!(last["items"].as_array().unwrap().len(), 1);
        let op =
            |action: &str, id: &str| query(json!({"action":action,"botId":"z","connectorId":id}));
        run(&f.private, op("unknown", "app"), 400).await;
        for action in ["available", "claim", "verify", "held"] {
            run(&f.private, op(action, "app"), 200).await;
        }
        let (_, conflict) = run(&f.private, op("available", "other"), 400).await;
        assert_eq!(conflict["error"], DUPLICATE);
        assert_eq!(
            run(&f.private, verified("y"), 200).await.1["items"],
            json!([["z", "app"]])
        );
        run(&f.private, op("release", "app"), 200).await;
        assert_eq!(
            run(&f.private, verified("y"), 200).await.1["items"],
            json!([])
        );
    })
    .await
}

#[tokio::test]
async fn collector_only_reads_the_connected_primary_owner() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let wid = f.auth.wid;
        let req = |v: &Value| {
            request(
                COLLECTOR_OWNER,
                &signed(&f.g, COLLECTOR_OWNER, "collector", v),
                v,
            )
        };
        run(&f.private, req(&json!({"target": db.wid})), 403).await;
        run(
            &f.private,
            req(&json!({"target":wid,"subject":"other"})),
            403,
        )
        .await;
        let owner = f.auth.collector_owner(&call()).await.unwrap().unwrap();
        assert_eq!(owner.subject, "one");
        let proof = signed(&f.g, COLLECTOR_OWNER, "collector", &json!({"target":wid}));
        let query = || request(COLLECTOR_OWNER, &proof, &json!({"target":wid}));
        run(&f.private, query(), 200).await;
        run(&f.private, query(), 503).await;
        let fence = f.g.ctx.claim(&f.g.store, &call()).await.unwrap();
        db.seed(
            &f.g.store,
            &f.g.ctx,
            &fence,
            "UPDATE control.identity_provider SET connected=false WHERE wid=app.current_wid()",
        )
        .await;
        assert!(f.auth.collector_owner(&call()).await.unwrap().is_none());
    })
    .await
}

#[tokio::test]
async fn workspace_registry_client_checks_ownership_and_reads_full_pages() {
    use core_domain::domains::wecom::{DUPLICATE, Registration, Registry as _, expired, invalid};
    isolated(|db| async move {
        let f = fixture(&db).await;
        let wid = f.auth.wid;
        let mut items: Vec<Registration> = (0..65)
            .map(|n| Registration {
                bot: format!("bot-{n:03}-{}", "a".repeat(90)),
                connector: format!("config-{n:03}"),
                created_at: 1,
                verified: true,
            })
            .collect();
        // Include an already-expired cutover provisional registration (pinned on fence, skipped in registry).
        items.push(Registration {
            bot: "exp-cutover-bot".into(),
            connector: "exp-cutover-app".into(),
            created_at: 1,
            verified: false,
        });
        let inventory = Inventory {
            cut_id: db.cut,
            cut_epoch: 1,
            accounts: BTreeMap::from([(wid, items)]),
        };
        f.g.write(&call())
            .await
            .unwrap()
            .install_wecom_inventory(&BTreeSet::from([wid]), &inventory)
            .await
            .unwrap();
        let page = f.auth.verified(wid, "").await.unwrap();
        assert_eq!(page.len(), 64);
        assert_eq!(f.auth.verified(wid, &page[63].0).await.unwrap().len(), 1);
        assert_eq!(f.auth.verified(db.wid, "").await, Err(CoreError::Forbidden));
        assert_eq!(
            f.auth.update(db.wid, "claim", "z", "app").await,
            Err(CoreError::Forbidden)
        );
        assert_eq!(
            f.auth.update(wid, "unknown", "z", "app").await,
            Err(CoreError::Invalid)
        );
        for action in ["available", "claim", "verify", "held"] {
            f.auth.update(wid, action, "z", "app").await.unwrap();
        }
        assert_eq!(
            f.auth.update(wid, "available", "z", "other").await,
            Err(invalid(DUPLICATE))
        );
        assert_eq!(
            f.auth.verified(wid, "y").await.unwrap(),
            [("z".into(), "app".into())]
        );
        f.auth.update(wid, "release", "z", "app").await.unwrap();
        assert!(f.auth.verified(wid, "y").await.unwrap().is_empty());

        // Real signed client (`WorkspaceAuth`) AND production `Peer -> SignedEdge -> Endpoint::Registry`
        // MUST both propagate typed `expired()` (400+code) and typed `NotFound` (404+code) without
        // turning them into `Busy` or `DUPLICATE`, while allowing a genuinely new connector entity.
        let peer = core_service::composition::registry_peer(wid, f.auth.clone());
        for client in [
            f.auth.as_ref() as &dyn core_domain::domains::wecom::Registry,
            peer.as_ref(),
        ] {
            assert_eq!(
                client
                    .update(wid, "dial", "exp-cutover-bot", "exp-cutover-app")
                    .await,
                Err(CoreError::NotFound)
            );
            assert_eq!(
                client
                    .update(wid, "available", "exp-cutover-bot", "exp-cutover-app")
                    .await,
                Err(expired())
            );
            assert_eq!(
                client
                    .update(wid, "claim", "exp-cutover-bot", "exp-cutover-app")
                    .await,
                Err(expired())
            );
        }
        // A genuinely new connector UUID for the same BotID succeeds independently through `Peer`.
        peer.update(wid, "available", "exp-cutover-bot", "fresh-app-new")
            .await
            .unwrap();
        peer.update(wid, "claim", "exp-cutover-bot", "fresh-app-new")
            .await
            .unwrap();
        peer.update(wid, "dial", "exp-cutover-bot", "fresh-app-new")
            .await
            .unwrap();
        peer.update(wid, "verify", "exp-cutover-bot", "fresh-app-new")
            .await
            .unwrap();
        assert_eq!(
            peer.update(wid, "available", "exp-cutover-bot", "another-app")
                .await,
            Err(invalid(DUPLICATE))
        );
        peer.update(wid, "release", "exp-cutover-bot", "fresh-app-new")
            .await
            .unwrap();
    })
    .await
}
