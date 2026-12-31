//! Unified CLI mobile-root eligibility and attention snapshot computation.
use super::*;
use std::collections::HashSet;

impl<M: Send> PgTx<M> {
    /// Returns the subset of `keys` that are eligible mobile main sessions.
    ///
    /// Mirrors legacy `markMobileRoots`: excludes hidden, derived (`forkOf`/`sideOf`),
    /// team workers, non-main / child / archived / deleted workbench rows, superseded
    /// workbench segments, sessions started by `team:*` / `bot:*` / `forkFrom`, and
    /// sessions with an open Bot dispatch (`running`/`reviewing`/`needs_user`).
    ///
    /// Callers with live in-memory session views should additionally exclude live
    /// `hidden`, `archived`, `forkOf`, and `sideOf` fields.
    pub async fn cli_mobile_roots(&mut self, keys: &[String]) -> Result<HashSet<String>> {
        if keys.is_empty() {
            return Ok(HashSet::new());
        }
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT s.key
             FROM unnest($1::text[]) AS c(key)
             JOIN app.cli_agent_sessions s
               ON s.wid = app.current_wid() AND s.key = c.key
             WHERE s.hidden = 0 AND NOT s.derived
               AND NOT EXISTS (
                 SELECT 1 FROM app.cli_team_workers tw
                 WHERE tw.wid = s.wid AND tw.session_key = s.key
               )
               AND NOT EXISTS (
                 SELECT 1 FROM app.cli_team_worker_pool tp
                 WHERE tp.wid = s.wid AND tp.session_key = s.key
               )
               AND NOT EXISTS (
                 SELECT 1 FROM app.cli_agent_workbench w
                 WHERE w.wid = s.wid AND w.session_key = s.key
                   AND (w.kind <> 'main'
                        OR w.parent_id IS NOT NULL
                        OR w.archived = 1
                        OR w.deleted_at IS NOT NULL)
               )
               AND NOT EXISTS (
                 SELECT 1 FROM app.cli_agent_workbench_segments seg
                 JOIN app.cli_agent_workbench w
                   ON (w.wid, w.id) = (seg.wid, seg.workbench_id)
                 WHERE seg.wid = s.wid AND seg.session_key = s.key
                   AND w.session_key IS DISTINCT FROM s.key
               )
               AND NOT EXISTS (
                 SELECT 1 FROM app.cli_agent_ops o
                 WHERE o.wid = s.wid AND o.session_key = s.key
                   AND o.op = 'start' AND o.status = 'succeeded'
                   AND (o.created_by LIKE 'team:%'
                        OR o.created_by LIKE 'bot:%'
                        OR (pg_input_is_valid(o.args_json, 'jsonb')
                            AND jsonb_typeof(o.args_json::jsonb) = 'object'
                            AND o.args_json::jsonb->>'forkFrom' IS NOT NULL))
               )
               AND NOT EXISTS (
                 SELECT 1 FROM app.bot_cli_dispatches bd
                 WHERE bd.wid = s.wid AND bd.session_key = s.key
                   AND bd.status IN ('running', 'reviewing', 'needs_user')
               )",
        )
        .bind(keys)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        Ok(rows.into_iter().collect())
    }
}
