use super::*;
use crate::{
    Store, WriteTx,
    postgres::fixture::{Database, call, isolated},
    test_support::workspace,
};
use core_wire::domains::identity::Upstream;

// Observe a real row-lock wait from its holder, rather than guessing how
// long the other connection needs to reach the conflicting statement.
async fn commit_while_blocking(mut tx: PgWrite, waiter: i32) {
    tokio::time::timeout(std::time::Duration::from_millis(500), async {
        loop {
            let blocked: bool =
                sqlx::query_scalar("SELECT pg_backend_pid() = ANY(pg_blocking_pids($1))")
                    .bind(waiter)
                    .fetch_one(tx.connection())
                    .await
                    .unwrap();
            if blocked {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("the competing operation must wait for this login row");
    tx.commit().await.unwrap();
}

async fn race(db: Database, freeze_first: bool) {
    let store = db.edge_store().await;
    let ctx = workspace(db.wid, 1).0;
    let fence = ctx.claim(&store, &call()).await.unwrap();
    db.seed(
        &store,
        &ctx,
        &fence,
        "INSERT INTO control.identity_provider VALUES
             (app.current_wid(),1,'nex-user','https://example.test','Test',NULL,false,1)",
    )
    .await;
    let vault = Vault::new(&[7; 32], None).unwrap();
    let target = Uuid::new_v4();
    let upstream = Upstream {
        cookie: "fixture".into(),
        csrf: "fixture".into(),
        expires_at: now() + MONTH,
        subject: "old".into(),
        display_name: "test".into(),
        email: None,
        is_internal: false,
    };
    let mut p = PendingLogin {
        configuration_valid: true,
        id: Uuid::new_v4().to_string(),
        step: "step".into(),
        kind: "password".into(),
        binding: hash("client"),
        state: None,
        expires: now() + 60_000,
        attempts: 0,
        version: 1,
        secret: serde_json::from_value(serde_json::json!({
            "name":"test","account":"test@example.org","nonce":"test","version":1,"purpose":"login"
        }))
        .unwrap(),
    };
    let mut init = store.write(&ctx, &fence).await.unwrap();
    init.open_login(&p, &vault, "test").await.unwrap();
    init.claim_login(&p, 1).await.unwrap();
    init.commit().await.unwrap();
    p.version += 1;
    p.attempts += 1;

    // Advance only the maintenance cutoff to the exact expiry boundary.
    // The issuer already observed the original pending challenge.
    let mut first = store.write(&ctx, &fence).await.unwrap();
    let mut second = store.write(&ctx, &fence).await.unwrap();
    let pid = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(second.connection())
        .await
        .unwrap();
    if freeze_first {
        first
            .freeze_legacy_grant(&p, target, &upstream, &vault)
            .await
            .unwrap();
        let (_, expired) = tokio::join!(
            commit_while_blocking(first, pid),
            second.expire_logins(p.expires)
        );
        expired.unwrap();
    } else {
        first.expire_logins(p.expires).await.unwrap();
        let (_, frozen) = tokio::join!(
            commit_while_blocking(first, pid),
            second.freeze_legacy_grant(&p, target, &upstream, &vault)
        );
        assert_eq!(frozen, Err(invalid_challenge()));
        assert_eq!(
            second.hold_login(&p, &vault).await,
            Err(invalid_challenge())
        );
    }
    second.commit().await.unwrap();
    let status: String =
        sqlx::query_scalar("SELECT status FROM control.login_transactions WHERE id=$1")
            .bind(&p.id)
            .fetch_one(&db.admin)
            .await
            .unwrap();
    assert_eq!(status, "expired");
    let ready: Vec<(String, bool, Option<Uuid>)> = sqlx::query_as(
        "SELECT kind,paused,legacy_target FROM control.identity_effect WHERE state='ready'",
    )
    .fetch_all(&db.admin)
    .await
    .unwrap();
    let secrets: Vec<String> = sqlx::query_scalar("SELECT id FROM control.identity_secrets")
        .fetch_all(&db.admin)
        .await
        .unwrap();
    if freeze_first {
        assert_eq!(ready, [("legacy_logout".into(), false, Some(target))]);
        assert_eq!(secrets, [format!("identity-session:grant:{}", p.id)]);
    } else {
        assert_eq!(ready, [("expire_login".into(), false, None)]);
        assert_eq!(secrets, [format!("identity-login:{}", p.id)]);
    }
}

#[tokio::test]
async fn expiry_waits_for_freeze_and_activates_the_new_reservation() {
    isolated(|db| race(db, true)).await;
}

#[tokio::test]
async fn freeze_waits_for_expiry_and_cannot_reserve_or_overwrite_the_secret() {
    isolated(|db| race(db, false)).await;
}
