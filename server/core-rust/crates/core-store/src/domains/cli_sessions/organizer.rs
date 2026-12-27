//! Material for the library organizer. Both callers lend us their transaction.
//! In particular the external assistant's preflight never opens a writer.
use super::*;
use crate::{domains::library::dependency_stamp, postgres::PgRead};
use core_domain::domains::{
    approvals::sensitive,
    library::{
        Reply,
        projects::folder,
        work::{Batch, Cursor},
    },
};
use std::sync::Arc;

/// D26's Organizer delegates both turn methods to this workspace-scoped source.
pub struct OrganizerTurns {
    cipher: Arc<WorkspaceCipher>,
}

type TurnRow = (String, String, i64, String, Vec<String>, String);

// A ledger survives a transcript reset. Never reconstruct a missing prompt
// from its digest, raw cache, a staging generation or a call to the device.
const TURNS: &str = r#"
 WITH page AS MATERIALIZED (
   SELECT t.wid,t.session_key,t.turn_id,t.ended_at,t.digest_json,coalesce(a.target,x.project) AS project
   FROM app.cli_agent_turns t
   JOIN app.cli_agent_sessions s ON s.wid=t.wid AND s.key=t.session_key
   JOIN unnest($1::text[],$7::text[]) x(session,project) ON x.session=t.session_key
   LEFT JOIN app.matter_aliases a ON a.wid=t.wid AND a.project_key=x.project AND x.project<>''
   WHERE t.wid=app.current_wid()
     AND s.hidden=0 AND t.ended_at IS NOT NULL
     AND (t.ended_at,t.turn_id COLLATE "C")>($2,$3)
     AND ($4::bigint=0 OR (t.ended_at,t.turn_id COLLATE "C")<=($4,$5))
     AND NOT EXISTS(SELECT FROM app.group_cli_sessions g WHERE g.wid=t.wid AND g.session_key=t.session_key)
     AND NOT EXISTS(SELECT FROM app.cli_team_workers w WHERE w.wid=t.wid AND w.session_key=t.session_key)
     AND NOT EXISTS(SELECT FROM app.cli_agent_ops o WHERE o.wid=t.wid AND o.session_key=t.session_key
       AND o.op='start' AND o.status='succeeded' AND (o.created_by LIKE 'team:%' OR o.created_by LIKE 'group:%'
         OR EXISTS(SELECT FROM app.cli_team_dispatches d WHERE d.wid=o.wid AND d.start_op_id=o.id)))
     AND NOT EXISTS(SELECT FROM app.cli_agent_workbench b WHERE b.wid=t.wid AND b.deleted_at IS NOT NULL
       AND (b.session_key=t.session_key OR EXISTS(SELECT FROM app.cli_agent_workbench_segments x
          WHERE x.wid=b.wid AND x.workbench_id=b.id AND x.session_key=t.session_key)))
     AND EXISTS(SELECT FROM app.cli_current_conversation c WHERE c.wid=t.wid AND c.session_key=t.session_key
       AND c.turn_id IN (t.turn_id,t.turn_id||':started'))
   ORDER BY t.ended_at,t.turn_id COLLATE "C",t.session_key LIMIT $6
 )
 SELECT p.session_key,p.turn_id,p.ended_at,p.digest_json,ARRAY(
   SELECT c.body FROM app.cli_current_conversation c WHERE c.wid=p.wid AND c.session_key=p.session_key
     AND c.turn_id IN (p.turn_id,p.turn_id||':started') ORDER BY c.seq,c.ts,c.legacy_seq),p.project
 FROM page p ORDER BY p.ended_at,p.turn_id COLLATE "C",p.session_key"#;

impl OrganizerTurns {
    pub fn new(cipher: impl Into<Arc<WorkspaceCipher>>) -> Self {
        Self {
            cipher: cipher.into(),
        }
    }

