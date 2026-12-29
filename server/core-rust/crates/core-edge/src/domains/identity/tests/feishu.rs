use super::*;
use crate::composition::feishu::SharedFeishu;
use core_domain::domains::shared_feishu::Link;
use core_wire::internal::RouteTarget;

fn scan_config(target: RouteTarget) -> SharedFeishu {
    SharedFeishu {
        link: Link::new(target, 1, key(11), key(12), "127.0.0.1:1").unwrap(),
    }
}

#[tokio::test]
async fn only_the_primary_workspace_can_register_private_scans() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let target = f.g.network.main();
        let (_, private) = f.g.clone().install(CancellationToken::new());
        let peer = RouteTarget {
            wid: sqlx::query_scalar("SELECT wid FROM control.workspace WHERE legacy_key='legacy'")
                .fetch_one(&db.admin)
                .await
                .unwrap(),
            target: core_wire::internal::Target::Legacy,
        };
        assert!(
            private
                .clone()
                .with_shared_feishu(Arc::new(scan_config(peer)))
                .is_err()
        );
        assert!(Link::new(target, 1, key(11), key(11), "127.0.0.1:1").is_err());
        let mut stale = scan_config(target);
        stale.link.epoch += 1;
        assert!(private.clone().with_shared_feishu(Arc::new(stale)).is_err());
        let cfg = Arc::new(scan_config(target));
        let (listener, addr) = socket().await;
        let server = serve(
            listener,
            crate::internal_router(private.with_shared_feishu(cfg).unwrap()),
        );
        let link = Link::new(target, 1, key(12), key(11), &addr.to_string()).unwrap();
        let scan = core_wire::domains::shared_feishu::ScanRoute {
            digest: core_domain::legacy_digest::hash("synthetic-scan"),
            expires: now() + 60_000,
        };
        assert_eq!(
            link.post::<_, Value>(core_wire::domains::shared_feishu::REGISTER_SCAN, &scan)
                .await
                .unwrap()["ok"],
            true
        );
        assert_eq!(
            f.g.read()
                .await
                .unwrap()
                .resource_route("feishu_scan", &scan.digest)
                .await
                .unwrap()
                .destination,
            target
        );
        server.abort();
    })
    .await
}

async fn scan_clock(db: Database, offset: i64) {
    use core_wire::domains::shared_feishu::{REGISTER_SCAN, ScanRoute};
    let f = fixture(&db).await;
    let target = f.g.network.main();
    let (_, private) = f.g.clone().install(CancellationToken::new());
    let (listener, addr) = socket().await;
    let server = serve(
        listener,
        crate::internal_router(
            private
                .with_shared_feishu(Arc::new(scan_config(target)))
                .unwrap(),
        ),
    );
    let link = Link::new(target, 1, key(12), key(11), &addr.to_string()).unwrap();
    let start = now();
    let mut scan = ScanRoute {
        digest: "a".repeat(64),
        expires: start + 900_000 + offset,
    };
    assert_eq!(
        link.post::<_, Value>(REGISTER_SCAN, &scan).await.unwrap()["ok"],
        true
    );
    let expires:i64=sqlx::query_scalar("SELECT (extract(epoch FROM expires_at)*1000)::bigint FROM control.route WHERE kind='feishu_scan' AND digest=decode($1,'hex')").bind(&scan.digest).fetch_one(&db.admin).await.unwrap();
    assert!(expires <= now() + 900_000);
    if offset < 0 {
        assert_eq!(expires, scan.expires)
    } else {
        assert!(expires >= start + 900_000 && expires < scan.expires)
    }
    scan.digest = "B".repeat(64);
    assert!(link.post::<_, Value>(REGISTER_SCAN, &scan).await.is_err());
    scan.digest = "c".repeat(64);
    for expires in [now() - 1, now() + 940_000] {
        scan.expires = expires;
        assert!(link.post::<_, Value>(REGISTER_SCAN, &scan).await.is_err());
    }
    server.abort();
}
#[tokio::test]
async fn scan_accepts_a_workspace_clock_ahead_but_caps_the_route() {
    isolated(|db| scan_clock(db, 20_000)).await
}
#[tokio::test]
async fn scan_preserves_the_expiry_from_a_workspace_clock_behind() {
    isolated(|db| scan_clock(db, -20_000)).await
}
