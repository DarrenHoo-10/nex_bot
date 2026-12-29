use super::*;
use core_domain::domains::{
    attachments::Record,
    runtime::{
        media::{MAX_READ_IMAGE_BYTES, allowed_image_mime},
        source::Source,
    },
};

// The runner already knows the MIME before requesting the first byte. Make
// the thumbnail a distinct reference so old raw references keep their MIME.
const WEBP: &str = "attachment-webp:";

fn image(id: String, mime: String, size: i64) -> Option<Media> {
    if !allowed_image_mime(&mime) || !(1..=MAX_READ_IMAGE_BYTES as i64).contains(&size) {
        return None;
    }
    Some(if size > 512 * 1024 {
        Media {
            attachment_ref: format!("{WEBP}{id}"),
            mime: "image/webp".into(),
        }
    } else {
        Media {
            attachment_ref: id,
            mime,
        }
    })
}

impl PgRead {
    // Only Core-bound files on a visible user input. A URL typed in another
    // conversation, a todo grant or a memory hit cannot authorize MediaRead.
    async fn user_images(
        &mut self,
        run: &Run,
        input: Option<&str>,
        file: Option<&str>,
    ) -> Result<Vec<(String, String, i64, String)>> {
        let Some(task) = &run.task else {
            return Ok(vec![]);
        };
        Ok(rows!(self, "SELECT a.id,a.mime,a.size,i.task_id
            FROM app.conversation_inputs i
            JOIN app.chat_visible m ON m.bot_id=i.bot_id AND m.conversation_id=i.conversation_id
              AND m.task_id=i.task_id AND m.source_key='agent-input:'||i.bot_id||':'||i.client_message_id
            JOIN app.chat_attachments a ON (a.wid,a.bot_id,a.message_id,a.session_id)=(i.wid,m.bot_id,m.id,i.sender_session_id)
            JOIN app.runtime_input_deliveries d ON (d.wid,d.input_id)=(i.wid,i.id) AND d.status IN ('pending','applied','consumed')
            JOIN app.run_lease l ON (l.wid,l.conversation_id)=(i.wid,i.conversation_id)
            JOIN app.tasks t ON (t.wid,t.id,t.bot_id)=(l.wid,l.task_id,i.bot_id)
            JOIN app.conversations c ON (c.wid,c.id,c.bot_id)=(l.wid,l.conversation_id,t.bot_id)
            WHERE i.wid=app.current_wid() AND i.conversation_id=$1 AND i.bot_id=$2 AND i.status='accepted'
              AND l.run_id=$3 AND l.generation=$4 AND l.runtime_id=$5 AND l.task_id=$6
              AND l.deadline_ms>$7 AND t.status='running' AND t.run_generation=l.generation AND t.ended_at IS NULL
              AND c.status='open' AND m.role='user' AND m.kind='message' AND m.sender_bot_id IS NULL
              AND (m.workspace_id,m.owner_user_id)=(t.workspace_id,t.owner_user_id)
              AND ($8::text IS NULL OR (i.id=$8 AND i.task_id=l.task_id)) AND ($9::text IS NULL OR a.id=$9)
              AND strpos(m.content,'/api/attachments/'||a.id||')')>0
              AND strpos(i.content_json::jsonb->>'text','/api/attachments/'||a.id||')')>0
              AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=i.task_id)
              AND NOT EXISTS(SELECT FROM app.chat_transcript_erase x WHERE x.wid=i.wid AND x.message_id=m.id)
              AND NOT EXISTS(SELECT FROM app.chat_erase_batch e WHERE e.wid=i.wid AND e.kind='task' AND i.task_id=ANY(e.ids))
              AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE (h.kind='messages' AND h.id=m.id)
                OR (h.kind='tasks' AND h.id=i.task_id))
            ORDER BY a.legacy_seq LIMIT 5",
            &run.conversation, &run.bot, &run.id, run.generation, &run.runtime, task, now(), input, file))
    }

    pub(in crate::domains::runtime) async fn input_images(
        &mut self,
        run: &Run,
        input: &str,
    ) -> Result<Vec<Media>> {
        Ok(self
            .user_images(run, Some(input), None)
            .await?
            .into_iter()
            .filter_map(|(id, mime, size, _)| image(id, mime, size))
            .collect())
    }

    pub async fn model_image(&mut self, run: &Run, reference: &str) -> Result<(Record, bool)> {
        let task = run.task.as_deref().ok_or(CoreError::NotFound)?;
        let id = reference.strip_prefix(WEBP).unwrap_or(reference);
        if id.is_empty()
            || id.len() > 100
            || !id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        {
            return Err(CoreError::NotFound);
        }
        let Some((_, mime, size, source)) = self.user_images(run, None, Some(id)).await?.pop()
        else {
            return Err(CoreError::NotFound);
        };
        let caller = self.tool_caller(task).await?;
        if caller.external
            || matches!(
                caller.source,
                Source::Group | Source::ExternalBot | Source::Unknown | Source::Finance
            )
            || (source != task
                && (!caller.manage_jobs() || !self.tool_caller(&source).await?.manage_jobs()))
        {
            return Err(CoreError::NotFound);
        }
        let projection = image(id.to_owned(), mime, size).ok_or(CoreError::NotFound)?;
        if reference != id && reference != projection.attachment_ref {
            return Err(CoreError::NotFound);
        }
        let row = self.attachment(id).await?.ok_or(CoreError::NotFound)?;
        Ok((row, reference != id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn projected_mime_matches_the_requested_representation() {
        let small = image("a".into(), "image/png".into(), 512 * 1024).unwrap();
        assert_eq!(small.attachment_ref, "a");
        assert_eq!(small.mime, "image/png");
        let big = image("a".into(), "image/jpeg".into(), 512 * 1024 + 1).unwrap();
        assert_eq!(big.attachment_ref, "attachment-webp:a");
        assert_eq!(big.mime, "image/webp");
        for mime in ["image/gif", "image/svg+xml", "video/mp4", "text/plain"] {
            assert!(image("a".into(), mime.into(), 42).is_none());
        }
        for size in [-1, 0, MAX_READ_IMAGE_BYTES as i64 + 1] {
            assert!(image("a".into(), "image/png".into(), size).is_none());
        }
    }
}
