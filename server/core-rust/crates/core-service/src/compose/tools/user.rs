use super::*;
use core_domain::domains::conversations::invalid;
use core_store::domains::{attachments::Blob, bots::PreparedAvatar};
pub(super) const ENTRIES: &[Entry] = &[local("user.avatar", Private, ToolGate::Standard, run)];
fn run<'a>(w: &'a Workspace, tx: &'a mut PgWrite, c: ToolContext<'a>) -> Pending<'a, Value> {
    Box::pin(async move {
        let args = json!(c.operation.args);
        if args.get("on").is_some()
            || args.get("animated").is_some()
            || args.get("name").is_some() == args.get("attachmentId").is_some()
        {
            return Err(CoreError::Invalid);
        }
        let file = args["attachmentId"].as_str();
        let (content, version) = tx.avatar_input(&c, file).await?;
        let links = regex::Regex::new(r"!?\[[^\]\n]*\]\(\s*/api/attachments/[^)]+\)")
            .map_err(|_| CoreError::Internal)?;
        if links
            .replace_all(&content, "")
            .trim_matches(|c: char| c.is_whitespace() || c == '>')
            .is_empty()
        {
            return Err(invalid("请在私聊中明确说明要修改头像"));
        }
        let (appearance, label) = if let Some(id) = file {
            let Blob::Local(parts) = tx.attachment_blob(id).await? else {
                return Err(missing("D14 object read"));
            };
            let mut encoded = String::new();
            for p in parts {
                encoded.push_str(&w.cipher.decrypt(&p)?)
            }
            let (_, bytes) = core_domain::domains::bots::avatar(&encoded)?;
            let (width, height) = ::image::ImageReader::new(std::io::Cursor::new(bytes))
                .with_guessed_format()
                .map_err(|_| CoreError::Invalid)?
                .into_dimensions()
                .map_err(|_| CoreError::Invalid)?;
            if !(1..=40_000_000).contains(&(u64::from(width) * u64::from(height))) {
                return Err(CoreError::Invalid);
            }
            let image = PreparedAvatar::new(&w.cipher, &json!({"data":encoded}))?;
            let item = tx.upload_avatar(&*w.bots, image).await?;
            (json!({"kind":"custom","id":item["id"]}), "自定义头像")
        } else {
            let name = args["name"].as_str().ok_or(CoreError::Invalid)?;
            let (id, label) = [
                ("shades", "墨镜"),
                ("cap", "蓝帽"),
                ("hoops", "金环"),
                ("beanie", "红帽"),
                ("breeze", "晚风"),
                ("beat", "节拍"),
            ]
            .into_iter()
            .find(|(id, label)| *id == name || *label == name)
            .ok_or(CoreError::Invalid)?;
            (json!({"kind":"preset","id":id}), label)
        };
        let old = tx.replace_user_avatar(&appearance, version).await?;
        let new = core_domain::domains::bots::custom(&appearance);
        tx.lock_avatar_change(old.as_deref(), new).await?;
        if let Some(old) = old.filter(|id| Some(id.as_str()) != new) {
            tx.drop_avatar(&old, None).await?
        }
        Ok(json!({"ok":true,"name":label}))
    })
}
