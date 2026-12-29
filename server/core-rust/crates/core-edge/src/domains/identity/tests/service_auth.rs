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
