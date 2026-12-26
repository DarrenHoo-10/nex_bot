use crate::import::{Error, Result};
use core_domain::{CoreError, domains::bots::Cut};
use core_store::{
    domains::identity::protection::{Action, CommitStatus, ProtectionLog, Record, Tail, scan},
    postgres::Permit,
};
use rusqlite::{Connection, Transaction, params};
use sqlx::PgPool;
use std::{fs::File, path::Path};

/// Apply last to a fresh frozen SQLite copy after stopping both writers.
/// Supply the pinned runtime pool and the controller's original cut permit.
/// Absence of a pool is never evidence of a rolled-back operation.
pub async fn prepare_return(
    copy: &mut Connection,
    target: Cut,
    pg: Option<(&PgPool, &Permit)>,
    dir: &Path,
    now: i64,
) -> Result<bool> {
    if target.wid.is_nil()
        || target.cut_id.is_nil()
        || pg.is_some_and(|(_, permit)| {
            (permit.wid, permit.cut_id, permit.cut_epoch)
                != (target.wid, target.cut_id, target.epoch)
        })
    {
        return Err(Error::Integrity);
    }
    // The read-only handle holds a shared lock through verification and
    // application. Never repair, create or truncate a log during a return.
    let scope = Some(target.wid);
    let log =
        ProtectionLog::open_existing(dir, target.cut_id, scope).map_err(|_| Error::Integrity)?;
    if log.tail() != Tail::Complete {
        return Err(Error::Integrity);
    }
    let mut records = Vec::new();
    let mut file = File::open(ProtectionLog::path(dir, target.cut_id, scope))?;
    let tail = scan(&mut file, target.cut_id, |record| {
        if record.wid != scope || record.operation_id.is_none() || record.action.edge() {
            return Err(CoreError::Invalid);
        }
        if matches!(
            record.action,
            Action::BotDelete | Action::BotArchive | Action::BotMemoryReset
        ) {
            records.push(record);
        }
        Ok(())
    })
    .map_err(|_| Error::Integrity)?;
    if tail != Tail::Complete {
        return Err(Error::Integrity);
    }
    // Reconcile each specific event before taking SQLite's write lock.
    // A single operation ID may have both a rolled-back and a sealed event.
    let mut results = Vec::with_capacity(records.len());
    for record in records {
        let status = match pg {
            Some((pool, _)) => log.reconcile(pool, &record).await,
            None => CommitStatus::Unverifiable,
        };
        results.push((record, status));
    }
    apply_return(copy, target, &results, now)
}

fn apply_return(
    copy: &mut Connection,
    target: Cut,
    records: &[(Record, CommitStatus)],
    now: i64,
) -> Result<bool> {
    let pending = records
        .iter()
        .any(|(_, status)| *status == CommitStatus::Unverifiable);
    let tx = copy.transaction()?;
    if tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='bot_return_pending')",
        [],
        |r| r.get::<_, bool>(0),
    )? && tx.query_row("SELECT EXISTS(SELECT 1 FROM bot_return_pending)", [], |r| {
        r.get::<_, bool>(0)
    })? {
        // Rebuild from the immutable snapshot so a rolled-back operation can be undone.
        return Err(Error::Integrity);
    }
    if pending {
        tx.execute_batch("CREATE TABLE IF NOT EXISTS bot_return_pending(
            cut_id TEXT,wid TEXT,epoch INTEGER,event_id TEXT,operation_id TEXT,bot_id TEXT,action TEXT,version INTEGER,
            PRIMARY KEY(cut_id,wid,epoch,event_id)) STRICT;")?;
    }
    let mut changed = false;
    for (event, status) in records {
        let operation = event.operation_id.as_deref().ok_or(Error::Integrity)?;
        let id = &event.object;
        if *status == CommitStatus::NotCommitted {
            continue;
        }
        if *status == CommitStatus::Unverifiable {
            tx.execute(
                "INSERT INTO bot_return_pending VALUES(?,?,?,?,?,?,?,?) ON CONFLICT DO NOTHING",
                params![
                    target.cut_id.to_string(),
                    target.wid.to_string(),
                    target.epoch,
                    event.event_id,
                    operation,
                    id,
                    event.action.name(),
                    event.version
                ],
            )?;
        }
        let n = if *status == CommitStatus::Committed && event.action != Action::BotArchive {
            tx.execute("UPDATE bots SET status='deleted',name='已删除助手',instructions='',model_connection_id=NULL,model_id=NULL,
                memory_epoch=memory_epoch+1,version=max(version+1,?2)
                WHERE workspace_id='personal' AND id=?1 AND status<>'deleted'",params![id,event.version])?
        } else {
            tx.execute(
                "UPDATE bots SET status='archived',version=max(version+1,?2)
                WHERE workspace_id='personal' AND id=?1 AND status='active'",
                params![id, event.version],
            )?
        };
        changed |= n != 0;
        disable(&tx, id, now)?;
    }
    if changed
        && tx.execute(
            "UPDATE sync_state SET privacy_epoch=privacy_epoch+1 WHERE id=1",
            [],
        )? != 1
    {
        return Err(Error::Integrity);
    }
    tx.commit()?;
    Ok(!pending)
}

