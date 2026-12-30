use super::*;

#[tokio::test]
async fn nonce_cleanup_keeps_the_clock_rollback_grace_window() {
    async fn scenario(db: Database) {
        let f = fixture(&db).await;
        let at = now();
        let fence = f.g.ctx.claim(&f.g.store, &call()).await.unwrap();
        db.seed(
            &f.g.store,
            &f.g.ctx,
            &fence,
            &format!(
                "INSERT INTO control.identity_nonce VALUES
            (app.current_wid(),'recent',{}),(app.current_wid(),'old',{})",
                at - 10_000,
                at - 70_000
            ),
        )
        .await;
        let mut tx = f.g.write(&call()).await.unwrap();
        tx.maintain_identity(false).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = f.g.write(&call()).await.unwrap();
        assert_eq!(
            tx.consume_nonce("recent", now() + TTL).await,
            Err(CoreError::Busy)
        );
        tx.consume_nonce("old", now() + TTL).await.unwrap();
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}

#[tokio::test]
async fn busy_holding_an_exchanged_code_and_then_issuing_never_revokes_or_redeems_twice() {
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
        let url = url::Url::parse(p["authorizeUrl"].as_str().unwrap()).unwrap();
        let state = url.query_pairs().find(|(k, _)| k == "state").unwrap().1;
        let callback = format!("/api/auth/callback?state={state}&code=zyxwvutsrqponmlk");
        let poll = || req("/api/auth/poll", "", Some(p.clone()));
        // A concurrent account mutation holds the owner row across the
        // provider response. The one-time exchange is already complete.
        let mut owner = f.g.write(&call()).await.unwrap();
        owner.lock_owner().await.unwrap();
        run(&f.public, req(&callback, "", None), 503).await;
        owner.commit().await.unwrap();
        assert_eq!(f.counts.exchange.load(SeqCst), 1);
        assert_eq!(f.counts.logout.load(SeqCst), 0);
        assert_eq!(f.g.exchanged.lock().await.len(), 1);
        inject(&f, 10);
        run(&f.public, poll(), 503).await;
        assert!(f.g.exchanged.lock().await.is_empty());
        assert_eq!(f.counts.logout.load(SeqCst), 0);
        run(&f.public, req(&callback, "", None), 200).await;
        let mut writer = f.g.write(&call()).await.unwrap();
        writer.lock_owner().await.unwrap();
        run(&f.public, poll(), 503).await;
        writer.commit().await.unwrap();
        run(&f.public, poll(), 200).await;
        run(&f.public, poll(), 401).await;
        assert_eq!(f.counts.exchange.load(SeqCst), 1);
        assert_eq!(f.counts.logout.load(SeqCst), 0);
    })
    .await
}

#[tokio::test]
async fn inverted_login_and_owner_row_locks_reproduce_the_old_deadlock() {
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
        let id = p["transactionId"].as_str().unwrap();
        let owner = "SELECT id FROM control.users WHERE wid=$1 AND id='local-owner' FOR UPDATE";
        let login = "SELECT id FROM control.login_transactions WHERE wid=$1 AND id=$2 FOR UPDATE";
        let mut a = db.admin.begin().await.unwrap();
        let mut b = db.admin.begin().await.unwrap();
        for tx in [&mut a, &mut b] {
            sqlx::query("SET LOCAL deadlock_timeout='50ms'")
                .execute(&mut **tx)
                .await
                .unwrap();
            sqlx::query("SET LOCAL lock_timeout='3s'")
                .execute(&mut **tx)
                .await
                .unwrap();
        }
        sqlx::query(login)
            .bind(db.wid)
            .bind(id)
            .fetch_one(&mut *a)
            .await
            .unwrap();
        sqlx::query(owner)
            .bind(db.wid)
            .fetch_one(&mut *b)
            .await
            .unwrap();
        let (left, right) = tokio::join!(
            sqlx::query(owner).bind(db.wid).fetch_one(&mut *a),
            sqlx::query(login).bind(db.wid).bind(id).fetch_one(&mut *b)
        );
        let errors: Vec<_> = [left, right]
            .into_iter()
            .filter_map(|row| row.err())
            .collect();
        assert_eq!(errors.len(), 1);
        assert_eq!(
            errors[0]
                .as_database_error()
                .and_then(|e| e.code())
                .as_deref(),
            Some("40P01")
        );
        a.rollback().await.unwrap();
        b.rollback().await.unwrap();
        // With the production ordering the contender times out before it
        // can acquire the login row. The owner can still acquire that row.
        let mut first = f.g.write(&call()).await.unwrap();
        first.lock_owner().await.unwrap();
        let mut next = f.g.write(&call()).await.unwrap();
        assert_eq!(next.lock_owner().await, Err(CoreError::Busy));
        first.close_login(id).await.unwrap();
    })
    .await
}

#[tokio::test]
async fn replay_and_revocation_leave_the_legacy_edge_cursor_untouched() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let fence = f.g.ctx.claim(&f.g.store, &call()).await.unwrap();
        db.seed(
            &f.g.store,
            &f.g.ctx,
            &fence,
            "INSERT INTO control.edge_head VALUES(app.current_wid(),42)",
        )
        .await;
        let digest = hash("revoked");
        let mut first = f.g.write(&call()).await.unwrap();
        first.consume_nonce("replay", now() + TTL).await.unwrap();
        first.block_credential(&digest, 1).await.unwrap();
        assert!(first.commit().await.unwrap().cursor.is_none());
        let mut other = f.g.write(&call()).await.unwrap();
        assert_eq!(
            other.consume_nonce("replay", now() + TTL).await,
            Err(CoreError::Busy)
        );
        other.consume_nonce("different", now() + TTL).await.unwrap();
        other.commit().await.unwrap();
        assert!(
            f.g.read()
                .await
                .unwrap()
                .revoked_digest(&digest)
                .await
                .unwrap()
        );
        let cursor: i64 =
            sqlx::query_scalar("SELECT cursor_value FROM control.edge_head WHERE wid=$1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(cursor, 42);
    })
    .await
}

#[tokio::test]
async fn push_checks_use_the_read_only_owner_predicate() {
    use core_wire::domains::sync_push::Binding;
    isolated(|db| async move {
        let f = fixture(&db).await;
        let mut b = Binding {
            target: f.auth.wid,
            version: Uuid::new_v4(),
            hashes: vec![hash("device")],
        };
        assert!(
            !f.g.read()
                .await
                .unwrap()
                .current_push_binding(&b)
                .await
                .unwrap()
        );
        let mut writer = f.g.write(&call()).await.unwrap();
        assert!(writer.push_binding(&b, true).await.unwrap());
        writer.commit().await.unwrap();
        assert!(
            f.g.read()
                .await
                .unwrap()
                .current_push_binding(&b)
                .await
                .unwrap()
        );
        b.version = Uuid::new_v4();
        assert!(
            !f.g.read()
                .await
                .unwrap()
                .current_push_binding(&b)
                .await
                .unwrap()
        );
    })
    .await
}
