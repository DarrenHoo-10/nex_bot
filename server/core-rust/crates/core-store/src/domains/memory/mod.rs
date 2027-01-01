//! Predicates shared with D26. Bind the trusted legacy owner as $1, the
//! public-audience flag as $2 and, for topics, the acting bot as $3.
//! Always join the live document before reading a chunk, vector, version or count.
pub const DOCUMENT_VISIBLE: &str = r#"
 d.wid=app.current_wid() AND d.workspace_id='personal' AND d.owner_user_id=$1
 AND d.status='active' AND (NOT $2::boolean OR d.access_level IN ('L1','L2'))
 AND (d.source_json::jsonb->>'callId' IS NULL OR NOT EXISTS(
     SELECT FROM (SELECT d.source_json::jsonb->>'callId' AS cid OFFSET 0) k
     JOIN app.tool_calls tc ON tc.wid=d.wid AND tc.id=k.cid
     WHERE (
       EXISTS(SELECT FROM app.memory_pending_targets p WHERE p.wid=tc.wid AND p.kind='tasks' AND p.target_id=tc.task_id)
       OR EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=tc.wid AND f.task_id=tc.task_id
           AND (NOT f.ordinary_deletion OR NOT EXISTS(
             SELECT FROM app.memory_document_reviews a
             WHERE a.wid=d.wid AND a.document_id=d.id AND a.task_id=tc.task_id AND a.call_id=tc.id
               AND a.kept AND a.version=d.version AND a.content_hash=d.content_hash)))
       OR EXISTS(SELECT FROM app.memory_deletion_reviews j
           CROSS JOIN LATERAL jsonb_array_elements_text(j.message_ids::jsonb) id(value)
           JOIN app.message m ON m.id=id.value AND m.wid=tc.wid
           WHERE j.wid=tc.wid AND m.task_id=tc.task_id AND NOT j.shared_only
             AND (d.legacy_seq>j.document_cursor OR d.legacy_seq=ANY(j.deferred_documents))))))
 AND d.id NOT IN (SELECT id FROM app.memory_blocked WHERE kind='documents')
"#;

// A newer edit can predate the withdrawal of an earlier writer. Use the
// durable receipt, not the current source_json, to protect that history.
// A metadata-only book move can also have copied the same body to a new
// version. A keep decision only authorizes the exact live document.
const HISTORY_VISIBLE: &str = r#"
 NOT EXISTS(SELECT FROM app.memory_write_receipts wr
    JOIN app.tool_calls tc ON tc.wid=wr.wid AND tc.id=wr.tool_call_id
    WHERE wr.wid=v.wid AND wr.memory_document_id=v.document_id
      AND (wr.committed_version=v.version OR wr.content_hash=v.content_hash)
      AND (EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=tc.wid AND f.task_id=tc.task_id)
        OR EXISTS(SELECT FROM app.memory_pending_targets p WHERE p.wid=tc.wid AND p.kind='tasks' AND p.target_id=tc.task_id)
        OR EXISTS(SELECT FROM app.memory_pending_reviews j JOIN app.message m
             ON m.wid=j.wid AND m.task_id=tc.task_id AND j.message_ids ? m.id WHERE j.wid=tc.wid)))
"#;

/// At each level, a principal-specific grant wins over '*'. Nearest wins
/// across levels. A revoked topic vetoes even otherwise readable evidence.
pub const TOPIC_CTES: &str = r#"
active_topics AS (
 SELECT t.wid,t.topic_id,t.parent_id,(t.sensitivity='restricted' OR m.sensitivity='restricted') restricted
 FROM app.assistant_topics t JOIN app.assistant_memories m ON m.wid=t.wid AND m.id=t.topic_id
 JOIN app.bots b ON b.wid=m.wid AND b.id=m.bot_id
 WHERE t.wid=app.current_wid() AND t.owner='user' AND m.status='active' AND b.owner_user_id=$1
), ancestors AS (
 SELECT wid,topic_id AS leaf,topic_id,parent_id,restricted,ARRAY[topic_id] AS path FROM active_topics
 UNION ALL
 SELECT a.wid,a.leaf,p.topic_id,p.parent_id,p.restricted,a.path||p.topic_id
 FROM ancestors a JOIN active_topics p ON p.wid=a.wid AND p.topic_id=a.parent_id WHERE NOT p.topic_id=ANY(a.path)
), topic_access AS (
 SELECT a.wid,a.leaf AS topic_id,bool_or(a.restricted) AS restricted,
   (array_agg(u.role ORDER BY cardinality(a.path), (u.principal=$3) DESC)
       FILTER(WHERE u.role IS NOT NULL AND cardinality(a.path)<=3))[1] AS role
 FROM ancestors a LEFT JOIN app.user_topic_access u ON u.wid=a.wid
    AND u.topic_id=a.topic_id AND u.principal IN ('*',$3)
 GROUP BY a.wid,a.leaf
), topic_rights AS (
 SELECT wid,topic_id,coalesce(role<>'none',NOT ($2::boolean AND restricted)) AS readable FROM topic_access
), memory_rights AS (
 SELECT wid,topic_id AS id,readable FROM topic_rights
 UNION ALL
 SELECT e.wid,e.memory_id,t.readable FROM app.assistant_topic_evidence e JOIN topic_rights t ON t.wid=e.wid AND t.topic_id=e.topic_id
 WHERE e.wid=app.current_wid()
)
"#;
pub const TOPIC_VISIBLE: &str = r#"
 (m.bot_id=$3 OR EXISTS(SELECT FROM memory_rights r WHERE r.id=m.id AND r.readable))
 AND NOT EXISTS(SELECT FROM hidden h WHERE h.kind='memories' AND h.ids ? m.id)
 AND NOT EXISTS(SELECT FROM memory_rights r WHERE r.id=m.id AND NOT r.readable)
