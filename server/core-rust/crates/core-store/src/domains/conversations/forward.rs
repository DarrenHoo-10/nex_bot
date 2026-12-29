use super::*;

use std::collections::HashMap;

// A write transaction owns all staged copies. The D07 publisher binds
// only server-allocated IDs, never IDs parsed out of forwarded Markdown.
pub struct ForwardSnapshot {
    pub objects: Vec<(String, String, String, usize)>,
    pub(crate) client: String,
    pub(crate) bot: String,
    pub(crate) messages: Vec<String>,
    pub(crate) files: Vec<(String, core_wire::domains::attachments::File)>,
}

#[derive(Default)]
pub(crate) struct ForwardFiles {
    pub objects: HashMap<String, (String, String, String)>,
    pub bindings: HashMap<String, Vec<String>>,
}

const BATCH: usize = 64;
const MAX_BYTES: i64 = 4_000_000;

impl PgWrite {
    // Reject a large selection before fetching or rendering any TOASTed text.
    pub(super) async fn check_forward_size(&mut self, bot: &str, ids: &[String]) -> Result<()> {
        let size: i64 = val!(
            self,
            "SELECT coalesce(sum(octet_length(content)),0) FROM app.message
            WHERE bot_id=$1 AND id=ANY($2) AND deleted_ms IS NULL",
            bot,
            ids
        );
        if size > MAX_BYTES {
            return Err(invalid("转发内容过长，请分批转发"));
        }
        Ok(())
    }

    /// Both inboxes are already locked and the caller checked the destination
    /// topic. Allocate one contiguous range, with all batches and the receipt
    /// in the same transaction so failure never publishes a partial forward.
    pub(super) async fn forward_entries(
        &mut self,
        bot: &str,
        topic: Option<&str>,
        selection: &Selection,
        mut entries: Vec<(String, String)>,
        hooks: &Services,
    ) -> Result<()> {
        let mut budget = MAX_BYTES as usize;
        for batch in entries.chunks_mut(BATCH) {
            let ids: Vec<_> = batch.iter().map(|e| e.0.clone()).collect();
            hooks.copy_files(self, bot, batch).await?;
            for ((source, content), original) in batch.iter().zip(ids) {
                if *source != original {
                    return Err(CoreError::Conflict);
                }
                budget = budget
                    .checked_sub(content.len())
                    .ok_or_else(|| invalid("转发内容过长，请分批转发"))?;
            }
        }
        let merged = selection.mode == "merged";
        let (originals, mut bodies): (Vec<_>, Vec<_>) = entries.into_iter().unzip();
        if merged {
            bodies = vec![bodies.join("\n\n")];
        }
        if bodies
            .iter()
            .any(|body| body.encode_utf16().count() > 1_000_000)
        {
            return Err(invalid("转发内容过长，请分批转发"));
        }
        let count = bodies.len() as i64;
        let (owner, first): (String, i64) = get!(
            self,
            "UPDATE app.inbox SET next_seq=next_seq+$2
            WHERE bot_id=$1 RETURNING owner_id,next_seq-$2",
            bot,
            count
        )
        .ok_or(CoreError::Forbidden)?;
        let copies: Vec<_> = (0..count).map(|_| id()).collect();
        for (n, batch) in bodies.chunks(BATCH).enumerate() {
            let start = n * BATCH;
            let keys: Vec<_> = (start..start + batch.len())
                .map(|i| format!("forward:{}:{i}", selection.client_id))
                .collect();
            exec!(self,"INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,content,source_key,created_ms,conversation_id)
                SELECT app.current_wid(),m.id,'personal',$1,$2,$3::bigint+m.pos-1,'user','message',
                       '[转发聊天记录]'||chr(10)||m.body,m.source,$4,
                       coalesce((SELECT root_conversation_id FROM app.agent_topic_children WHERE conversation_id=$5),$5)
                FROM unnest($6::text[],$7::text[],$8::text[]) WITH ORDINALITY AS m(id,body,source,pos)
                ORDER BY m.pos",bot,&owner,first+start as i64,now(),topic,&copies[start..start+batch.len()],batch,keys);
        }
        let linked = if merged {
            vec![copies[0].clone(); originals.len()]
        } else {
            copies
        };
        exec!(self,"INSERT INTO app.chat_copies(wid,original,copy)
            SELECT app.current_wid(),original,copy FROM unnest($1::text[],$2::text[]) AS p(original,copy)",
            &originals,&linked);
        let mut bindings = std::mem::take(&mut self.forward_files().bindings);
        if !bindings.is_empty() {
            let session = self
                .context()
                .session()
                .ok_or(CoreError::Unauthorized)?
                .id
                .clone();
            for (source, message) in originals.iter().zip(linked) {
                if let Some(ids) = bindings.remove(source) {
                    self.bind_attachments(&ids, bot, &session, &message).await?;
                }
            }
            if !bindings.is_empty() {
                return Err(CoreError::Conflict);
            }
        }
        Ok(())
    }
}
