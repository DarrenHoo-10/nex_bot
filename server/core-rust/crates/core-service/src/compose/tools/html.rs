use super::*;
use core_store::domains::conversations::Publication;
pub(super) const ENTRIES: &[Entry] = &[local("html.render", ToolScope::Owner, Direct, run)];
fn run<'a>(w: &'a Workspace, tx: &'a mut PgWrite, c: ToolContext<'a>) -> Pending<'a, Value> {
    Box::pin(async move {
        let op = c.operation;
        let text = op
            .args
            .get("content")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty() && s.encode_utf16().count() <= 500_000)
            .ok_or(CoreError::Invalid)?;
        let text = tx.vault_redact(&w.vault, text).await?;
        let width = text.split(|ch| ch != '`').map(str::len).max().unwrap_or(0) + 1;
        let fence = "`".repeat(width.max(3));
        let content = format!("{fence}html-preview\n{text}\n{fence}");
        let id = tx
            .publish_chat(Publication {
                bot: &c.bot,
                role: "assistant",
                kind: "message",
                content: &content,
                source: &format!("html:{}", op.call_id),
                task: Some(&op.task),
                conversation: Some(&c.conversation),
                sender: None,
            })
            .await?;
        Ok(json!({"messageId":id,"status":"published"}))
    })
}