"#;

use crate::{
    ReadTx,
    postgres::{PgRead, PgTx, PgWrite, db_error},
};
use core_domain::{
    CoreError, Result,
    access::Principal,
    domains::memory::*,
    legacy_digest::{canonical, hash},
};
use serde_json::{Value, json};
use uuid::Uuid;
macro_rules! exec {
 ($tx:expr,$sql:expr $(,$v:expr)* $(,)?)=>{sqlx::query($sql)$(.bind($v))*.execute($tx.connection()).await.map_err(db_error)?.rows_affected()};
}
macro_rules! val {
 ($tx:expr,$sql:expr $(,$v:expr)* $(,)?)=>{sqlx::query_scalar($sql)$(.bind($v))*.fetch_one($tx.connection()).await.map_err(db_error)?};
}
macro_rules! vals {
 ($tx:expr,$sql:expr $(,$v:expr)* $(,)?)=>{sqlx::query_scalar($sql)$(.bind($v))*.fetch_all($tx.connection()).await.map_err(db_error)?};
}
macro_rules! opt {
 ($tx:expr,$sql:expr $(,$v:expr)* $(,)?)=>{sqlx::query_scalar($sql)$(.bind($v))*.fetch_optional($tx.connection()).await.map_err(db_error)?};
}
fn id() -> String {
    Uuid::new_v4().to_string()
}
impl<M: Send> PgTx<M> {
    fn check_owner(&self, owner: &str) -> Result<()> {
        match self.context().principal() {
            Principal::User(user) if user == owner && self.context().session().is_some() => Ok(()),
            Principal::Job(_) | Principal::Device(_) | Principal::ExternalBot(_)
                if owner == "local-owner" =>
            {
                Ok(())
            }
            _ => Err(CoreError::Forbidden),
        }
    }
    fn check_manager(&self, owner: &str) -> Result<()> {
        self.check_owner(owner)?;
        self.check_internal()
    }
    fn check_internal(&self) -> Result<()> {
        match self.context().principal() {
            Principal::User(_) if self.context().session().is_some() => Ok(()),
            Principal::Job(_) => Ok(()),
            _ => Err(CoreError::Forbidden),
        }
    }
    pub async fn memory_bot(&mut self, owner: &str, bot: &str) -> Result<()> {
        self.check_owner(owner)?;
        let exists: bool = val!(
            self,
            "SELECT EXISTS(SELECT FROM app.bots WHERE wid=app.current_wid() AND id=$1 AND owner_user_id=$2 AND status='active')",
            bot,
            owner
        );
        if !exists {
            return Err(error("助手不存在"));
        }
        Ok(())
    }
}
mod approval;
mod editor;
mod platform;
mod read;
mod review;
mod stats;
pub use stats::RetrievalUsage;
mod tools;
mod topic_tool;
mod topics;

mod embedding;
pub mod organizer;
mod privacy;
mod settings;
#[cfg(all(test, feature = "test-support"))]
mod tests;
mod work;
mod writes;
pub use embedding::EmbeddingResult;
pub use privacy::{Erasers, ForgetReview, JournalResult};
pub use review::ReviewMaintenance;
pub use work::{MemoryPlan, MemoryProgress, Ports};
mod agent;
mod attachments;
mod bridge;
pub(crate) use bridge::catalog::CatalogCache;
mod lifecycle;
pub use attachments::{
    BotMemoryOwnership, MemoryAttachmentOwnership, MemoryAttachmentScope, memory_session_target,
    valid_attachment_id,
};
pub use lifecycle::MemoryCleanup;
// a = durable attempt, s = current workspace preferences. Re-enabling
// cannot resurrect a revoked callback, even one sealed before a restart.
macro_rules! attempt_grant {
    () => {
        "(s.enabled=1 AND a.settings_version BETWEEN s.accept_from AND s.version
          AND (a.executor<>'muse' OR (s.allow_platform_muse AND s.memory_model_source='platform'
                AND a.settings_version>=s.muse_from)))"
    };
}
pub mod attempts;
mod chat;
mod cleanup;
mod composition;
pub use composition::{ModelReceipt, ModelTarget, WorkspaceMemory};
mod device;
pub use agent::AgentScope;
pub use cleanup::DedupeWindow;
mod alerts;
mod health;
mod mirrors;
mod project;
pub use bridge::{
    LibraryBridge, LibraryGate, LibraryGrant, LibrarySnapshot, NoteIndexInput, PageVector,
};
pub use health::{
    DEGRADED_MIN_CALLS, HEALTH_INTERVAL_MS, MemoryAlert, STEP_FAILURES, SUMMARY_MIN_CALLS,
};
