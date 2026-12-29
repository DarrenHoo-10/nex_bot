//! D09 handoff is private to the stopped primary cut. Never infer a missing
//! legacy approval from live PG rows. Importing the original card is not an
//! authorization to resume its tool.
use super::*;
use sqlx::PgConnection;

const PAGE: i64 = 128;

#[derive(Clone, Copy)]
pub(crate) struct Scope {
    pub wid: Uuid,
    pub batch: Uuid,
    pub cut_id: Uuid,
    pub cut_epoch: i64,
}

// No Debug, logs or serialization. Retain the original text, including spacing,
// duplicate fields and NULL, for D09's strict decoder.
pub(crate) struct LegacyApproval {
    pub approval_id: String,
    pub tool_call_id: String,
    pub arguments_json: String,
    pub canonical_envelope: String,
    pub argument_hash: String,
    pub authorization_snapshot_json: Option<String>,
}

use crate::mapping::approvals::legacy;
pub(super) const VERSION: &str = legacy::VERSION;
pub(super) const TABLE: &str = "legacy_approval_proof";

type Facts = (
    String,
    String,
    i64,
    i64,
    i64,
    Option<String>,
    Option<i64>,
    Option<i64>,
);
pub(super) struct Page {
    rows: Vec<LegacyApproval>,
    facts: Vec<Facts>,
}
impl std::ops::Deref for Page {
    type Target = [LegacyApproval];
    fn deref(&self) -> &Self::Target {
        &self.rows
    }
}

pub(super) fn page(db: &rusqlite::Connection, after: &str) -> Result<Page> {
    let mut q=db.prepare_cached(
        "SELECT a.id,a.tool_call_id,t.arguments_json,t.canonical_envelope,t.argument_hash,t.authorization_snapshot_json,
            a.workspace_id,a.owner_user_id,a.version,t.version,a.bot_policy_version,a.device_grant_id,a.grant_version,
            a.local_policy_version,t.digest_version
         FROM approvals a LEFT JOIN tool_calls t
           ON (t.id,t.workspace_id,t.owner_user_id,t.argument_hash)=
              (a.tool_call_id,a.workspace_id,a.owner_user_id,a.argument_hash)
         WHERE a.status='pending' AND a.id COLLATE BINARY>?1 ORDER BY a.id COLLATE BINARY LIMIT ?2")?;
    let mut cursor = q.query((after, PAGE))?;
    let mut rows = Vec::new();
    let mut facts = Vec::new();
    while let Some(r) = cursor.next()? {
        let key: Facts = (
            r.get(6)?,
            r.get(7)?,
            r.get(8)?,
            r.get(9)?,
            r.get(10)?,
            r.get(11)?,
            r.get(12)?,
            r.get(13)?,
        );
        let grant = match (&key.5, key.6, key.7) {
            (None, None, None) => true,
            (Some(id), Some(a), Some(b)) => !id.trim().is_empty() && a > 0 && b > 0,
            _ => false,
        };
        let item = LegacyApproval {
            approval_id: r.get(0)?,
            tool_call_id: r.get(1)?,
            arguments_json: r.get(2)?,
            canonical_envelope: r.get(3)?,
            argument_hash: r.get(4)?,
            authorization_snapshot_json: r.get(5)?,
        };
        if !grant
            || key.0 != "personal"
            || key.1 != "local-owner"
            || key.2 < 1
            || key.3 < 1
            || key.4 < 1
            || r.get::<_, i64>(14)? != 1
            || item.approval_id.trim().is_empty()
            || item.tool_call_id.trim().is_empty()
            || item.argument_hash.len() != 64
            || !item
                .argument_hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(Error::Integrity);
        }
        rows.push(item);
        facts.push(key);
    }
    Ok(Page { rows, facts })
}

