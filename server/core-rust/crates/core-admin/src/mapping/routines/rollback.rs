use crate::import::{Error, Result};
use core_domain::{
    domains::routines::{Cursor, Cutover},
    zone::Zone,
};
use rusqlite::params;
use uuid::Uuid;

/// Controller-only. A runtime read transaction cannot establish a frozen
/// snapshot. Keep the authority row locked through the last ledger query.
pub async fn routine_cutover(admin: &sqlx::PgPool, wid: Uuid, cut_epoch: u64) -> Result<Cutover> {
    let mut tx = admin.begin().await?;
    sqlx::query("SELECT set_config('app.wid',$1,true)")
        .bind(wid.to_string())
        .execute(&mut *tx)
        .await?;
    let (authority_epoch,frozen_at):(i64,i64)=sqlx::query_as("SELECT epoch,floor(extract(epoch FROM clock_timestamp())*1000)::bigint
        FROM control.authority a WHERE wid=$1 AND cut_epoch=$2 AND phase IN ('FROZEN','HOLD') AND owner_boot IS NULL
        AND NOT EXISTS(SELECT FROM control.lease l WHERE l.wid=a.wid) FOR SHARE OF a")
        .bind(wid).bind(i64::try_from(cut_epoch).map_err(|_|Error::Invalid)?).fetch_optional(&mut *tx).await?.ok_or(Error::Integrity)?;
    let cursors=sqlx::query_as::<_,(String,i64,Option<i64>,bool)>("SELECT id,version,next_due_at,enabled=1 AND deleted_at IS NULL FROM app.agent_routines WHERE wid=$1")
        .bind(wid).fetch_all(&mut *tx).await?.into_iter().map(|(id,version,due,enabled)|Cursor{id,version,due,enabled}).collect();
    let consumed=sqlx::query_as("SELECT routine_id,scheduled_at FROM app.routine_occurrences WHERE wid=$1 AND trigger_source='schedule'
        AND (attempt>0 OR status IN ('succeeded','running','failed','retrying'))")
        .bind(wid).fetch_all(&mut *tx).await?;
    let manual_ids=sqlx::query_as("SELECT id,routine_id,scheduled_at FROM app.routine_occurrences WHERE wid=$1 AND trigger_source='manual'")
        .bind(wid).fetch_all(&mut *tx).await?;
    let skipped=sqlx::query_as("SELECT id,routine_id,scheduled_at FROM app.routine_occurrences WHERE wid=$1 AND status IN ('pending','retrying')")
        .bind(wid).fetch_all(&mut *tx).await?;
    let unsettled:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.routine_occurrences o LEFT JOIN app.tasks t ON (t.wid,t.id)=(o.wid,o.task_id) WHERE o.wid=$1 AND o.status='running' AND t.ended_at IS NULL)")
        .bind(wid).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(Cutover {
        wid,
        cut_epoch,
        authority_epoch,
        frozen_at,
        unsettled,
        cursors,
        consumed,
        manual_ids,
        skipped,
    })
}

pub struct ReturnPlan {
    pub safe: bool,
    pub frozen: Vec<String>,
    pub skipped: usize,
    pub conflicts: Vec<String>,
}

/// target includes the authority epoch read independently by the controller
/// while it keeps writers frozen. Apply only to an isolated SQLite candidate.
pub fn prepare_return(
    copy: &mut rusqlite::Connection,
    target: (Uuid, u64, i64),
    ledger: Option<&Cutover>,
    at: i64,
) -> Result<ReturnPlan> {
    let tx = copy.transaction()?;
    let running: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM routine_occurrences WHERE status='running')",
        [],
        |r| r.get(0),
    )?;
    let old = tx
        .prepare("SELECT id,version FROM agent_routines ORDER BY id")?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut result = ReturnPlan {
        safe: false,
        frozen: vec![],
        conflicts: vec![],
        skipped: 0,
    };
    tx.execute("UPDATE agent_routines SET enabled=0 WHERE enabled=1", [])?;
    result.skipped=tx.execute("UPDATE routine_occurrences SET status='skipped',reason='切换已处理',retry_at=NULL,finished_at=? WHERE status IN ('pending','retrying')",[at])?;
    if let Some(l) = ledger.filter(|l| {
        (l.wid, l.cut_epoch, l.authority_epoch) == target
            && l.frozen_at > 0
            && l.frozen_at <= at
            && !l.unsettled
            && !running
    }) {
        let cursors: std::collections::HashMap<_, _> =
            l.cursors.iter().map(|c| (&c.id, c)).collect();
        // Restore manual receipts, including those never admitted to a worker.
        for (manual, slots) in [(true, &l.manual_ids), (false, &l.skipped)] {
            for (id, plan, due) in slots {
                if !manual && l.manual_ids.iter().any(|x| x.0 == *id) {
                    continue;
                }
                let source = if manual { "manual" } else { "schedule" };
                result.skipped+=tx.execute("INSERT OR IGNORE INTO routine_occurrences(id,routine_id,routine_version,scheduled_at,status,created_at,name,prompt,task_kind,trigger_source,reason,finished_at,attempt,max_attempts)
                   SELECT ?1,id,version,?3,'skipped',?4,name,prompt,task_kind,?5,'切换已处理',?4,0,5 FROM agent_routines WHERE id=?2",params![id,plan,due,at,source])?;
                let collision:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM agent_routines WHERE id=?1) AND NOT EXISTS(SELECT 1 FROM routine_occurrences WHERE routine_id=?1 AND scheduled_at=?2 AND trigger_source=?3 AND (?3='schedule' OR id=?4))",params![plan,due,source,id],|r|r.get(0))?;
                if collision {
                    result.conflicts.push(id.clone());
                }
            }
        }
        if result.conflicts.is_empty() {
            let mut high = std::collections::HashMap::<&str, i64>::new();
            for (id, due) in &l.consumed {
                high.entry(id)
                    .and_modify(|x| *x = (*x).max(*due))
                    .or_insert(*due);
            }
            let mut calendars = std::collections::HashMap::new();
            for (id, version) in &old {
                let Some(c) = cursors.get(id).filter(|v| v.version == *version) else {
                    result.frozen.push(id.clone());
                    continue;
                };
                let mut due = c.due;
                let last:Option<i64>=tx.query_row("SELECT max(scheduled_at) FROM routine_occurrences WHERE routine_id=? AND trigger_source='schedule'
        AND (attempt>0 OR status IN ('succeeded','running','failed','retrying'))",[id],|r|r.get(0))?;
                if let (Some(t), Some(end)) = (due, last.max(high.get(id.as_str()).copied())) {
                    let (kind,step,time,zone):(String,Option<i64>,Option<String>,String)=tx.query_row("SELECT schedule_kind,interval_ms,local_time,time_zone FROM agent_routines WHERE id=?",[id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
                    if kind == "daily" {
                        let z = match calendars.entry(zone) {
                            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                            std::collections::hash_map::Entry::Vacant(entry) => {
                                let calendar =
                                    Zone::parse(entry.key()).map_err(|_| Error::Invalid)?;
                                entry.insert(calendar)
                            }
                        };
                        if end >= t || z.same_day(t, end).map_err(|_| Error::Invalid)? {
                            let time = time.as_deref().ok_or(Error::Invalid)?;
                            let mut next = z.next(time, end).map_err(|_| Error::Invalid)?;
                            if z.same_day(end, next).map_err(|_| Error::Invalid)? {
                                next = z.next(time, next).map_err(|_| Error::Invalid)?;
                            }
                            due = Some(next);
                        }
                    } else if end >= t {
                        due = step.filter(|n| *n > 0).map(|n| end + n - (end - t) % n);
                    }
                }
                tx.execute(
                    "UPDATE agent_routines SET enabled=?2,next_due_at=?3 WHERE id=?1",
                    params![id, c.enabled && due.is_some(), due],
                )?;
            }
            result.safe = true;
        }
    }
    if !result.safe {
        result.frozen = old.into_iter().map(|x| x.0).collect();
    }
    tx.commit()?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_store::postgres::fixture::{Database, isolated};
    #[test]
    fn daily_return_counts_only_slots_that_started() {
        let mut copy = rusqlite::Connection::open_in_memory().expect("copy");
        copy.execute_batch("CREATE TABLE agent_routines(id,version,enabled,next_due_at,schedule_kind,interval_ms,local_time,time_zone);
            CREATE TABLE routine_occurrences(routine_id,scheduled_at,trigger_source,status,attempt,reason,retry_at,finished_at);
            INSERT INTO agent_routines VALUES ('r',1,1,36000000,'daily',NULL,'10:00','UTC');
            INSERT INTO routine_occurrences(routine_id,scheduled_at,trigger_source,status,attempt)
                VALUES ('r',32400000,'schedule','cancelled',0), ('r',33000000,'schedule','skipped',0);")
            .expect("daily schedule");
        let ledger = Cutover {
            wid: Uuid::new_v4(),
            cut_epoch: 1,
            authority_epoch: 2,
            frozen_at: 34000000,
            cursors: vec![Cursor {
                id: "r".into(),
                version: 1,
                enabled: true,
                due: Some(36000000),
            }],
            consumed: vec![],
            manual_ids: vec![],
            skipped: vec![],
            unsettled: false,
        };
        for (attempt, expected) in [(0, 36000000_i64), (1, 122400000)] {
            copy.execute(
                "UPDATE routine_occurrences SET attempt=? WHERE status='cancelled'",
                [attempt],
            )
            .expect("attempt");
            assert!(
                prepare_return(&mut copy, (ledger.wid, 1, 2), Some(&ledger), 35000000)
                    .expect("return")
                    .safe
            );
            assert_eq!(
                copy.query_row(
                    "SELECT next_due_at FROM agent_routines WHERE enabled=1",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .expect("due"),
                expected
            );
        }
    }

    #[tokio::test]
    async fn snapshot_requires_frozen_authority_and_no_lease() {
        async fn scenario(db: Database) {
            assert!(routine_cutover(&db.admin, db.wid, 1).await.is_err());
            let store = db.store().await;
            let ctx = core_store::test_support::workspace(db.wid, 1).0;
            let f = ctx
                .claim(&store, &core_store::postgres::fixture::call())
                .await
                .expect("claim");
            db.seed(&store,&ctx,&f,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
        INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
        INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status)
        VALUES(app.current_wid(),'b','personal','local-owner','active');
        INSERT INTO app.inbox(wid,bot_id,owner_id) VALUES(app.current_wid(),'b','local-owner');
        INSERT INTO app.agent_routines(wid,id,bot_id,name,prompt,schedule_kind,interval_ms,time_zone,enabled,next_due_at,version,created_at,task_kind)
        VALUES(app.current_wid(),'r','b','p','x','interval',60000,'UTC',1,60001,1,1,'monitor');
        INSERT INTO app.routine_occurrences(wid,id,routine_id,routine_version,scheduled_at,status,created_at,name,prompt,task_kind,trigger_source,attempt,max_attempts,retry_at)
        VALUES(app.current_wid(),'o','r',1,1,'pending',1,'p','x','monitor','manual',0,5,NULL),
        (app.current_wid(),'o2','r',1,2,'retrying',1,'p','x','monitor','schedule',1,5,5000),
        (app.current_wid(),'o3','r',1,3,'cancelled',1,'p','x','monitor','schedule',0,5,NULL),
        (app.current_wid(),'o4','r',1,4,'skipped',1,'p','x','monitor','schedule',0,5,NULL),
        (app.current_wid(),'o5','r',1,5,'cancelled',1,'p','x','monitor','schedule',1,5,NULL);").await;
            db.phase("FROZEN").await;
            assert!(routine_cutover(&db.admin, db.wid, 1).await.is_err());
            sqlx::query("DELETE FROM control.lease WHERE wid=$1")
                .bind(db.wid)
                .execute(&db.admin)
                .await
                .expect("freeze");
            let mut proof = routine_cutover(&db.admin, db.wid, 1)
                .await
                .expect("controller snapshot");
            assert_eq!(proof.authority_epoch, f.epoch() as i64);
            assert!(!proof.unsettled);
            assert_eq!(proof.skipped.len(), 2);
            proof.consumed.sort();
            assert_eq!(proof.consumed, [("r".into(), 2), ("r".into(), 5)]);
            assert!(routine_cutover(&db.admin, db.wid, 2).await.is_err());
            assert!(routine_cutover(&db.runtime, db.wid, 1).await.is_err());
        }
        isolated(scenario).await;
    }
}
