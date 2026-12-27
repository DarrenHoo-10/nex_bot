//! Read only bounded, current CLI evidence. Decrypt between caller transactions.
use super::*;
use crate::{ReadTx, domains::library::dependency_stamp, postgres::PgRead};
use core_domain::domains::{
    approvals::sensitive,
    library::{
        Reply,
        projects::folder,
        work::{Batch, Cursor},
    },
};
use std::{collections::HashMap, sync::Arc};
mod pass;
pub use pass::TurnPass;

/// D26's Organizer delegates both turn methods to this workspace-scoped source.
pub struct OrganizerTurns {
    cipher: Arc<WorkspaceCipher>,
}

// Fetch at most five pages of candidate turns. The independent workspace
// window is ordered by the same cursor as the folder, so an unrelated
// session prefix cannot hide a later folder forever.
const PAGES: usize = 5;
const SESSION_WINDOW: usize = 512 * PAGES;
const HALF_ITEMS: i64 = 16;
const HALF_BYTES: i32 = 256 * 1024;
const BATCH_BYTES: i64 = 4 * 1024 * 1024;
type Position = (i64, String);
type Candidate = (i64, String, Option<String>, Option<String>, Option<String>);
type TurnRow = (
    String,
    String,
    i64,
    Uuid,
    String,
    Option<String>,
    Vec<String>,
);

#[derive(PartialEq)]
struct Window {
    wid: Uuid,
    limit: usize,
    rows: Vec<TurnRow>,
    scanned: Option<Position>,
}

fn changed() -> CoreError {
    CoreError::Legacy {
        status: 409,
        code: Some("cli_turns_changed"),
        message: "会话材料已变化，请重新读取".into(),
    }
}

impl OrganizerTurns {
    pub fn new(cipher: impl Into<Arc<WorkspaceCipher>>) -> Self {
        Self {
            cipher: cipher.into(),
        }
    }

    pub(crate) fn dependencies(keys: &[String]) -> Vec<String> {
        keys.iter()
            .filter(|k| k.starts_with("cli_") || k.starts_with("turn:"))
            .cloned()
            .collect()
    }

    /// Prepare an owned D25 read for a later borrowed reader or writer.
    /// The latter rechecks the complete, bounded ciphertext window. The
    /// snapshot is released before any item or digest is decrypted.
    pub async fn prepare(&self, mut tx: PgRead, cursor: &Cursor) -> Result<TurnPass> {
        let pass = TurnPass::default();
        pass.scope(self.read_turns(&mut tx, cursor)).await?;
        drop(tx);
        pass.finish().await?;
        Ok(pass)
    }

