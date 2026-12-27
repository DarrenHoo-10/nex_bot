use super::*;
use crate::{
    Store,
    postgres::fixture::{call, isolated},
};
use sqlx::Executor;
const SYNC_HEAD: &str =
    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())";

fn private_dir() -> PathBuf {
    let path = std::env::temp_dir().join(format!("protection-{}", Uuid::new_v4()));
    let dir = &mut std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dir.mode(0o700);
    }
    dir.create(&path).unwrap();
    path
}

#[tokio::test]
async fn provisioning_cannot_restore_removal_or_mutation_of_either_receipt() {
    async fn check(db: crate::postgres::fixture::Database, edge: bool) {
        let (table, store, pool, action) = if edge {
            (
                "control.protection_commit",
                db.edge_store().await,
                &db.edge,
                Action::Session,
            )
        } else {
            (
                "app.protection_commit",
                db.store().await,
                &db.runtime,
                Action::MessageForget,
            )
        };
        let ctx = crate::test_support::workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        if !edge {
            db.seed(&store, &ctx, &fence, SYNC_HEAD).await;
        }
        let dir = private_dir();
        let log = if edge {
            ProtectionLog::open(&dir, db.cut, db.wid)
        } else {
            ProtectionLog::open_workspace(&dir, db.cut, db.wid)
        }
        .unwrap();
        store
            .write(&ctx, &fence)
            .await
            .unwrap()
            .commit_protected(
                &log,
                "receipt",
                vec![Protection::new(action, hash("object"), 1)],
            )
            .await
            .unwrap();
        db.admin.execute("SELECT control.provision(wid,login,purpose) FROM control.principal WHERE purpose IN ('edge','runtime')").await.unwrap();
        let acl:(bool,bool,bool)=sqlx::query_as("SELECT has_table_privilege($1,'DELETE'),has_column_privilege($1,'event_id','UPDATE'),has_column_privilege($1,'sealed','UPDATE')")
                .bind(table).fetch_one(pool).await.unwrap();
        assert_eq!(acl, (false, false, true));
        // Reproduce a future broad grant and verify the independent row guard.
        let login: String = sqlx::query_scalar("SELECT quote_ident(session_user)")
            .fetch_one(pool)
            .await
            .unwrap();
        db.admin
            .execute(format!("GRANT UPDATE,DELETE ON {table} TO {login}").as_str())
            .await
            .unwrap();
        for stmt in [
            format!("DELETE FROM {table}"),
            format!("UPDATE {table} SET event_id=repeat('b',64)"),
            format!("UPDATE {table} SET operation_id='tampered'"),
            format!("UPDATE {table} SET sealed=false"),
            format!("UPDATE {table} SET sealed=true"),
            format!(
                "INSERT INTO {table} VALUES(app.current_wid(),gen_random_uuid(),repeat('c',64),'fake',true)"
            ),
        ] {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let err = tx.connection().execute(stmt.as_str()).await.unwrap_err();
            assert_eq!(
                err.as_database_error().unwrap().code().as_deref(),
                Some("23000")
            );
        }
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.connection().execute(format!("INSERT INTO {table} VALUES(app.current_wid(),gen_random_uuid(),repeat('e',64),'new',false)").as_str()).await.unwrap();
        let err = tx
            .connection()
            .execute(
                format!("UPDATE {table} SET sealed=true,operation_id='changed' WHERE NOT sealed")
                    .as_str(),
            )
            .await
            .unwrap_err();
        assert_eq!(
            err.as_database_error().unwrap().code().as_deref(),
            Some("23000")
        );
        drop(tx);
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .committed_protections(&log, "receipt")
                .await
                .unwrap()
                .len(),
            1
        );
        drop(log);
        std::fs::remove_file(ProtectionLog::path(&dir, db.cut, (!edge).then_some(db.wid))).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
    for edge in [false, true] {
        isolated(move |db| check(db, edge)).await;
    }
}