    pub fn turns<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        cursor: &'a Cursor,
    ) -> Reply<'a, Option<Batch>> {
        Box::pin(self.batch(tx, cursor))
    }

    pub fn read_turns<'a>(
        &'a self,
        tx: &'a mut PgRead,
        cursor: &'a Cursor,
    ) -> Reply<'a, Option<Batch>> {
        Box::pin(self.batch(tx, cursor))
    }

    async fn batch<M: Send>(&self, tx: &mut PgTx<M>, cursor: &Cursor) -> Result<Option<Batch>> {
        let Cursor {
            key,
            covered,
            retry,
            limit,
            ..
        } = cursor;
        if *limit == 0 || key.is_empty() || unsafe_text(key) {
            return Ok(None);
        }
        // Replaying a bound request must not substitute a later transcript,
        // even when the device reused the same turn IDs and the same text.
        if let Some(binding) = cursor
            .flight
            .as_ref()
            .and_then(|flight| flight.binding.as_ref())
            && (tx.library_job_revision().await?.1 != binding.privacy
                || dependency_stamp(
                    &binding.keys,
                    &tx.library_dependency_versions(&binding.keys).await?,
                ) != binding.versions)
        {
            return Ok(None);
        }
        // Folder keys can contain normalized worktree names and digests. Use
        // D26's resolver, paging only sessions with turns left in this window.
        let mut keys = Vec::new();
        let mut projects = Vec::new();
        let mut after = String::new();
        loop {
            let sessions: Vec<(String, String, Option<String>)> = sqlx::query_as(
                "SELECT s.key,s.cwd,coalesce(s.repo_root,(
                   SELECT r.repo_root FROM app.cli_agent_sessions r
                   WHERE r.wid=s.wid AND r.device_id=s.device_id AND r.repo_root IS NOT NULL AND r.hidden=0
                     AND hashtextextended(r.cwd,0)=hashtextextended(s.cwd,0) AND r.cwd=s.cwd
                   ORDER BY r.last_activity_at DESC,r.key LIMIT 1))
                 FROM app.cli_agent_sessions s
                 WHERE s.wid=app.current_wid() AND s.key>$1 AND s.hidden=0
                   AND EXISTS(SELECT FROM app.cli_agent_turns t WHERE t.wid=s.wid
                     AND t.session_key=s.key AND t.ended_at>=$2 AND ($3::bigint=0 OR t.ended_at<=$3))
                 ORDER BY s.key LIMIT 256",
            )
            .bind(&after)
            .bind(covered.0)
            .bind(retry.0)
            .fetch_all(tx.connection())
            .await
            .map_err(db_error)?;
            let more = sessions.len() == 256;
            if let Some((last, _, _)) = sessions.last() {
                after.clone_from(last);
            }
            for (session, cwd, root) in sessions {
                let (name, loose) = folder(&cwd);
                if name.as_deref() != Some(key.as_str()) || unsafe_text(&session) {
                    continue;
                }
                let (target, loose) = root.as_deref().map(folder).unwrap_or((name, loose));
                let project = if loose {
                    String::new()
                } else {
                    target.unwrap_or_default()
                };
                if !unsafe_text(&project) {
                    keys.push(session);
                    projects.push(project);
                }
            }
            if !more {
                break;
            }
        }
        if projects.is_empty() {
            return Ok(None);
        }
        let rows: Vec<TurnRow> = sqlx::query_as(TURNS)
            .bind(keys)
            .bind(covered.0)
            .bind(&covered.1)
            .bind(retry.0)
            .bind(&retry.1)
            .bind((*limit).min(12) as i64)
            .bind(projects)
            .fetch_all(tx.connection())
            .await
            .map_err(db_error)?;
        let mut batch: Option<Batch> = None;
        let mut last: Option<(i64, String)> = None;
        for (session, id, at, digest, bodies, project) in rows {
            if id.trim().is_empty()
                || id.trim() != id
                || id.encode_utf16().count() > 256
                || unsafe_text(&id)
                || unsafe_text(&project)
                || last
                    .as_ref()
                    .is_some_and(|(time, turn)| *time == at && turn == &id)
            {
                continue;
            }
            if batch
                .as_ref()
                .is_some_and(|selected| selected.project != project)
            {
                break;
            }
            if let Some((prompt, reply)) = self.exchange(&digest, bodies)? {
                let batch = batch.get_or_insert_with(|| Batch {
                    project,
                    turns: Vec::new(),
                });
                batch.turns.push(
                    json!({"ref":format!("cli:{session}:{id}"),"turnId":id,"at":at,
                    "speaker":"user","digestOnly":false,"prompt":prompt,"reply":reply}),
                );
                last = Some((at, id));
            }
        }
        Ok(batch)
    }

    fn exchange(&self, digest: &str, bodies: Vec<String>) -> Result<Option<(String, String)>> {
        let digest: Value = self.cipher.decrypt_json(digest)?;
        if forgotten(&digest) || digest["prompt"].as_str().is_some_and(unsafe_text) {
            return Ok(None);
        }
        let mut prompts = Vec::new();
        let mut reply = String::new();
        let mut final_seen = false;
        for body in bodies {
            let item: Value = self.cipher.decrypt_json(&body)?;
            if forgotten(&item) {
                return Ok(None);
            }
            let Some(text) = item["text"].as_str() else {
                continue;
            };
            match item["kind"].as_str() {
                Some("user") if item["queued"] != true => {
                    if let Some(prompt) = human(text) {
                        prompts.push(prompt.to_owned());
                    }
                }
                Some("assistant")
                    if item["replyPhase"] == "final"
                        || !final_seen && item["replyPhase"].is_null() =>
                {
                    final_seen = item["replyPhase"] == "final";
                    reply = if unsafe_text(text) {
                        String::new()
                    } else {
                        clip(text)
                    };
                }
                _ => {}
            }
        }
        let prompt = prompts.join("\n");
        Ok((!prompt.is_empty() && !unsafe_text(&prompt)).then(|| (clip(&prompt), reply)))
    }
}

fn forgotten(v: &Value) -> bool {
    v == "[已遗忘]"
        || v["forgotten"] == true
        || v["deleted"] == true
        || v["text"] == "[已遗忘]"
        || v["prompt"] == "[已遗忘]"
}
fn unsafe_text(s: &str) -> bool {
    sensitive(s) || s.to_ascii_lowercase().contains("ticket=")
}
fn clip(text: &str) -> String {
    let mut units = 0;
    text.chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= 3000
        })
        .collect()
}
fn human(text: &str) -> Option<&str> {
    let mut text = text.trim();
    while text.starts_with("<nexbot-memory-context") {
        text = text.split_once("</nexbot-memory-context>")?.1.trim();
    }
    if text.is_empty()
        || matches!(text, "查看团队消息" | "提醒汇报" | "继续目标")
        || [
            "[来自 Bot「",
            "[来自协作 Team",
            "[来自自动监督",
            "[NexAgent",
            "<",
            "@[",
        ]
        .iter()
        .any(|p| text.starts_with(p))
        || text.lines().any(|line| line.trim_start().starts_with('>'))
        || text.to_ascii_lowercase().contains("@[quote")
        || text.contains("<!--")
        || text.contains("<agent-message")
        || text.contains("<teammate-message")
    {
        return None;
    }
    Some(text)
}

#[cfg(all(test, feature = "test-support"))]
mod tests;
