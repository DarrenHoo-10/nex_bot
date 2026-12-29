use super::*;
use axum::{Json, Router, extract::Request};
use core_domain::domains::identity::Proof;
use core_wire::internal::RouteEnvelope;
use serde_json::json;

#[test]
fn refuses_remote_management_before_opening_key_files() {
    for addr in ["192.0.2.1:9000", "127.0.0.1:0"] {
        assert!(matches!(
            Endpoint::new(addr.parse().unwrap(), Path::new("missing"), 1, "accounts"),
            Err(Error::Config)
        ));
    }
}

#[tokio::test]
async fn signs_fresh_empty_lists_and_binds_projection_bytes() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = Endpoint {
        listen: listener.local_addr().unwrap(),
        key: Key::new(&[1; 32]).unwrap(),
        epoch: 7,
        collection: "accounts",
    };
    let id = Uuid::new_v4();
    let handler = move |req: Request| async move {
        let h = req.headers();
        assert!(!h.contains_key("cookie") && !h.contains_key("authorization"));
        let proof = Proof::decode(
            h[ENVELOPE].to_str().unwrap(),
            h[SIGNATURE].to_str().unwrap(),
        )
        .unwrap();
        let env: RouteEnvelope = serde_json::from_slice(proof.signed().raw).unwrap();
        let list = req.method() == "GET";
        let path = req.uri().path();
        assert_eq!(env.route, format!("{} {path}", req.method()));
        let wid = if list { Uuid::nil() } else { id };
        Key::new(&[1; 32])
            .unwrap()
            .verify(
                proof.signed(),
                &env,
                RouteTarget {
                    wid,
                    target: Target::Workspace,
                },
                if list { 0 } else { 7 },
                path,
            )
            .unwrap();
        let data = axum::body::to_bytes(req.into_body(), 100).await.unwrap();
        if list {
            assert!(data.is_empty());
        } else {
            assert_eq!(data, "sealed bytes");
            assert!(env.nonce.contains(&format!("~{}.", hex(&sha(&data)))));
        }
        Json(json!({"accounts":[env.nonce]}))
    };
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().fallback(handler))
            .await
            .unwrap()
    });
    assert_ne!(
        endpoint.list().await.unwrap(),
        endpoint.list().await.unwrap()
    );
    endpoint
        .send(id, "stage", "sealed bytes".into())
        .await
        .unwrap();
    server.abort();
}

#[test]
fn receipt_and_snapshot_checks_fail_closed() {
    let mut c:Config=serde_json::from_value(json!({"accountWid":Uuid::new_v4(),"accountSha256":"b".repeat(64),"primary":true,
        "edgeAdminListen":"127.0.0.1:1","edgeAdminKey":"none","edgeCutEpoch":1,
        "serviceAdminListen":"127.0.0.1:2","serviceAdminKey":"none","workspaceEpoch":1,
        "edgeRoot":"none","edgeIndex":"none","nodeRoot":"none",
        "frozen":{"path":std::env::temp_dir().join(Uuid::new_v4().to_string()),"sha256":"c".repeat(64),"atMs":1}
    })).unwrap();
    assert!(matches!(c.verified(), Err(Error::Evidence)));
    let snapshot = c.frozen.take().unwrap();
    assert!(matches!(c.projection(&snapshot), Err(Error::Snapshot)));
}
