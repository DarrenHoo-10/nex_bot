use crate::domains::{finance::channel_gateway, identity::job_context};
use axum::{body::Body, http::Request};
use core_domain::domains::{
    finance::internal::{WECOM, digest},
    identity::{Key, envelope},
};
use core_store::postgres::fixture::{call, isolated};
use core_wire::{
    domains::identity::{ENVELOPE, SIGNATURE},
    internal::{RouteTarget, Target},
};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;
use uuid::Uuid;

#[tokio::test]
async fn registry_query_does_not_activate_an_unclaimed_edge() {
    isolated(|db| async move {
        let dir = std::env::temp_dir().join(format!("registry-{}", Uuid::new_v4()));
        let builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        let mut builder = builder;
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&dir).unwrap();
        let primary =
            sqlx::query_scalar("SELECT wid FROM control.workspace WHERE legacy_key='two'")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        let store = db.edge_store().await;
        let ctx = job_context(db.wid, 1, &call()).await.unwrap();
        let gateway = channel_gateway(
            store.clone(),
            ctx.clone(),
            primary,
            db.cut,
            "127.0.0.1:1".parse().unwrap(),
            &dir,
        );
        let (_, state) = gateway.install(CancellationToken::new());
        let router = crate::internal_router(state);
        let body = r#"{"action":"verified"}"#;
        let mut env = envelope(
            RouteTarget {
                wid: primary,
                target: Target::Workspace,
            },
            1,
            Uuid::new_v4(),
            None,
            format!("POST {WECOM}"),
            WECOM,
        )
        .unwrap();
        let (salt, path) = env.nonce.split_once('.').unwrap();
        env.nonce = format!("{salt}~service~{}.{path}", digest(body.as_bytes()));
        let (raw, sig) = Key::new(&[3; 32]).unwrap().sign(&env).unwrap().encode();
        let query = || {
            router.clone().oneshot(
                Request::post(WECOM)
                    .header("content-type", "application/json")
                    .header(ENVELOPE, &raw)
                    .header(SIGNATURE, &sig)
                    .body(Body::from(body))
                    .unwrap(),
            )
        };
        assert_eq!(query().await.unwrap().status(), 503);
        let unclaimed: bool =
            sqlx::query_scalar("SELECT owner_boot IS NULL FROM control.authority WHERE wid=$1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert!(unclaimed);
        // Startup, not a request, grants write authority. The busy request
        // did not consume its nonce. The successful query may run only once.
        ctx.claim(&store, &call()).await.unwrap();
        assert_eq!(query().await.unwrap().status(), 200);
        assert!(!query().await.unwrap().status().is_success());
        drop(router);
        std::fs::remove_dir_all(dir).unwrap();
    })
    .await;
}