    /// Call within TurnPass::scope. A cold writer yields to the job loop,
    /// which commits before calling TurnPass::finish and rechecking.
    pub fn turns<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        cursor: &'a Cursor,
    ) -> Reply<'a, Option<Batch>> {
        Box::pin(self.batch(tx, cursor, false))
    }

    /// For read-only preflight use TurnPass::read around the snapshot
    /// factory, or prepare an owned read and scope the revalidation.
    pub fn read_turns<'a>(
        &'a self,
        tx: &'a mut PgRead,
        cursor: &'a Cursor,
    ) -> Reply<'a, Option<Batch>> {
        Box::pin(self.batch(tx, cursor, true))
    }

    async fn batch<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        cursor: &Cursor,
        read: bool,
    ) -> Result<Option<Batch>> {
        let Cursor {
            key,
            covered,
            retry,
            limit,
            ..
        } = cursor;
        let limit = (*limit).min(12);
        if limit == 0 || key.is_empty() || unsafe_text(key) {
            return Ok(None);
        }
        // A combined D26 stamp cannot identify which dependency changed.
        // Old flights without a separate CLI proof must be re-fetched, not
        // consumed or silently rebound to a different conversation generation.
        if let Some(binding) = cursor.flight.as_ref().and_then(|f| f.binding.as_ref()) {
            let keys = Self::dependencies(&binding.keys);
            if !keys.is_empty() {
                let current =
                    dependency_stamp(&keys, &tx.library_dependency_versions(&keys).await?);
                if binding.turn_versions.as_ref() != Some(&current) {
                    return Err(changed());
                }
            }
        }
        let candidates: Vec<Candidate> = sqlx::query_as(include_str!("organizer/window.sql"))
            .bind(covered.0)
            .bind(&covered.1)
            .bind(retry.0)
            .bind(&retry.1)
            .bind((SESSION_WINDOW + 1) as i64)
            .fetch_all(tx.connection())
            .await
            .map_err(db_error)?;
        let more = candidates.len() > SESSION_WINDOW;
        let mut sessions = Vec::new();
        let mut projects = Vec::new();
        let mut turns = Vec::new();
        let mut folders = HashMap::new();
        let mut scanned = None;
        for (at, id, session, cwd, root) in candidates.into_iter().take(SESSION_WINDOW) {
            if id.trim().is_empty()
                || id.trim() != id
                || id.encode_utf16().count() > 256
                || unsafe_text(&id)
            {
                continue;
            }
            scanned = Some((at, id.clone()));
            let (Some(session), Some(cwd)) = (session, cwd) else {
                continue;
            };
            let project = folders
                .entry((cwd, root))
                .or_insert_with_key(|(cwd, root)| {
                    let (name, loose) = folder(cwd);
                    if name.as_ref() != Some(key) {
                        return None;
                    }
                    let (target, loose) = root.as_deref().map(folder).unwrap_or((name, loose));
                    let project = if loose {
                        String::new()
                    } else {
                        target.unwrap_or_default()
                    };
                    (!unsafe_text(&project)).then_some(project)
                });
            let Some(project) = project else { continue };
            if unsafe_text(&session) {
                continue;
            }
            sessions.push(session);
            projects.push(project.clone());
            turns.push(id);
            if turns.len() == limit * PAGES {
                break;
            }
        }
        let rows: Vec<TurnRow> = if sessions.is_empty() {
            Vec::new()
        } else {
            sqlx::query_as(include_str!("organizer/payload.sql"))
                .bind(&sessions)
                .bind(&turns)
                .bind(&projects)
                .bind(HALF_ITEMS)
                .bind(HALF_BYTES)
                .bind(BATCH_BYTES)
                .fetch_all(tx.connection())
                .await
                .map_err(db_error)?
        };
        if rows.len() < sessions.len() {
            scanned = rows.last().map(|r| (r.2, r.1.clone()));
        } else if !more && turns.len() < limit * PAGES {
            // A split retry can end on a single filtered or removed turn.
            // Once this inclusive interval is exhausted, release its bound.
            scanned = if retry.0 != 0 && retry > covered {
                Some(retry.clone())
            } else {
                rows.last().map(|r| (r.2, r.1.clone()))
            };
        }
        if rows.is_empty() && scanned.is_none() {
            return if cursor.flight.is_some() {
                Err(changed())
            } else {
                Ok(None)
            };
        }
        let frame = Window {
            wid: tx.context().wid(),
            limit,
            rows,
            scanned,
        };
        let result = TurnPass::select(&self.cipher, frame, read)?;
        if let Some(f) = &cursor.flight {
            if let Some(b) = &result {
                if b.turns.is_empty()
                    || (!f.source_hash.is_empty()
                        && core_domain::legacy_digest::hash(
                            &json!([cursor.bot, b.project, b.turns]).to_string(),
                        ) != f.source_hash)
                {
                    return Err(changed());
                }
            } else if !read {
                return Err(changed());
            }
        }
        Ok(result)
    }

    fn decode(&self, window: &Window) -> Result<Option<Batch>> {
        let mut batch: Option<Batch> = None;
        let mut last: Option<(i64, &str)> = None;
        for page in window.rows.chunks(window.limit) {
            for (session, id, at, _, project, digest, bodies) in page {
                let Some(digest) = digest else { continue };
                if unsafe_text(project) || last == Some((*at, id.as_str())) {
                    continue;
                }
                if batch.as_ref().is_some_and(|b| b.project != *project) {
                    break;
                }
                if let Some((prompt, reply)) = self.exchange(digest, bodies.iter())? {
                    let b = batch.get_or_insert_with(|| Batch {
                        project: project.clone(),
                        turns: Vec::new(),
                        scanned: None,
                    });
                    b.turns.push(
                        json!({"ref":format!("cli:{session}:{id}"),"turnId":id,"at":at,
                         "speaker":"user","digestOnly":false,"prompt":prompt,"reply":reply}),
                    );
                    last = Some((*at, id.as_str()));
                }
            }
            if batch.is_some() {
                break;
            }
        }
        Ok(batch.or_else(|| {
            window.scanned.as_ref().map(|end| Batch {
                project: String::new(),
                turns: Vec::new(),
                scanned: Some(end.clone()),
            })
        }))
    }

    fn exchange(
        &self,
        digest: &str,
        bodies: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> Result<Option<(String, String)>> {
        let digest: Value = self.cipher.decrypt_json(digest)?;
        if forgotten(&digest) || digest["prompt"].as_str().is_some_and(unsafe_text) {
            return Ok(None);
        }
        let mut prompts = Vec::new();
        let mut reply = String::new();
        let mut final_seen = false;
        for body in bodies {
            let item: Value = self.cipher.decrypt_json(body.as_ref())?;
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
