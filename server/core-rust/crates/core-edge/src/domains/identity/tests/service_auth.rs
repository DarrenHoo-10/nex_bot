use super::*;
use core_domain::{domains::wecom::Inventory, ports::Authorize};
use core_wire::{internal::RouteEnvelope, public::RouteId};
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