#[tokio::test]
async fn frozen_cut_and_verified_scope_are_required_to_disprove_commit() {
    isolated(|db| async move {
        let dir = private_dir();
        let ctx = crate::test_support::workspace(db.wid, 1).0;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SYNC_HEAD).await;
        let wrong = ProtectionLog::memory(Uuid::new_v4(), db.wid);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert_eq!(
            tx.protect_changes(&wrong, "stale", vec![]).await,
            Err(CoreError::StaleFence)
        );
        drop(tx);
        let log = ProtectionLog::open_workspace(&dir, db.cut, db.wid).unwrap();
        let change = || vec![Protection::new(Action::BotArchive, "bot", 1)];
        let confirm = || async {
            store
                .write(&ctx, &fence)
                .await
                .unwrap()
                .commit_protected(&log, "same", change())
                .await
                .unwrap();
        };
        tokio::join!(confirm(), confirm());
        let sealed = log.operation(db.wid, "same").unwrap();
        assert_eq!(sealed.len(), 1);
        // Expire only this fixture's dedicated read connection. A lost
        // connection must never look like a successful empty lookup.
        let mut lost = store.read(&ctx).await.unwrap();
        sqlx::query("SET LOCAL idle_in_transaction_session_timeout='20ms'")
            .execute(lost.connection())
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(180)).await;
        assert!(lost.committed_protections(&log, "same").await.is_err());
        drop(lost);
        assert_eq!(
            log.reconcile(&db.runtime, &sealed[0]).await,
            CommitStatus::Committed
        );
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.protect_changes(&log, "dropped", change()).await.unwrap();
        drop(tx);
        let missing = log.operation(db.wid, "dropped").unwrap().remove(0);
        assert_eq!(
            log.reconcile(&db.runtime, &missing).await,
            CommitStatus::Unverifiable
        );
        sqlx::query("SELECT control.freeze($1,$2,1)")
            .bind(db.wid)
            .bind(db.cut)
            .execute(&db.admin)
            .await
            .unwrap();
        assert_eq!(
            log.reconcile(&db.runtime, &missing).await,
            CommitStatus::NotCommitted
        );
        assert_eq!(
            log.reconcile(&db.runtime, &sealed[0]).await,
            CommitStatus::Committed
        );
        assert_eq!(
            log.reconcile(&db.edge, &missing).await,
            CommitStatus::Unverifiable
        );
        let mut bad = missing.clone();
        bad.wid = None;
        bad.operation_id = None;
        assert_eq!(
            log.reconcile(&db.runtime, &bad).await,
            CommitStatus::Unverifiable
        );
        sqlx::query("UPDATE control.authority SET cut_id=gen_random_uuid() WHERE wid=$1")
            .bind(db.wid)
            .execute(&db.admin)
            .await
            .unwrap();
        assert_eq!(
            log.reconcile(&db.runtime, &missing).await,
            CommitStatus::Unverifiable
        );
        db.single.close().await;
        assert_eq!(
            log.reconcile(&db.single, &sealed[0]).await,
            CommitStatus::Unverifiable
        );
        drop(log);
        std::fs::remove_file(ProtectionLog::path(&dir, db.cut, Some(db.wid))).unwrap();
        std::fs::remove_dir(dir).unwrap();
    })
    .await
}

