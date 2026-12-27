//! Split the old shared cursor before hashing target rows. The input cursor,
//! source hash and progress counters still describe one physical SQLite row.
use super::*;

pub(super) fn mapped(m: &Mapping) -> bool {
    m.source == "message_deletion_jobs" && m.target == "app.message_deletion_jobs"
}

pub(super) fn project(m: &Mapping, mut job: Vec<Value>, rows: &mut Vec<Vec<Value>>) -> Result<()> {
    if job[m.index("completed_at")?] == Value::Null {
        let id = m.index("id")?;
        let Value::Text(key) = &job[id] else {
            return Err(Error::Invalid);
        };
        // Native groups have their own cleanup queue. Never apply a group
        // message id to an unrelated personal inbox with the same id.
        if key.is_empty()
            || key.starts_with("memory:")
            || job[m.index("group_id")?] != Value::Null
            || !matches!(&job[m.index("bot_id")?], Value::Text(s) if !s.is_empty())
        {
            return Err(Error::Invalid);
        }
        let review = format!("memory:{key}");
        let Value::Text(data) = &job[m.index("message_ids")?] else {
            return Err(Error::Invalid);
        };
        let ids: Vec<String> = serde_json::from_str(data).map_err(|_| Error::Invalid)?;
        if ids.is_empty() || ids.iter().any(String::is_empty) {
            return Err(Error::Invalid);
        }
        for field in [
            "cursor",
            "document_cursor",
            "ledger_cursor",
            "next_attempt",
            "attempts",
        ] {
            job[m.index(field)?] = Value::Integer(0);
        }
        rows.push(job.clone());
        job[id] = Value::Text(review);
    }
    rows.push(job);
    Ok(())
}

// Only rebuild work for a verified legacy deletion. The importer is
// append-only. Replay must also detect a wrong scope or an extra stale page.
pub(super) async fn recover_pages(tx: &mut sqlx::PgConnection) -> Result<()> {
    const PAGES: &str = "WITH pending AS (
      SELECT j.wid,j.id AS job_id,j.bot_id AS scope,i.id,i.n
      FROM app.message_deletion_jobs j
      CROSS JOIN LATERAL jsonb_array_elements_text(j.message_ids::jsonb) WITH ORDINALITY i(id,n)
      WHERE j.wid=app.current_wid() AND j.completed_at IS NULL AND NOT starts_with(j.id,'memory:')
    ), pages AS (
      SELECT wid,job_id,1+(n-1)/64 AS part,'message'::text AS kind,scope,
             array_agg(id ORDER BY n) AS ids,0::bigint AS epoch,true AS hard
      FROM pending GROUP BY wid,job_id,scope,(n-1)/64
    )";
    let invalid: bool = sqlx::query_scalar(&format!("{PAGES}
      SELECT EXISTS(SELECT FROM pending p WHERE NOT EXISTS(
        SELECT FROM app.message m WHERE (m.wid,m.id,m.bot_id)=(p.wid,p.id,p.scope) AND m.deleted_ms IS NOT NULL))"))
      .fetch_one(&mut *tx).await?;
    if invalid {
        return Err(Error::Integrity);
    }
    sqlx::query(&format!(
        "{PAGES} INSERT INTO app.chat_erase_batch(wid,job_id,part,kind,scope,ids,epoch,hard)
        SELECT * FROM pages ON CONFLICT DO NOTHING"
    ))
    .execute(&mut *tx)
    .await?;
    let mismatch: bool = sqlx::query_scalar(&format!("{PAGES}, actual AS (
        SELECT wid,job_id,part,kind,scope,ids,epoch,hard FROM app.chat_erase_batch WHERE wid=app.current_wid())
        SELECT EXISTS((TABLE pages EXCEPT TABLE actual) UNION ALL (TABLE actual EXCEPT TABLE pages))"))
        .fetch_one(tx).await?;
    if mismatch {
        return Err(Error::Integrity);
    }
    Ok(())
}
