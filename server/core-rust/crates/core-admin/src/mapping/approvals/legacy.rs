//! Authenticated primary snapshot rows only. No raw fields in errors, logs
//! or derived proofs. The caller verifies source totals again before sealing.
use crate::import::{
    Error, Result,
    commands::approvals::{LegacyApproval, Scope},
};
use core_store::domains::approvals::frozen::{FACTS_SQL, disposition};
use serde_json::Value;
use sqlx::PgConnection;

pub(crate) const VERSION: &str = core_store::domains::approvals::frozen::VERSION;

async fn check_scope(tx: &mut PgConnection, scope: Scope) -> Result<()> {
    let ok: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM app.legacy_approval_scope
           WHERE (wid,batch_id,cut_id,cut_epoch)=($1,$2,$3,$4))",
    )
    .bind(scope.wid)
    .bind(scope.batch)
    .bind(scope.cut_id)
    .bind(scope.cut_epoch)
    .fetch_one(&mut *tx)
    .await?;
    if !ok {
        return Err(Error::BatchConflict);
    }
    sqlx::query("SELECT control.check_writer($1)")
        .bind(scope.wid)
        .execute(&mut *tx)
        .await?;
    Ok(())
}

/// Called after the importer binds its final transaction. The shared lock
/// in the row trigger fences competing inserts up to finish_batch. Source
/// bytes have already been compared on each verify page.
pub(crate) async fn inventory(tx: &mut PgConnection, scope: Scope) -> Result<u64> {
    check_scope(tx, scope).await?;
    let exclusive: bool = sqlx::query_scalar(
        "SELECT pg_try_advisory_xact_lock(hashtextextended('legacy-approval:'||$1::uuid::text,0))",
    )
    .bind(scope.batch)
    .fetch_one(&mut *tx)
    .await?;
    if !exclusive {
        return Err(Error::Busy);
    }
    let (n,ok):(i64,bool)=sqlx::query_as("WITH cards AS (
          SELECT id,tool_call_id FROM app.approvals WHERE wid=$1 AND status='pending'
        ), proofs AS (
          SELECT approval_id,tool_call_id,batch_id,cut_id,cut_epoch FROM app.legacy_approval_proof WHERE wid=$1
        ) SELECT count(*),coalesce(bool_and(a.id IS NOT NULL AND p.approval_id IS NOT NULL
             AND (p.batch_id,p.cut_id,p.cut_epoch)=($2,$3,$4)),true)
          FROM cards a FULL JOIN proofs p ON (p.approval_id,p.tool_call_id)=(a.id,a.tool_call_id)")
        .bind(scope.wid).bind(scope.batch).bind(scope.cut_id).bind(scope.cut_epoch).fetch_one(tx).await?;
    if !ok {
        return Err(Error::Integrity);
    }
    n.try_into().map_err(|_| Error::Integrity)
}

