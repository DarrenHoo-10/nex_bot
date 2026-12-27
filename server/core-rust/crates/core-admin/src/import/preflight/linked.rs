//! Cross-table decisions use the same immutable snapshot as the row scan.
//! Never treat an absent input table as evidence that a device was deleted.
use super::*;

pub(super) fn inspect(
    src: &Source,
    db: &'static str,
    table: &str,
    columns: &[String],
    out: &mut Findings,
) -> Result<()> {
    match table {
        "cli_agent_abandoned_starts" => abandoned(&src.0, db, out),
        "cli_team_mail" => read_mail(&src.0, db, columns, out),
        _ => Ok(()),
    }
}

fn require_table(conn: &rusqlite::Connection, table: &str) -> Result<()> {
    if !conn
        .prepare_cached(
            "SELECT 1 FROM pragma_table_list WHERE schema='main' AND name=? AND type='table'",
        )?
        .exists([table])?
    {
        return Err(Error::Unmapped);
    }
    Ok(())
}

fn device_hint(id: &str) -> String {
    // store.ts issues UUIDs. Never print arbitrary device names or raw keys.
    if let Ok(uuid) = Uuid::parse_str(id) {
        return uuid.simple().to_string()[20..].to_owned();
    }
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let hash = ring::digest::digest(&SHA256, id.as_bytes());
    format!("sha256-{}", URL_SAFE_NO_PAD.encode(&hash.as_ref()[..9]))
}

fn abandoned(conn: &rusqlite::Connection, db: &'static str, out: &mut Findings) -> Result<()> {
    const TABLE: &str = "cli_agent_abandoned_starts";
    if !conn
        .prepare("SELECT 1 FROM cli_agent_abandoned_starts WHERE stopped=0 OR session_key IS NULL")?
        .exists([])?
    {
        return Ok(());
    }
    require_table(conn, "devices")?;
    let mut stmt = conn.prepare(
        "SELECT a.device_id, d.id IS NULL, d.status, count(*)
         FROM cli_agent_abandoned_starts a LEFT JOIN devices d ON d.id=a.device_id
         WHERE a.stopped=0 OR a.session_key IS NULL
         GROUP BY a.device_id,d.id,d.status ORDER BY a.device_id",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let n: u64 = row.get(3)?;
        let device_id = row.get_ref(0)?.as_str().ok().unwrap_or("");
        let code = if device_id.is_empty() {
            "missing_recovery_key"
        } else if row.get::<_, bool>(1)? {
            "unstopped_deleted"
        } else if row.get_ref(2)?.as_str().ok() == Some("revoked") {
            "unstopped_revoked"
        } else {
            // Both 'bound' and 'enrolling' are live. Fail closed on new states.
            let hint = device_hint(device_id);
            out.devices
                .entry(db)
                .or_default()
                .push(serde_json::json!({"device_hint":hint,"count":n}));
            "unstopped_device"
        };
        out.add_count(db, TABLE, "device_id", code, n);
    }
    Ok(())
}

fn read_mail(
    conn: &rusqlite::Connection,
    db: &'static str,
    columns: &[String],
    out: &mut Findings,
) -> Result<()> {
    // As in team.ts, an explicit outbox id wins over the request lookup.
    // Count distinct outbox entries, including batches of multiple read mails.
    let has = |column: &str| columns.iter().any(|c| c == column);
    let direct = if has("outbox_id") {
        "nullif(m.outbox_id,'')"
    } else {
        "NULL"
    };
    let via_request = has("delivery_request_id") && conn.prepare(&format!(
        "SELECT 1 FROM cli_team_mail m WHERE m.status='read' AND {direct} IS NULL AND nullif(m.delivery_request_id,'') IS NOT NULL"
    ))?.exists([])?;
    let lookup = if via_request {
        require_table(conn, "cli_agent_send_requests")?;
        format!(
            "coalesce({direct},(SELECT nullif(outbox_id,'') FROM cli_agent_send_requests WHERE request_id=nullif(m.delivery_request_id,'')))"
        )
    } else if has("outbox_id")
        && conn
            .prepare(&format!(
                "SELECT 1 FROM cli_team_mail m WHERE m.status='read' AND {direct} IS NOT NULL"
            ))?
            .exists([])?
    {
        direct.to_owned()
    } else {
        return Ok(());
    };
    require_table(conn, "cli_agent_outbox")?;
    // A pending send may also contain unread siblings or an operation id.
    // Neither withdrawing nor reenqueuing that shared row is an import decision.
    let pending = conn.query_row(
        &format!(
            "SELECT count(*) FROM cli_agent_outbox WHERE status='pending' AND id IN (
            SELECT {lookup} FROM cli_team_mail m WHERE m.status='read'
        )"
        ),
        [],
        |r| r.get(0),
    )?;
    out.add_count(
        db,
        "cli_agent_outbox",
        "status",
        "read_mail_pending",
        pending,
    );
    Ok(())
}
