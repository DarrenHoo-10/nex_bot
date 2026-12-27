//! An actual second W boot against the first one's PostgreSQL state.
use super::*;
use core_store::{
    ReadTx, Store, WriteTx,
    events::{Effect, EffectKey, EffectState},
    postgres::fixture::{call, isolated},
};
use tokio::time::timeout;

#[tokio::test]
async fn restart_recovers_claims_without_resending_uncertain_work() {
    isolated(run).await
}
async fn run(db: core_store::postgres::fixture::Database) {
    let (ctx, _) = core_store::test_support::workspace(db.wid, 1);
    let old = db.store().await;
    let fence = ctx.claim(&old, &call()).await.unwrap();
    db.seed(
        &old,
        &ctx,
        &fence,
        "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
    )
    .await;
    let mut tx = old.write(&ctx, &fence).await.unwrap();
    tx.lock_workflow().await.unwrap();
    for kind in ["device.call", "attachment.put"] {
        tx.enqueue(Effect {
            wid: db.wid,
            key: EffectKey::new(kind, "synthetic", "local", 0).unwrap(),
            kind: kind.into(),
            payload_ref: "synthetic".into(),
            due_ms: 1,
        })
        .await
        .unwrap();
    }
    let sending = tx.claim_due("device.call", 1).await.unwrap().pop().unwrap();
    tx.sending(&sending).await.unwrap();
    let claimed = tx
        .claim_due("attachment.put", 1)
        .await
        .unwrap()
        .pop()
        .unwrap();
    tx.commit().await.unwrap();
    old.revoke();
    sqlx::query(
        "UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE wid=$1",
    )
    .bind(db.wid)
    .execute(&db.admin)
    .await
    .unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let root = random::<32>().unwrap();
    let secret = || Key::new(&random::<32>().unwrap()).unwrap();
    let next = db.fresh_store().await;
    let dir = std::env::temp_dir().join(format!("compose-restart-{}", Uuid::new_v4()));
    let builder = &mut std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&dir).unwrap();
    use core_store::domains::identity::protection::ProtectionLog;
    let settings = Settings {
        protection: ProtectionLog::pending(&dir, db.cut, db.wid, false).unwrap(),
        auth: WorkspaceAuth {
            store: next.clone(),
            wid: db.wid,
            epoch: 1,
            incoming: secret(),
            outgoing: secret(),
            endpoint: EdgeEndpoint::Loopback(SocketAddr::from(([127, 0, 0, 1], 1))),
        },
        bridge: secret(),
        public_core: "core".into(),
        workspace_core: "personal".into(),
        origin: format!("http://{addr}"),
        cipher: WorkspaceCipher::from_root(&root, None).unwrap(),
        channel_keys: ChannelKeys::from_root(&root).unwrap(),
        shared_feishu: None,
        files_key: WorkspaceCipher::from_root(&root, None).unwrap(),
        apple: None,
        collector: None,
        vault: VaultKey::from_root(&root, None).unwrap(),
    };
    let stop = CancellationToken::new();
    let application = compose(next.clone(), settings, stop.clone()).await.unwrap();
    let path = ProtectionLog::path(&dir, db.cut, Some(db.wid));
    let log = application.state.service::<ProtectionLog>().unwrap();
    assert!(!path.exists());
    assert!(matches!(
        log.activate(&next).await,
        Err(CoreError::StaleFence)
    ));
    assert!(matches!(log.check("session"), Err(CoreError::Busy)));
    assert!(
        http::supervise_with(
            &application.state,
            &[domains::identity::JOBS, domains::identity::JOBS],
            async { Ok(()) }
        )
        .await
        .is_err()
    );
    assert!(!path.exists());
    let server = tokio::spawn(application.serve(listener));
    // An unsigned request is a private protocol failure (503). Receiving it proves the worker is past
    // supervise_with and its atomic activation/recovery transaction.
    let result = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(6))
        .build()
        .unwrap()
        .get(format!("http://{addr}/api/todos"))
        .send()
        .await
        .unwrap();
    assert_eq!(result.status(), 503);
    assert!(path.is_file());
    log.check("session").unwrap();
    drop(log);
    let mut read = next.read(&ctx).await.unwrap();
    assert_eq!(
        read.effect_state(&sending.key).await.unwrap(),
        Some(EffectState::Unknown)
    );
    assert_eq!(
        read.effect_state(&claimed.key).await.unwrap(),
        Some(EffectState::Ready)
    );
    let epoch = ctx.claim(&next, &call()).await.unwrap();
    assert_ne!(epoch.owner_boot(), fence.owner_boot());
    assert!(epoch.epoch() > fence.epoch());
    drop(read);
    stop.cancel();
    timeout(Duration::from_secs(10), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    std::fs::remove_file(ProtectionLog::path(&dir, db.cut, Some(db.wid))).unwrap();
    std::fs::remove_dir(dir).unwrap();
}