pub(crate) async fn reconcile(
    tx: &mut PgConnection,
    scope: Scope,
    rows: &[LegacyApproval],
    verify: bool,
) -> Result<u64> {
    if rows.len() > 128
        || scope.wid.is_nil()
        || scope.batch.is_nil()
        || scope.cut_id.is_nil()
        || scope.cut_epoch <= 0
        || rows
            .windows(2)
            .any(|r| r[0].approval_id >= r[1].approval_id)
    {
        return Err(Error::Integrity);
    }
    check_scope(tx, scope).await?;
    let keys: Vec<&str> = rows.iter().map(|r| r.approval_id.as_str()).collect();
    let sql = format!(
        "WITH cards AS (SELECT * FROM app.approvals
      WHERE wid=app.current_wid() AND status='pending' AND id=ANY($1)) {FACTS_SQL}"
    );
    let matches: Vec<(Value, Vec<u8>)> =
        sqlx::query_as(&sql).bind(&keys).fetch_all(&mut *tx).await?;
    if matches.len() != rows.len() {
        return Err(Error::Integrity);
    }
    let mut writes = Vec::new();
    for ((v, hash), r) in matches.into_iter().zip(rows) {
        if r.approval_id.is_empty()
            || r.tool_call_id.is_empty()
            || v["id"] != r.approval_id
            || v["call"] != r.tool_call_id
            || v["args"] != r.arguments_json
            || v["envelope"] != r.canonical_envelope
            || v["digest"] != r.argument_hash
            || v["raw"].as_str() != r.authorization_snapshot_json.as_deref()
            || (!v["raw"].is_null() && !v["raw"].is_string())
        {
            return Err(Error::Integrity);
        }
        let decision = disposition(&v).map_err(|_| Error::Integrity)?;
        if v["batch"].is_null() && !verify {
            writes.push(serde_json::json!({"id":r.approval_id,"tool":r.tool_call_id,"task":v["task"],
                "digest":core_domain::domains::identity::hex(&hash),"decision":decision,"mode":v["mode"]}));
        } else if v["saved"] != true
            || v["prior"] != decision
            || v["batch"] != scope.batch.to_string()
            || v["cut"] != scope.cut_id.to_string()
            || v["epoch"] != scope.cut_epoch
        {
            return Err(Error::Integrity);
        }
    }
    if !writes.is_empty() {
        let proposed = writes.len() as u64;
        let n=sqlx::query("INSERT INTO app.legacy_approval_proof
           (wid,batch_id,cut_id,cut_epoch,approval_id,tool_call_id,task_id,fingerprint,disposition,mode_version)
           SELECT $1,$2,$3,$4,id,tool,task,decode(digest,'hex'),decision,mode FROM jsonb_to_recordset($5)
           AS p(id text,tool text,task text,digest text,decision text,mode bigint)")
          .bind(scope.wid).bind(scope.batch).bind(scope.cut_id).bind(scope.cut_epoch).bind(Value::Array(writes))
          .execute(&mut *tx).await?.rows_affected();
        if n != proposed {
            return Err(Error::Integrity);
        }
    }
    Ok(rows.len() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_domain::legacy_digest::{canonical, hash};
    use core_store::postgres::fixture::{Database, isolated};
    use serde_json::json;
    use sqlx::Executor;
    fn source() -> LegacyApproval {
        let source = rusqlite::Connection::open_in_memory().unwrap();
        source.execute_batch("CREATE TABLE approvals(id TEXT PRIMARY KEY,tool_call_id TEXT,argument_hash TEXT,status TEXT);
          CREATE TABLE tool_calls(id TEXT PRIMARY KEY,arguments_json TEXT,canonical_envelope TEXT,argument_hash TEXT,authorization_snapshot_json TEXT);").unwrap();
        let args = json!({"action":"device.exec","deviceId":"dev","command":"pwd"});
        let env = canonical(
            &json!({"version":1,"callId":"call","taskId":"task","botId":"b","capability":"device.exec","targetId":"dev","arguments":args}),
        );
        let digest = hash(&env);
        source
            .execute(
                "INSERT INTO tool_calls VALUES('call',?1,?2,?3,?4)",
                rusqlite::params![
                    canonical(&args),
                    env,
                    digest,
                    r#"{"policyVersion":1,"localPolicyVersion":3}"#
                ],
            )
            .unwrap();
        source
            .execute(
                "INSERT INTO approvals VALUES('card','call',?1,'pending')",
                [digest],
            )
            .unwrap();
        source.query_row("SELECT a.id,c.id,c.arguments_json,c.canonical_envelope,c.argument_hash,c.authorization_snapshot_json FROM approvals a JOIN tool_calls c
            ON c.id=a.tool_call_id AND a.argument_hash=c.argument_hash WHERE a.status='pending'",[],|r|Ok(LegacyApproval{
               approval_id:r.get(0)?,tool_call_id:r.get(1)?,arguments_json:r.get(2)?,canonical_envelope:r.get(3)?,argument_hash:r.get(4)?,authorization_snapshot_json:r.get(5)?
        })).unwrap()
    }
    async fn bound(db: &Database, s: Scope) -> sqlx::Transaction<'static, sqlx::Postgres> {
        let mut tx = db.import.begin().await.unwrap();
        sqlx::query("SELECT set_config('app.wid',$1,true)")
            .bind(db.wid.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("SELECT control.bind_batch($1)")
            .bind(s.batch)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx
    }
    async fn scenario(db: Database) {
        db.phase("IMPORTING").await;
        let mut tx = db.import.begin().await.unwrap();
        sqlx::query("SELECT set_config('app.wid',$1,true)")
            .bind(db.wid.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        let batch =
            sqlx::query_scalar("SELECT control.start_batch(decode(repeat('aa',32),'hex'),$1)")
                .bind(format!("fixture:{VERSION}:64"))
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        let scope = Scope {
            wid: db.wid,
            batch,
            cut_id: db.cut,
            cut_epoch: 1,
        };
        assert!(reconcile(&mut tx, scope, &[], false).await.is_err());
        sqlx::query("SELECT control.bind_batch($1)")
            .bind(batch)
            .execute(&mut *tx)
            .await
            .unwrap();
        assert_eq!(reconcile(&mut tx, scope, &[], true).await, Ok(0));
        assert!(
            reconcile(
                &mut tx,
                Scope {
                    cut_epoch: 2,
                    ..scope
                },
                &[],
                true
            )
            .await
            .is_err()
        );
        assert!(
            reconcile(
                &mut tx,
                Scope {
                    wid: uuid::Uuid::new_v4(),
                    ..scope
                },
                &[],
                true
            )
            .await
            .is_err()
        );
        tx.execute(include_str!(
            "../../../../../fixtures/D09/legacy-primary.sql"
        ))
        .await
        .unwrap();
        assert_eq!(inventory(&mut tx, scope).await, Ok(0));
        let r = source();
        sqlx::query("INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,
            assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,
            argument_hash,status,authorization_snapshot_json,created_at,legacy_seq)
            VALUES(app.current_wid(),'call','task','run','personal','local-owner','conv','b','session','entry','p','device.exec','1',
                'device','dev',$1,$2,$3,'awaiting_approval',$4,2,1)").bind(&r.arguments_json).bind(&r.canonical_envelope)
                .bind(&r.argument_hash).bind(&r.authorization_snapshot_json).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO app.approvals(wid,id,tool_call_id,workspace_id,owner_user_id,argument_hash,bot_policy_version,status,created_at,expires_at,legacy_seq)
            VALUES(app.current_wid(),'card','call','personal','local-owner',$1,1,'pending',2,9007199254740991,1)")
            .bind(&r.argument_hash).execute(&mut *tx).await.unwrap();
        let rows = std::slice::from_ref(&r);
        assert_eq!(inventory(&mut tx, scope).await, Err(Error::Integrity));
        assert_eq!(
            reconcile(&mut tx, scope, rows, true).await,
            Err(Error::Integrity)
        );
        assert_eq!(
            reconcile(&mut tx, scope, &[source(), source()], false).await,
            Err(Error::Integrity)
        );
        tx.commit().await.unwrap();
        let mut tx = bound(&db, scope).await;
        assert_eq!(reconcile(&mut tx, scope, rows, false).await, Ok(1));
        // A concurrent inventory cannot accept a snapshot taken while the
        // last insertion is still uncommitted.
        let mut other = bound(&db, scope).await;
        assert_eq!(inventory(&mut other, scope).await, Err(Error::Busy));
        other.rollback().await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = bound(&db, scope).await;
        assert_eq!(reconcile(&mut tx, scope, rows, false).await, Ok(1));
        assert_eq!(reconcile(&mut tx, scope, rows, true).await, Ok(1));
        assert_eq!(inventory(&mut tx, scope).await, Ok(1));
        // The loader still holds a shared batch lock. A second bound loader
        // must fail *before* even a conflicting primary key can be checked.
        let mut other = bound(&db, scope).await;
        let blocked = sqlx::query(
            "INSERT INTO app.legacy_approval_proof SELECT * FROM app.legacy_approval_proof",
        )
        .execute(&mut *other)
        .await
        .unwrap_err();
        assert_eq!(
            blocked
                .as_database_error()
                .and_then(|e| e.code())
                .as_deref(),
            Some("55P03")
        );
        other.rollback().await.unwrap();
        let disposition: String =
            sqlx::query_scalar("SELECT disposition FROM app.legacy_approval_proof")
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        assert_eq!(disposition, "resume");
        for which in 0..6 {
            let mut bad = source();
            match which {
                0 => bad.authorization_snapshot_json = None,
                1 => bad.arguments_json.push(' '),
                2 => bad.canonical_envelope.push(' '),
                3 => bad.tool_call_id = "elsewhere".into(),
                4 => bad.approval_id = "missing".into(),
                _ => bad.argument_hash = "b".repeat(64),
            }
            assert_eq!(
                reconcile(&mut tx, scope, &[bad], true).await,
                Err(Error::Integrity)
            );
        }
        // Keep the exclusive inventory lock through the seal itself.
        sqlx::query("SELECT control.finish_batch($1)")
            .bind(batch)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = db.import.begin().await.unwrap();
        sqlx::query("SELECT set_config('app.wid',$1,true),set_config('app.batch',$2,true)")
            .bind(db.wid.to_string())
            .bind(batch.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        assert!(reconcile(&mut tx, scope, rows, false).await.is_err());
        tx.rollback().await.unwrap();
    }

    #[tokio::test]
    async fn original_sqlite_bytes_and_bound_importer_required_for_approval_proof() {
        isolated(scenario).await;
    }
}