async fn compare(tx: &mut PgConnection, scope: Scope, page: &Page) -> Result<()> {
    use sqlx::Row;
    let ids: Vec<_> = page.iter().map(|a| a.approval_id.as_str()).collect();
    let actual=sqlx::query(
        r#"SELECT a.id,a.tool_call_id,t.arguments_json,t.canonical_envelope,t.argument_hash,t.authorization_snapshot_json,
                  a.workspace_id,a.owner_user_id,a.version,t.version,a.bot_policy_version,
                  a.device_grant_id,a.grant_version,a.local_policy_version
             FROM app.approvals a JOIN app.tool_calls t
               ON (t.wid,t.id,t.workspace_id,t.owner_user_id,t.argument_hash)=
                  (a.wid,a.tool_call_id,a.workspace_id,a.owner_user_id,a.argument_hash)
             WHERE a.wid=$1 AND a.id=ANY($2) AND a.status='pending' AND t.digest_version=1
             ORDER BY a.id COLLATE "C""#)
        .bind(scope.wid).bind(ids).fetch_all(tx).await?;
    if actual.len() != page.len() {
        return Err(Error::Integrity);
    }
    for ((a, expected), r) in page.iter().zip(&page.facts).zip(actual) {
        let key: Facts = (
            r.try_get(6)?,
            r.try_get(7)?,
            r.try_get(8)?,
            r.try_get(9)?,
            r.try_get(10)?,
            r.try_get(11)?,
            r.try_get(12)?,
            r.try_get(13)?,
        );
        if key != *expected
            || r.try_get::<&str, _>(0)? != a.approval_id
            || r.try_get::<&str, _>(1)? != a.tool_call_id
            || r.try_get::<&str, _>(2)? != a.arguments_json
            || r.try_get::<&str, _>(3)? != a.canonical_envelope
            || r.try_get::<&str, _>(4)? != a.argument_hash
            || r.try_get::<Option<&str>, _>(5)? != a.authorization_snapshot_json.as_deref()
        {
            return Err(Error::Integrity);
        }
    }
    Ok(())
}

pub(super) struct Verified {
    scope: Scope,
    pending: u64,
    proofs: u64,
}

impl Verified {
    pub(super) async fn check(&self, tx: &mut PgConnection, batch: Uuid) -> Result<()> {
        let s = self.scope;
        let total: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.approvals WHERE wid=$1 AND status='pending'",
        )
        .bind(s.wid)
        .fetch_one(&mut *tx)
        .await?;
        if s.batch != batch || total as u64 != self.pending {
            return Err(Error::Integrity);
        }
        // inventory also takes the exclusive advisory fence paired with
        // the proof trigger. The batch lock is held until finish_batch.
        if self.proofs != self.pending || legacy::inventory(tx, s).await? != self.pending {
            return Err(Error::Integrity);
        }
        Ok(())
    }
}

// Called after checked table projections and session reconstruction. Every
// attempt, including a restart, begins from the same immutable source.
pub(super) async fn schedule(
    conn: &mut PgConnection,
    dst: &target::Destination,
    req: &Request,
    report: &Report,
    progress: &mut impl FnMut(&Report) -> bool,
) -> Result<Verified> {
    let scope = Scope {
        wid: req.wid,
        batch: dst.batch,
        cut_id: req.cut_id,
        cut_epoch: req.cut_epoch,
    };
    req.validate(Action::Primary)?;
    if report.batch != scope.batch
        || scope.batch.is_nil()
        || scope.cut_id.is_nil()
        || scope.cut_epoch <= 0
    {
        return Err(Error::Integrity);
    }
    let paths = req.paths(Action::Primary);
    let pin = source::Pinned::open(&paths[0])?;
    let db = source::Source::reader(&paths[0])?;
    if contract::source_digest(&paths)?.0 != req.source_hash.as_deref().ok_or(Error::Invalid)? {
        return Err(Error::Integrity);
    }
    pin.check(&paths[0])?;
    source::migration_version(&db.0)?;
    let pending: u64 = db.0.query_row(
        "SELECT count(*) FROM approvals WHERE status='pending'",
        [],
        |r| r.get(0),
    )?;
    let mut proofs = 0;
    for verify in [false, true] {
        let mut cursor = String::new();
        let mut scanned = 0;
        let mut count = 0;
        while scanned < pending {
            let rows = page(&db.0, &cursor)?;
            cursor = rows.last().ok_or(Error::Integrity)?.approval_id.clone();
            if !progress(report) {
                return Err(Error::Interrupted);
            }
            let mut tx = dst.transaction(conn).await?;
            compare(&mut tx, scope, &rows).await?;
            let n = legacy::reconcile(&mut tx, scope, &rows, verify).await?;
            if n != rows.len() as u64 {
                return Err(Error::Integrity);
            }
            if verify {
                tx.rollback().await?;
            } else {
                tx.commit().await?;
            }
            scanned += rows.len() as u64;
            count += n;
        }
        if scanned != pending || (verify && count != proofs) {
            return Err(Error::Integrity);
        }
        proofs = count;
    }
    pin.check(&paths[0])?;
    Ok(Verified {
        scope,
        pending,
        proofs,
    })
}
