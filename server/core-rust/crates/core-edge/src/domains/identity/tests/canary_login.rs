use super::*;

#[tokio::test]
async fn browser_callback_rejects_duplicate_state_and_binds_routed_state() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let (_, p) = run(
            &f.public,
            req(
                "/api/auth/start",
                "",
                Some(json!({"method":"browser","provider":"google"})),
            ),
            200,
        )
        .await;
        let binding = p["bindingToken"].as_str().unwrap();
        let url = url::Url::parse(p["authorizeUrl"].as_str().unwrap()).unwrap();
        let state = url.query_pairs().find(|(k, _)| k == "state").unwrap().1;
        if cfg!(feature = "account-canary") {
            assert!(binding.starts_with("nxc1_") && binding.len() == 48);
            assert!(state.starts_with("nxc1_") && state.len() == 48);
        } else {
            assert_eq!(binding.len(), 43);
            assert_eq!(state.len(), 43);
        }
        // Duplicate state parameters must be ignored without spending the code.
        let dup = format!("/api/auth/callback?state={state}&state=other&code=zyxwvutsrqponmlk");
        let r = f.public.clone().oneshot(req(&dup, "", None)).await.unwrap();
        assert_eq!(r.status(), 200);
        let html =
            String::from_utf8(to_bytes(r.into_body(), 64000).await.unwrap().to_vec()).unwrap();
        assert!(html.contains("登录未完成"));
        assert_eq!(f.counts.exchange.load(SeqCst), 0);

        // The valid single-state callback redeems once and completes poll.
        let ok_uri = format!("/api/auth/callback?state={state}&code=zyxwvutsrqponmlk");
        let r = f
            .public
            .clone()
            .oneshot(req(&ok_uri, "", None))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let html =
            String::from_utf8(to_bytes(r.into_body(), 64000).await.unwrap().to_vec()).unwrap();
        assert!(html.contains("授权完成"));
        assert_eq!(f.counts.exchange.load(SeqCst), 1);

        let (_, login) = run(&f.public, req("/api/auth/poll", "", Some(p)), 200).await;
        let token = login["token"].as_str().unwrap();
        if cfg!(feature = "account-canary") {
            assert!(token.starts_with("nxc1_") && token.len() == 48);
        } else {
            assert_eq!(token.len(), 43);
        }
    })
    .await
}

#[cfg(feature = "account-canary")]
#[tokio::test]
async fn canary_rejects_non_owner_and_choice_without_persisting_credentials() {
    isolated(|db| async move {
        let f = sms_fixture(&db).await;
        f.counts.apple_enabled.store(true, SeqCst);

        // 1. Browser callback resolving to a non-canary subject revokes upstream
        // immediately, stores no secret, and returns terminal 403 to pollers.
        let (_, p) = run(
            &f.public,
            req(
                "/api/auth/start",
                "",
                Some(json!({"method":"browser","provider":"google"})),
            ),
            200,
        )
        .await;
        let tx_id = p["transactionId"].as_str().unwrap();
        let url = url::Url::parse(p["authorizeUrl"].as_str().unwrap()).unwrap();
        let state = url.query_pairs().find(|(k, _)| k == "state").unwrap().1;
        let cb_uri = format!("/api/auth/callback?state={state}&code=old-account-12345");
        let r = f
            .public
            .clone()
            .oneshot(req(&cb_uri, "", None))
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let html =
            String::from_utf8(to_bytes(r.into_body(), 64000).await.unwrap().to_vec()).unwrap();
        assert!(html.contains("登录未完成"));
        assert_eq!(f.counts.exchange.load(SeqCst), 1);
        assert_eq!(f.counts.logout.load(SeqCst), 1);
        let secrets: i64 =
            sqlx::query_scalar("SELECT count(*) FROM control.identity_secrets WHERE id=$1")
                .bind(format!("identity-login:{tx_id}"))
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(secrets, 0);
        run(&f.public, req("/api/auth/poll", "", Some(p.clone())), 403).await;
        run(&f.public, req("/api/auth/poll", "", Some(p)), 403).await;
        assert_eq!(f.counts.exchange.load(SeqCst), 1);

        // 2. Browser callback returning choose_account is refused in account-canary.
        let (_, p2) = run(
            &f.public,
            req(
                "/api/auth/start",
                "",
                Some(json!({"method":"browser","provider":"google"})),
            ),
            200,
        )
        .await;
        let tx2 = p2["transactionId"].as_str().unwrap();
        let url2 = url::Url::parse(p2["authorizeUrl"].as_str().unwrap()).unwrap();
        let state2 = url2.query_pairs().find(|(k, _)| k == "state").unwrap().1;
        let cb2 = format!("/api/auth/callback?state={state2}&code=choose-account-1234");
        let r = f.public.clone().oneshot(req(&cb2, "", None)).await.unwrap();
        assert_eq!(r.status(), 200);
        let html =
            String::from_utf8(to_bytes(r.into_body(), 64000).await.unwrap().to_vec()).unwrap();
        assert!(html.contains("登录未完成"));
        let secrets2: i64 =
            sqlx::query_scalar("SELECT count(*) FROM control.identity_secrets WHERE id=$1")
                .bind(format!("identity-login:{tx2}"))
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(secrets2, 0);
        run(&f.public, req("/api/auth/poll", "", Some(p2)), 403).await;
        assert_eq!(f.counts.choice.load(SeqCst), 0);

        // 3. SMS choose_account is refused with 403 without persisting choice tickets.
        let (_, mut sms) = run(
            &f.public,
            req(
                "/api/auth/start",
                "",
                Some(json!({"method":"sms","account":"+8613800000000"})),
            ),
            200,
        )
        .await;
        let sms_tx = sms["transactionId"].as_str().unwrap().to_owned();
        assert!(sms["bindingToken"].as_str().unwrap().starts_with("nxc1_"));
        sms["code"] = json!("123456");
        f.counts.resume.notify_one();
        run(&f.public, req("/api/auth/respond", "", Some(sms)), 403).await;
        let sms_secrets: i64 =
            sqlx::query_scalar("SELECT count(*) FROM control.identity_secrets WHERE id=$1")
                .bind(format!("identity-login:{sms_tx}"))
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(sms_secrets, 0);
        assert_eq!(f.counts.choice.load(SeqCst), 0);

        // 4. Native Apple login for the pinned owner issues nxc1_ tokens.
        let (_, mut apple) = run(
            &f.public,
            req("/api/auth/start", "", Some(json!({"method":"apple"}))),
            200,
        )
        .await;
        assert!(apple["bindingToken"].as_str().unwrap().starts_with("nxc1_"));
        apple["identityToken"] = json!("a.b.c");
        let (headers, login) = run(&f.public, req("/api/auth/respond", "", Some(apple)), 200).await;
        assert!(login["token"].as_str().unwrap().starts_with("nxc1_"));
        assert!(
            headers[header::SET_COOKIE]
                .to_str()
                .unwrap()
                .starts_with("nex=nxc1_")
        );
    })
    .await
}