fn disable(tx: &Transaction<'_>, bot: &str, now: i64) -> Result<()> {
    tx.execute(
        "UPDATE agent_routines SET enabled=0,version=version+1 WHERE bot_id=? AND enabled=1",
        [bot],
    )?;
    tx.execute("UPDATE routine_occurrences SET status='cancelled',reason='助手已停用',retry_at=NULL,finished_at=?2
        WHERE routine_id IN (SELECT id FROM agent_routines WHERE bot_id=?1) AND status IN ('pending','retrying')",params![bot,now])?;
    tx.execute("UPDATE device_grants SET status='revoked',version=version+1 WHERE bot_id=? AND status='active'",[bot])?;
    tx.execute("UPDATE personal_connector_monitors SET enabled=0,version=version+1 WHERE bot_id=? AND enabled=1",[bot])?;
    tx.execute("UPDATE personal_connectors SET enabled=0,version=version+1 WHERE enabled=1 AND id IN (
        SELECT connector_id FROM personal_feishu_apps WHERE bot_id=?1 UNION SELECT connector_id FROM personal_wecom_apps WHERE bot_id=?1)",[bot])?;
    tx.execute("UPDATE personal_feishu_apps SET connection='disabled' WHERE bot_id=? AND connection<>'disabled'",[bot])?;
    tx.execute("UPDATE personal_wecom_apps SET connection='disabled' WHERE bot_id=? AND connection<>'disabled'",[bot])?;
    tx.execute("UPDATE external_bots SET wake_status='disabled',checkin_every_minutes=NULL WHERE bot_id=? AND (wake_status<>'disabled' OR checkin_every_minutes IS NOT NULL)",[bot])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_store::{
        Store,
        domains::identity::protection::Protection,
        postgres::fixture::{Database, call, isolated},
    };
    use std::io::Write;
    use uuid::Uuid;
    fn old() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE bots(id TEXT PRIMARY KEY,workspace_id TEXT DEFAULT 'personal',name TEXT DEFAULT 'old',
            instructions TEXT DEFAULT 'prompt',model_connection_id TEXT,model_id TEXT,memory_epoch INTEGER DEFAULT 1,
            version INTEGER DEFAULT 1,status TEXT DEFAULT 'active');
            INSERT INTO bots(id) VALUES('delete'),('archive'),('reset_memory'),('keep');
            CREATE TABLE sync_state(id,privacy_epoch);INSERT INTO sync_state VALUES(1,2);
            CREATE TABLE agent_routines(id,bot_id,enabled,version); INSERT INTO agent_routines VALUES('r','delete',1,1),('s','keep',1,1);
            CREATE TABLE routine_occurrences(routine_id,status,reason,retry_at,finished_at);
            INSERT INTO routine_occurrences VALUES('r','retrying',NULL,12,NULL);
            CREATE TABLE device_grants(bot_id,status,version);INSERT INTO device_grants VALUES('delete','active',2);
            CREATE TABLE personal_connector_monitors(bot_id,enabled,version);INSERT INTO personal_connector_monitors VALUES('delete',1,1);
            CREATE TABLE personal_connectors(id,enabled,version);INSERT INTO personal_connectors VALUES('a',1,1),('b',1,1),('c',1,1);
            CREATE TABLE personal_feishu_apps(connector_id,bot_id,connection); INSERT INTO personal_feishu_apps VALUES('a','delete','connected');
            CREATE TABLE personal_wecom_apps(connector_id,bot_id,connection); INSERT INTO personal_wecom_apps VALUES('b','delete','connected');
            CREATE TABLE external_bots(bot_id,wake_status,checkin_every_minutes);
            INSERT INTO external_bots VALUES('archive','active',1);").unwrap();
        c
    }
    fn check(copy: &Connection, q: &str) {
        assert!(
            copy.query_row(q, [], |r| r.get::<_, bool>(0)).unwrap(),
            "{q}"
        );
    }

    #[tokio::test]
    async fn return_uses_pg_or_quarantines_without_erasing_the_frozen_content() {
        isolated(check_return).await;
    }

    async fn check_return(db: Database) {
        let dir = std::env::temp_dir().join(format!("d06-return-{}", Uuid::new_v4()));
        let builder = &mut std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&dir).unwrap();
        let cut = Cut {
            wid: db.wid,
            cut_id: db.cut,
            epoch: 1,
        };
        let path = ProtectionLog::path(&dir, db.cut, Some(db.wid));
        let store = db.store().await;
        let ctx = core_store::test_support::workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
        )
        .await;
        let pg = Some((&db.runtime, &db.permit));
        let log = ProtectionLog::open_workspace(&dir, db.cut, db.wid).unwrap();
        // Same operation ID as the next successful request, but another event.
        let mut rolled_back = store.write(&ctx, &fence).await.unwrap();
        rolled_back
            .protect_changes(
                &log,
                "op",
                vec![Protection::new(Action::BotDelete, "keep", 3)],
            )
            .await
            .unwrap();
        drop(rolled_back);
        let changes = vec![
            Protection::new(Action::BotDelete, "delete", 3),
            Protection::new(Action::BotArchive, "archive", 3),
            Protection::new(Action::BotMemoryReset, "reset_memory", 3),
            Protection::new(Action::TopicForget, "keep", 3),
        ];
        let tx = store.write(&ctx, &fence).await.unwrap();
        tx.commit_protected(&log, "op", changes).await.unwrap();
        drop(log);
        let mut copy = old();
        assert!(
            prepare_return(&mut copy, Cut { epoch: 2, ..cut }, pg, &dir, 5)
                .await
                .is_err()
        );
        check(&copy, "SELECT count(*)=4 FROM bots WHERE status='active'");
        check(&copy, "SELECT privacy_epoch=2 FROM sync_state");

        // Before freeze a missing seal is inconclusive, even though the
        // same connection can verify other events from this operation.
        assert!(!prepare_return(&mut copy, cut, pg, &dir, 5).await.unwrap());
        check(&copy, "SELECT count(*)=2 FROM bots WHERE status='deleted'");
        check(
            &copy,
            "SELECT status='archived' AND instructions='prompt' FROM bots WHERE id='keep'",
        );
        check(
            &copy,
            "SELECT count(*)=1 AND min(bot_id)='keep' FROM bot_return_pending",
        );
        check(&copy, "SELECT enabled=0 FROM agent_routines WHERE id='s'");
        sqlx::query("SELECT control.freeze($1,$2,1)")
            .bind(db.wid)
            .bind(db.cut)
            .execute(&db.admin)
            .await
            .unwrap();
        assert!(prepare_return(&mut copy, cut, pg, &dir, 5).await.is_err());
        check(
            &copy,
            "SELECT status='archived' AND instructions='prompt' FROM bots WHERE id='keep'",
        );
        check(&copy, "SELECT enabled=0 FROM agent_routines WHERE id='s'");

        db.single.close().await;
        for unavailable in [
            None,
            Some((&db.single, &db.permit)),
            Some((&db.edge, &db.permit)),
        ] {
            let mut copy = old();
            assert!(
                !prepare_return(&mut copy, cut, unavailable, &dir, 5)
                    .await
                    .unwrap()
            );
            check(
                &copy,
                "SELECT count(*)=4 FROM bots WHERE status='archived' AND instructions='prompt' AND name='old' AND memory_epoch=1",
            );
            check(
                &copy,
                "SELECT count(DISTINCT event_id)=4 AND count(DISTINCT operation_id)=1 FROM bot_return_pending",
            );
            check(&copy, "SELECT status='revoked' FROM device_grants");
            check(
                &copy,
                "SELECT count(*)=0 FROM agent_routines WHERE enabled=1",
            );
            assert!(prepare_return(&mut copy, cut, pg, &dir, 5).await.is_err());
            check(&copy, "SELECT count(*)=4 FROM bot_return_pending");
        }
        let mut copy = old();
        for _ in 0..2 {
            assert!(prepare_return(&mut copy, cut, pg, &dir, 5).await.unwrap());
        }
        check(
            &copy,
            "SELECT count(*)=2 FROM bots WHERE status='deleted' AND version=3 AND instructions='' AND memory_epoch=2",
        );
        check(
            &copy,
            "SELECT status='archived' AND instructions='prompt' FROM bots WHERE id='archive'",
        );
        check(&copy, "SELECT status='active' FROM bots WHERE id='keep'");
        check(&copy, "SELECT privacy_epoch=3 FROM sync_state");
        check(&copy, "SELECT enabled=0 FROM agent_routines WHERE id='r'");
        check(&copy, "SELECT enabled=1 FROM agent_routines WHERE id='s'");
        check(
            &copy,
            "SELECT status='cancelled' AND finished_at=5 FROM routine_occurrences",
        );
        check(
            &copy,
            "SELECT status='revoked' AND version=3 FROM device_grants",
        );
        check(&copy, "SELECT sum(enabled)=1 FROM personal_connectors");
        check(&copy, "SELECT enabled=0 FROM personal_connector_monitors");
        check(&copy, "SELECT wake_status='disabled' FROM external_bots");

        // Never silently trust only PG, or truncate a torn journal on a read.
        let mut copy = old();
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(&[0, 1])
            .unwrap();
        let len = path.metadata().unwrap().len();
        assert!(prepare_return(&mut copy, cut, pg, &dir, 5).await.is_err());
        assert_eq!(path.metadata().unwrap().len(), len);
        std::fs::remove_file(&path).unwrap();
        assert!(prepare_return(&mut copy, cut, pg, &dir, 5).await.is_err());
        assert!(!path.exists());
        check(&copy, "SELECT count(*)=4 FROM bots WHERE status='active'");
        std::fs::remove_dir(dir).unwrap();
    }
}
