use crate::import::{Error, Result};
use core_domain::domains::bots::{Cut, ReturnLedger};
use rusqlite::{Connection, Transaction, params};

/// Apply last, to a *fresh* frozen SQLite copy while both writers are fenced.
/// A complete PG snapshot is authoritative even if it is empty. Pass a journal
/// only after the switch controller has validated its integrity and completeness.
/// False means the affected bots are quarantined pending reconciliation.
/// Missing evidence or conflicting cut identities stop the switch.
pub fn prepare_return(
    copy: &mut Connection,
    target: Cut,
    pg: Option<&ReturnLedger>,
    journal: Option<&ReturnLedger>,
    now: i64,
) -> Result<bool> {
    let evidence = pg.or(journal).ok_or(Error::Integrity)?;
    if target.wid.is_nil()
        || target.cut_id.is_nil()
        || evidence.cut != target
        || journal.is_some_and(|l| l.cut != target)
    {
        return Err(Error::Integrity);
    }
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
    if pg.is_none() && !evidence.records.is_empty() {
        tx.execute_batch("CREATE TABLE IF NOT EXISTS bot_return_pending(
            cut_id TEXT,wid TEXT,epoch INTEGER,operation_id TEXT,bot_id TEXT,action TEXT,version INTEGER,
            PRIMARY KEY(cut_id,wid,epoch,operation_id,bot_id,action,version)) STRICT;")?;
    }
    let mut changed = false;
    for event in &evidence.records {
        if event.operation.is_empty()
            || event.bot.is_empty()
            || event.version <= 0
            || !matches!(event.action.as_str(), "archive" | "delete" | "reset_memory")
        {
            return Err(Error::Integrity);
        }
        let id = &event.bot;
        if pg.is_none() {
            tx.execute(
                "INSERT INTO bot_return_pending VALUES(?,?,?,?,?,?,?) ON CONFLICT DO NOTHING",
                params![
                    target.cut_id.to_string(),
                    target.wid.to_string(),
                    target.epoch,
                    event.operation,
                    id,
                    event.action,
                    event.version
                ],
            )?;
        }
        let n = if pg.is_some() && event.action != "archive" {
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
    Ok(pg.is_some() || evidence.records.is_empty())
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
    use core_domain::domains::bots::Retirement;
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

    #[test]
    fn return_uses_pg_or_quarantines_without_erasing_the_frozen_content() {
        let cut = Cut {
            wid: Uuid::new_v4(),
            cut_id: Uuid::new_v4(),
            epoch: 1,
        };
        let empty = ReturnLedger {
            cut,
            records: vec![],
        };
        let log = ReturnLedger {
            cut,
            records: ["delete", "archive", "reset_memory"]
                .into_iter()
                .map(|s| Retirement {
                    bot: s.into(),
                    action: s.into(),
                    operation: format!("op-{s}"),
                    version: 3,
                })
                .collect(),
        };
        let mut copy = old();
        assert!(prepare_return(&mut copy, cut, None, None, 5).is_err());
        assert!(prepare_return(&mut copy, Cut { epoch: 2, ..cut }, Some(&log), None, 5).is_err());
        assert!(prepare_return(&mut copy, cut, Some(&empty), Some(&log), 5).unwrap());
        check(&copy, "SELECT count(*)=4 FROM bots WHERE status='active'");
        assert!(!prepare_return(&mut copy, cut, None, Some(&log), 5).unwrap());
        check(
            &copy,
            "SELECT count(*)=3 FROM bots WHERE status='archived' AND instructions='prompt' AND name='old' AND memory_epoch=1",
        );
        check(&copy, "SELECT count(*)=3 FROM bot_return_pending");
        assert!(prepare_return(&mut copy, cut, Some(&empty), None, 5).is_err());
        let mut copy = old();
        for _ in 0..2 {
            assert!(prepare_return(&mut copy, cut, Some(&log), None, 5).unwrap());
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
    }
}
