use super::*;
pub(super) const ENTRIES: &[Entry] = &[chat_image("sticker.save", Direct, run)];
fn run<'a>(
    _: &'a Workspace,
    tx: &'a mut PgWrite,
    c: ToolContext<'a>,
    input: attachment::ImageInput<'a>,
) -> Pending<'a, Option<Value>> {
    Box::pin(async move {
        let op = c.operation;
        let args = json!(op.args);
        let id = args["attachmentId"].as_str().ok_or(CoreError::Invalid)?;
        let row = tx.feishu_sticker_source(&op.task, id).await?;
        let Some(encoded) = input.read(tx, &row).await? else {
            return Ok(None);
        };
        tx.feishu_chat_sticker(&op.task, &op.call_id, &args, &encoded)
            .await
            .map(Some)
    })
}
