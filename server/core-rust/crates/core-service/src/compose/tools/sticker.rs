use super::*;
use core_store::domains::attachments::Blob;
pub(super) const ENTRIES: &[Entry] = &[local("sticker.save", Private, Direct, run)];
fn run<'a>(w: &'a Workspace, tx: &'a mut PgWrite, c: ToolContext<'a>) -> Pending<'a, Value> {
    Box::pin(async move {
        let op = c.operation;
        let args = json!(op.args);
        let id = args["attachmentId"].as_str().ok_or(CoreError::Invalid)?;
        tx.feishu_sticker_source(&op.task, id).await?;
        let Blob::Local(parts) = tx.attachment_blob(id).await? else {
            return Err(missing("D14 object read"));
        };
        let mut encoded = String::new();
        for part in parts {
            encoded.push_str(&w.cipher.decrypt(&part)?)
        }
        tx.feishu_chat_sticker(&op.task, &op.call_id, &args, &encoded)
            .await
    })
}
