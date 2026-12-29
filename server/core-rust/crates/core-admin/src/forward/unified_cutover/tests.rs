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

#[test]
fn verified_accepts_valid_shared_workspace_proof_and_rejects_tampering() {
    use crate::{
        forward::SourceScope,
        import::commands::forward::SealedScopeProof,
        shared_import::{SHARED_WORKSPACE_PROOF_KIND, SealedSharedWorkspaceProof},
    };

    let base = std::env::temp_dir()
        .canonicalize()
        .unwrap_or_else(|_| std::env::temp_dir());
    let dir = files::Temporary::dir(&base).unwrap();
    let primary_dir = dir.path().join("primary");
    files::directory(&primary_dir).unwrap();

    let cut_id = Uuid::new_v4();
    let app_wid = Uuid::new_v4();
    let batch = Uuid::new_v4();
    let account_sha256 = "a".repeat(64);
    let core_sha256 = "c".repeat(64);
    let core_path = primary_dir.join("core.db");
    let manifest_path = primary_dir.join("manifest.json");
    let proof_path = dir.path().join("shared.sealed.json");

    files::save(&core_path, &json!({"stub": true})).unwrap();
    files::save(
        &manifest_path,
        &json!({
            "cut": cut_id.to_string(),
            "epoch": 3,
            "release": "d".repeat(64),
            "kind": "primary",
            "entries": {
                "core.db": core_sha256,
                "runtime.db": "e".repeat(64),
            },
            "sizes": {
                "core.db": 10,
                "runtime.db": 10,
            }
        }),
    )
    .unwrap();
    let manifest_hash = files::hash(&manifest_path).unwrap();

    let valid_proof = SealedSharedWorkspaceProof {
        kind: SHARED_WORKSPACE_PROOF_KIND.to_owned(),
        source_scope: SourceScope::SubAccount,
        cut_id,
        cut_epoch: 3,
        app_wid,
        workspace_key: account_sha256.clone(),
        database: "nex_shared_prod".to_owned(),
        database_oid: 20001,
        pg_system_id: 987_654_321,
        release: "d".repeat(64),
        primary_proof: SealedScopeProof {
            cut_id,
            cut_epoch: 3,
            wid: app_wid,
            batch,
            snapshot: manifest_hash,
            source_hash: "1".repeat(64),
            prepared_hash: Some("2".repeat(64)),
            tables: 42,
            verified_tables: 42,
            sealed: true,
            mismatches: 0,
            ciphertext: true,
            objects: true,
            projections: true,
            chains: true,
        },
        activated: false,
    };
    files::save(&proof_path, &valid_proof).unwrap();

    let make_config = |sha: &str, wid: Uuid, primary: bool, epoch: u64| -> Config {
        serde_json::from_value(json!({
            "accountWid": wid,
            "accountSha256": account_sha256,
            "primary": primary,
            "edgeAdminListen": "127.0.0.1:1",
            "edgeAdminKey": "none",
            "edgeCutEpoch": 1,
            "serviceAdminListen": "127.0.0.1:2",
            "serviceAdminKey": "none",
            "workspaceEpoch": epoch,
            "edgeRoot": "none",
            "edgeIndex": "none",
            "nodeRoot": "none",
            "frozen": {
                "path": core_path,
                "sha256": sha,
                "atMs": 1_700_000_000_000i64,
            },
            "sealed": proof_path,
        }))
        .unwrap()
    };

    // Valid SubAccount shared-workspace proof passes.
    let cfg = make_config(&core_sha256, app_wid, false, 3);
    assert_eq!(cfg.verified().unwrap().sha256, core_sha256);

    // Tampered core.db sha256, app_wid, primary scope, or workspaceEpoch fails.
    assert!(matches!(
        make_config(&"f".repeat(64), app_wid, false, 3).verified(),
        Err(Error::Evidence)
    ));
    assert!(matches!(
        make_config(&core_sha256, Uuid::new_v4(), false, 3).verified(),
        Err(Error::Evidence)
    ));
    assert!(matches!(
        make_config(&core_sha256, app_wid, true, 3).verified(),
        Err(Error::Evidence)
    ));
    assert!(matches!(
        make_config(&core_sha256, app_wid, false, 4).verified(),
        Err(Error::Evidence)
    ));

    // Tampered proof fields are strictly rejected.
    let mutations: [fn(&mut SealedSharedWorkspaceProof); 15] = [
        |p| p.activated = true,
        |p| p.app_wid = Uuid::new_v4(),
        |p| p.workspace_key = "9".repeat(64),
        |p| p.kind = "dedicated".to_owned(),
        |p| p.primary_proof.mismatches = 1,
        |p| p.primary_proof.sealed = false,
        |p| p.primary_proof.verified_tables = p.primary_proof.tables - 1,
        |p| p.primary_proof.tables = 0,
        |p| p.primary_proof.ciphertext = false,
        |p| p.primary_proof.objects = false,
        |p| p.primary_proof.projections = false,
        |p| p.primary_proof.chains = false,
        |p| p.primary_proof.wid = Uuid::new_v4(),
        |p| p.primary_proof.prepared_hash = None,
        |p| p.primary_proof.snapshot = "0".repeat(64),
    ];
    for mutate in mutations {
        let mut bad = valid_proof.clone();
        mutate(&mut bad);
        files::save(&proof_path, &bad).unwrap();
        assert!(matches!(cfg.verified(), Err(Error::Evidence)));
    }

    // Extra unknown JSON field is rejected by deny_unknown_fields.
    let mut raw = serde_json::to_value(&valid_proof).unwrap();
    raw["extraField"] = json!("sneaky");
    files::save(&proof_path, &raw).unwrap();
    assert!(matches!(cfg.verified(), Err(Error::Evidence)));
}
