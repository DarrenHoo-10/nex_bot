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
        "device_calls" => device_results(&src.0, db, columns, out),
        _ => Ok(()),
    }
}

/// Share one ledger check between the inventory and first-cut entry points.
/// Neither caller should rescan device bodies while projecting mapping rows.
pub(in crate::import) fn receipt_summary(
    conn: &rusqlite::Connection,
) -> std::result::Result<
    crate::mapping::devices::receipts::ReceiptStats,
    crate::mapping::devices::receipts::ReceiptError,
> {
    #[cfg(test)]
    super::RECEIPT_SCANS.with(|scans| scans.set(scans.get() + 1));
    crate::mapping::devices::receipts::check_receipts(conn)
}

fn device_results(
    conn: &rusqlite::Connection,
    db: &'static str,
    columns: &[String],
    out: &mut Findings,
) -> Result<()> {
    // scan_table reports missing columns independently.
    if !columns.iter().any(|name| name == "result_json") {
        return Ok(());
    }
    use crate::mapping::devices::receipts::ReceiptError;
    match receipt_summary(conn) {
        Ok(stats) if stats.superseded_receipts > 0 => {
            out.carry.push(serde_json::json!({
                "db":db, "table":"device_calls", "column":"result_json",
                "check":"superseded_receipts", "count":stats.superseded_receipts
            }));
        }
        Ok(_) => {}
        Err(ReceiptError::MissingToolBodies { count }) => out.add_count(
            db,
            "device_calls",
            "result_json",
            "missing_tool_result",
            count,
        ),
        Err(ReceiptError::Source) => return Err(Error::Source),
    }
    Ok(())
}

fn has_table(conn: &rusqlite::Connection, table: &str) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT 1 FROM pragma_table_list WHERE schema='main' AND name=? AND type='table'",
        )?
        .exists([table])?)
}

fn require_table(conn: &rusqlite::Connection, table: &str) -> Result<()> {
    if !has_table(conn, table)? {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::tests::CopyDb;

    const LEGACY: &str = include_str!("../../../../../fixtures/D04/legacy.sql");
    const TOOLS: &str = "
        CREATE TABLE tool_calls(id TEXT PRIMARY KEY,workspace_id TEXT,owner_user_id TEXT,
            bot_id TEXT,target_kind TEXT,target_id TEXT,result_json TEXT);";

    fn report(sql: &str) -> serde_json::Value {
        let copy = CopyDb::new(&format!("{LEGACY}{sql}"));
        let src = Source::reader(&copy.0).unwrap();
        let mut findings = Findings::default();
        scan_table(&src, "core", "device_calls", "table", None, &mut findings).unwrap();
        findings.classify();
        findings.output()
    }

    fn blockers(sql: &str) -> Vec<serde_json::Value> {
        report(sql)["blockers"].as_array().unwrap().clone()
    }

    #[test]
    fn superseded_receipts_are_counted_without_blocking_or_printing_either_result() {
        let output = report(&format!(
            r#"{TOOLS}
            ALTER TABLE tool_calls ADD COLUMN result_hash TEXT;
            INSERT INTO tool_calls VALUES('op','w','u','bot','device','dev','"cancel-marker"','hash-tool');
            UPDATE device_calls SET result_json='"late-marker"',result_hash='hash-device',
                status='succeeded',received_at=42,result_in_tool=0;"#
        ));
        assert_eq!(output["blockers"], serde_json::json!([]));
        assert_eq!(output["carry"][0]["check"], "superseded_receipts");
        assert_eq!(output["carry"][0]["count"], 1);
        let text = output.to_string();
        assert!(
            !text.contains("marker")
                && !text.contains("hash-device")
                && !text.contains("hash-tool")
        );
    }

    #[test]
    fn device_results_report_one_redacted_count_for_all_missing_bodies() {
        let problems = blockers(&format!(
            r#"{TOOLS}
            UPDATE device_calls SET result_json='{{"text":"private-marker"}}',status='succeeded';
            INSERT INTO device_calls(id,workspace_id,owner_user_id,bot_id,target_kind,device_id,status,result_json)
              VALUES ('missing','w','u','bot','device','dev','failed','"null"'),
                     ('empty','w','u','bot','device','dev','succeeded','[]'),
                     ('sql-null','w','u','bot','device','dev','succeeded','42'),
                     ('wrong-owner','w','u','bot','device','dev','succeeded','false'),
                     ('wrong-device','w','u','bot','device','dev','succeeded','0'),
                     ('valid','w','u','bot','device','dev','succeeded','"null"');
            INSERT INTO tool_calls VALUES
               ('op','w','u','bot','device','dev',char(10)||'null'||char(9)),
               ('empty','w','u','bot','device','dev',''),
               ('sql-null','w','u','bot','device','dev',NULL),
               ('wrong-owner','w','other','bot','device','dev','{{}}'),
               ('wrong-device','w','u','bot','device','different','{{}}'),
               ('valid','w','u','bot','device','dev','"null"');"#
        ));
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0]["check"], "missing_tool_result");
        assert_eq!(problems[0]["count"], 6);
        let output = problems[0].to_string();
        assert!(!output.contains("private-marker") && !output.contains("wrong-owner"));
    }

    #[test]
    fn device_results_match_ids_even_when_the_schema_scan_reports_missing_columns() {
        let missing = blockers(
            "CREATE TABLE tool_calls(id TEXT PRIMARY KEY);
            UPDATE device_calls SET status='succeeded', result_json='42';",
        );
        assert_eq!(missing[0]["count"], 1);
        assert!(
            blockers(
                "CREATE TABLE tool_calls(id TEXT PRIMARY KEY,result_json TEXT);
            INSERT INTO tool_calls VALUES('op','false');
            UPDATE device_calls SET status='succeeded',result_json='false';"
            )
            .is_empty()
        );
    }

    #[test]
    fn device_results_distinguish_missing_tool_table_from_an_empty_device_result() {
        let problems = blockers("UPDATE device_calls SET status='succeeded',result_json='42';");
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0]["check"], "missing_tool_result");
        assert_eq!(problems[0]["count"], 1);
        assert!(blockers("UPDATE device_calls SET status='cancelled',result_json='  null  ',result_in_tool=1;").is_empty());
        assert!(
            blockers(
                "UPDATE device_calls SET status='succeeded',result_json='{}',result_in_tool=0;"
            )
            .is_empty()
        );
        assert!(
            blockers(
                "UPDATE device_calls SET status='cancelled',result_json=NULL,result_in_tool=1;"
            )
            .is_empty()
        );
    }
}
