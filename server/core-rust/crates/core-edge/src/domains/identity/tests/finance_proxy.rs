//! Retired Stock credentials must not resolve as native or legacy sessions.
use super::*;

const TOKEN: &str = "stock_fixture_ticket";
const READ: &str = "/api/agents/topics?bot=assistant";

#[tokio::test]
async fn stock_logout_never_waits_for_the_owner_or_revokes_a_legacy_session() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let old = "stock_legacy";
        seed_old(&f, old).await;
        let mut locked = f.g.write(&call()).await.unwrap();
        locked.lock_owner().await.unwrap();
        for path in ["/api/auth/logout", "/api/client/logout"] {
            for token in [old, TOKEN] {
                let (headers, _) = run(&f.public, req(path, token, Some(json!({}))), 403).await;
                assert!(!headers.contains_key(header::SET_COOKIE));
            }
            let mut bearer = req(path, "synthetic", Some(json!({})));
            bearer.headers_mut().insert(
                header::AUTHORIZATION,
                format!("Bearer {old}").parse().unwrap(),
            );
            run(&f.public, bearer, 403).await;
        }
        locked.commit().await.unwrap();
        run(
            &f.public,
            req("/api/auth/logout", old, Some(json!({}))),
            403,
        )
        .await;
        assert!(
            f.g.read()
                .await
                .unwrap()
                .legacy(&sha(old.as_bytes()))
                .await
                .unwrap()
                .is_some()
        );
        assert!(alive(&f, "synthetic").await);
    })
    .await
}

#[tokio::test]
async fn stock_rejection_precedes_legacy_lookup() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        for token in [TOKEN.to_owned(), format!("stock_{}", "x".repeat(195))] {
            seed_old(&f, &token).await;
            run(&f.public, req(READ, &token, None), 403).await;
        }
        run(
            &f.public,
            req("/api/session", "synthetic", Some(json!({"token":TOKEN}))),
            403,
        )
        .await;
    })
    .await
}