#[tokio::test]
async fn repeated_protection_batch_appends_only_new_frames() {
    let dir = private_dir();
    let (cut, wid) = (Uuid::new_v4(), Uuid::new_v4());
    let log = ProtectionLog::open_workspace(&dir, cut, wid).unwrap();
    let batch = |ids: &[&str]| {
        log.records(
            wid,
            "forget",
            ids.iter()
                .map(|id| Protection::new(Action::TopicForget, *id, 1))
                .collect(),
        )
        .unwrap()
    };
    log.append(batch(&["a", "a", "b"])).await.unwrap();
    log.append(batch(&["a", "b", "c", "c"])).await.unwrap();
    drop(log);
    let path = ProtectionLog::path(&dir, cut, Some(wid));
    let mut frames = Vec::new();
    assert_eq!(
        scan(&mut File::open(&path).unwrap(), cut, |r| {
            frames.push(r.object);
            Ok(())
        })
        .unwrap(),
        Tail::Complete
    );
    assert_eq!(frames, ["a", "b", "c"]);
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

#[tokio::test]
async fn edge_scope_and_read_only_zero_tail_never_repair_during_verification() {
    let dir = private_dir();
    let (cut, wid) = (Uuid::new_v4(), Uuid::new_v4());
    let path = ProtectionLog::path(&dir, cut, None);
    let log = ProtectionLog::open(&dir, cut, wid).unwrap();
    assert!(log.is_edge_writer(wid));
    assert!(!log.is_edge_writer(Uuid::new_v4()));
    assert!(log.records(Uuid::new_v4(), "one", vec![]).is_err());
    let records = log
        .records(
            wid,
            "one",
            vec![Protection::new(Action::Session, hash("deny"), 1)],
        )
        .unwrap();
    log.append(records).await.unwrap();
    drop(log);
    assert!(ProtectionLog::open(&dir, cut, Uuid::new_v4()).is_err());
    let size = std::fs::metadata(&path).unwrap().len();
    for suffix in [&[0u8; 8192][..], &[0, 0, 1, 0, 23][..]] {
        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(suffix)
            .unwrap();
        let reader = ProtectionLog::open_existing_edge(&dir, cut, wid).unwrap();
        assert!(!reader.is_edge_writer(wid));
        assert_eq!(reader.tail(), Tail::Incomplete(size));
        assert_eq!(reader.check(&hash("deny")), Err(CoreError::Unauthorized));
        assert!(reader.records(wid, "two", vec![]).is_err());
        drop(reader);
        assert_eq!(
            std::fs::metadata(&path).unwrap().len(),
            size + suffix.len() as u64
        );
        drop(ProtectionLog::open(&dir, cut, wid).unwrap());
        assert_eq!(std::fs::metadata(&path).unwrap().len(), size);
    }
    OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(&[0, 0, 0, 0, 1])
        .unwrap();
    assert!(ProtectionLog::open(&dir, cut, wid).is_err());
    std::fs::remove_file(path).unwrap();
    let workspace_path = ProtectionLog::path(&dir, cut, Some(wid));
    drop(ProtectionLog::open_workspace(&dir, cut, wid).unwrap());
    std::fs::write(&workspace_path, [0u8; 8]).unwrap();
    let reader = ProtectionLog::open_existing(&dir, cut, Some(wid)).unwrap();
    assert_eq!(reader.tail(), Tail::Incomplete(0));
    drop(reader);
    assert_eq!(std::fs::read(&workspace_path).unwrap(), [0u8; 8]);
    std::fs::remove_file(workspace_path).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn unix_rejects_world_readable_paths_symlinks_and_hardlinks() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let dir = private_dir();
    let (cut, wid) = (Uuid::new_v4(), Uuid::new_v4());
    let path = ProtectionLog::path(&dir, cut, None);
    let open = || ProtectionLog::open(&dir, cut, wid);
    drop(open().unwrap());
    for (target, private) in [(&dir, 0o700), (&path, 0o600)] {
        std::fs::set_permissions(target, std::fs::Permissions::from_mode(private | 0o044)).unwrap();
        assert!(open().is_err());
        std::fs::set_permissions(target, std::fs::Permissions::from_mode(private)).unwrap();
    }
    let link = dir.with_extension("link");
    symlink(&dir, &link).unwrap();
    assert!(ProtectionLog::open(&link, cut, wid).is_err());
    std::fs::remove_file(&link).unwrap();
    std::fs::hard_link(&path, &link).unwrap();
    assert!(open().is_err());
    std::fs::remove_file(&link).unwrap();
    std::fs::rename(&path, &link).unwrap();
    symlink(&link, &path).unwrap();
    assert!(open().is_err());
    std::fs::remove_file(&path).unwrap();
    std::fs::remove_file(link).unwrap();
    std::fs::remove_dir(dir).unwrap();
}
