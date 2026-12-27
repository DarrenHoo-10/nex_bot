//! Compare D04's legacy copy with the D08 ledger inside SQLite. No body,
//! call id or digest is included in a report or sent across this boundary.
use rusqlite::Connection;
use std::collections::BTreeSet;

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct ReceiptStats {
    pub superseded_receipts: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ReceiptError {
    Source,
    MissingToolBodies { count: u64 },
}
impl From<rusqlite::Error> for ReceiptError {
    fn from(_: rusqlite::Error) -> Self {
        Self::Source
    }
}
impl std::fmt::Display for ReceiptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Source => f.write_str("无法核对设备结果"),
            Self::MissingToolBodies { count } => write!(
                f,
                "有 {count} 条设备调用的正文缺少对应的工具结果，已停止导入"
            ),
        }
    }
}
impl std::error::Error for ReceiptError {}

fn columns(db: &Connection, table: &str) -> Result<BTreeSet<String>, ReceiptError> {
    let mut table_query =
        db.prepare_cached("SELECT type FROM pragma_table_list WHERE schema='main' AND name=?1")?;
    let mut rows = table_query.query([table])?;
    match rows.next()? {
        None => return Ok(BTreeSet::new()),
        Some(row) if row.get_ref(0)?.as_str().ok() == Some("table") => {}
        _ => return Err(ReceiptError::Source),
    }
    let mut stmt = db.prepare_cached("SELECT name FROM pragma_table_xinfo(?1,'main')")?;
    Ok(stmt
        .query_map([table], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

// Preserve the full composite device FK on the legacy schema. During a
// partial schema scan, missing columns already have their own blockers.
const OWNER: &str =
    "t.id=d.id AND t.workspace_id=d.workspace_id AND t.owner_user_id=d.owner_user_id
    AND t.bot_id=d.bot_id AND t.target_kind=d.target_kind AND t.target_kind='device'
    AND t.target_id=d.device_id";

struct Ledger {
    owner: Option<&'static str>,
    has_tool_body: bool,
    has_hashes: bool,
    marked: bool,
}
impl Ledger {
    fn open(db: &Connection) -> Result<Option<Self>, ReceiptError> {
        let d = columns(db, "device_calls")?;
        if d.is_empty() {
            return Ok(None);
        }
        let t = columns(db, "tool_calls")?;
        let owner = if !d.contains("id") || !t.contains("id") {
            None
        } else if ["workspace_id", "owner_user_id", "bot_id", "target_kind"]
            .iter()
            .all(|&name| d.contains(name) && t.contains(name))
            && d.contains("device_id")
            && t.contains("target_id")
        {
            Some(OWNER)
        } else {
            Some("t.id=d.id")
        };
        Ok(Some(Self {
            owner,
            has_tool_body: t.contains("result_json"),
            has_hashes: d.contains("result_hash") && t.contains("result_hash"),
            marked: d.contains("result_in_tool"),
        }))
    }

    fn check(&self, db: &Connection) -> Result<ReceiptStats, ReceiptError> {
        // A flagged row was always read from the tool. Assistant retirement
        // also replaced device bodies with {}. Neither represents a late result.
        let unshared = if self.marked {
            "d.result_in_tool IS NOT 1"
        } else {
            "1"
        };
        let candidates = format!(
            "{unshared} AND d.result_json IS NOT NULL
            AND trim(d.result_json,char(9,10,13,32)) NOT IN ('','null','{{}}')"
        );
        let (missing, superseded_receipts): (u64, u64) =
            if let Some(owner) = self.owner.filter(|_| self.has_tool_body) {
                let same = if self.has_hashes {
                    "t.result_hash=d.result_hash AND t.result_json=d.result_json"
                } else {
                    "0"
                };
                db.query_row(
                    &format!(
                        "SELECT count(*) FILTER (WHERE t.id IS NULL),
                            count(*) FILTER (WHERE t.id IS NOT NULL AND ({same}) IS NOT TRUE)
                     FROM main.device_calls d LEFT JOIN main.tool_calls t ON {owner}
                        AND typeof(t.result_json)='text'
                        AND trim(t.result_json,char(9,10,13,32)) NOT IN ('','null')
                     WHERE {candidates}"
                    ),
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?
            } else {
                (
                    db.query_row(
                        &format!("SELECT count(*) FROM main.device_calls d WHERE {candidates}"),
                        [],
                        |row| row.get(0),
                    )?,
                    0,
                )
            };
        if missing != 0 {
            return Err(ReceiptError::MissingToolBodies { count: missing });
        }
        Ok(ReceiptStats {
            superseded_receipts,
        })
    }
}

/// Read-only preflight against the closed source. A different tool result
/// won the race and is counted, while a missing tool result blocks the import.
pub fn check_receipts(db: &Connection) -> Result<ReceiptStats, ReceiptError> {
    match Ledger::open(db)? {
        Some(ledger) => ledger.check(db),
        None => Ok(ReceiptStats::default()),
    }
}

/// Only for the importer's private copy, before computing its fingerprint.
/// Check and scrub atomically. A second pass changes nothing and counts no
/// additional superseded results.
pub fn prepare_receipts(staging: &mut Connection) -> Result<ReceiptStats, ReceiptError> {
    let tx = staging.transaction()?;
    let Some(ledger) = Ledger::open(&tx)? else {
        return Ok(ReceiptStats::default());
    };
    let stats = ledger.check(&tx)?;
    let owned = match ledger.owner {
        Some(key) => format!(
            "d.received_at IS NOT NULL AND d.status IN ('succeeded','failed')
            AND EXISTS(SELECT 1 FROM main.tool_calls t WHERE {key})"
        ),
        None => "0".into(),
    };
    tx.execute(
        &format!(
            "UPDATE main.device_calls AS d SET result_json='null', result_in_tool=({owned})
         WHERE d.result_json IS NOT 'null' OR d.result_in_tool IS NOT ({owned})"
        ),
        [],
    )?;
    tx.commit()?;
    Ok(stats)
}

#[cfg(test)]
#[path = "receipt_tests.rs"]
mod tests;
