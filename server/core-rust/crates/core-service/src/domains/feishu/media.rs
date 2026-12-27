use super::*;
use crate::domains::attachments::Files;
use core_domain::domains::attachments::upload;
use core_store::postgres::PgStore;
use jobs::Run;
use std::collections::HashSet;

pub(super) struct Reader<'a> {
    pub cfg: &'a Feishu,
    pub scope: Option<&'a Scope>,
    pub private: Option<transport::Api>,
    pub app: &'a str,
    pub chat: &'a str,
    pub group: bool,
    pub message: &'a str,
    pub parent: Option<&'a str>,
}
impl Reader<'_> {
    pub async fn prepare(&mut self, store: &PgStore, ctx: &WorkspaceContext) -> Result<()> {
        if self.scope.is_none() {
            self.cfg.permit(self.app)?;
            let creds = store
                .read(ctx)
                .await?
                .private_credentials(self.app, &self.cfg.cipher)
                .await?;
            self.private = Some(creds.authenticate().await?);
        }
        Ok(())
    }
    pub async fn get(&self, resource: Resource) -> Result<Value> {
        if let Some(scope) = self.scope {
            self.cfg
                .shared(self.app)?
                .link
                .post(
                    COMMAND,
                    &Command::Read {
                        scope: scope.clone(),
                        message_id: self.message.into(),
                        resource,
                    },
                )
                .await
        } else {
            self.cfg.permit(self.app)?;
            self.private
                .as_ref()
                .ok_or(CoreError::MissingService)?
                .resource(self.chat, self.group, self.message, self.parent, &resource)
                .await
        }
    }
    pub async fn members(&self) -> Result<Value> {
        member_pages(|page| self.get(Resource::Members { page })).await
    }
}
async fn member_pages<F: Future<Output = Result<Value>>>(
    mut fetch: impl FnMut(Option<String>) -> F,
) -> Result<Value> {
    let mut members = json!({});
    let mut page = None;
    let mut seen = HashSet::new();
    loop {
        let v = fetch(page).await?;
        for item in v["items"].as_array().ok_or(CoreError::Invalid)? {
            let id = value(&item["open_id"]);
            let name = value(&item["name"]).trim();
            if !id.is_empty() && !name.is_empty() {
                members[id] = clip(name, 80).into()
            }
        }
        let Some(token) = v["next"].as_str() else {
            return Ok(members);
        };
        if token.is_empty() || !seen.insert(token.to_owned()) {
            return Err(CoreError::Busy);
        }
        page = Some(token.to_owned());
    }
}
pub(super) fn prepare_image(
    files: &Files,
    bot: &str,
    name: &str,
    image: &Value,
) -> Result<(core_domain::domains::attachments::Upload, Option<String>)> {
    let ext = match value(&image["mime"]) {
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/png" => "png",
        _ => return Err(CoreError::Invalid),
    };
    let upload = upload(
        &json!({"name":format!("{name}.{ext}"),"botId":bot,"data":image["base64"]}),
        &files.key,
    )?;
    let object = files
        .objects
        .as_ref()
        .map(|store| store.key(&upload.file.id))
        .transpose()?;
    Ok((upload, object))
}
pub(super) async fn collect(
    r: &Run,
    cfg: &Feishu,
    x: &Inbound,
    input: &mut Option<Value>,
) -> Result<Media> {
    let store = r.state.store()?;
    let payload: Value = serde_json::from_str(&x.payload).map_err(|_| CoreError::Invalid)?;
    let m = &payload["message"];
    let group = x.chat_type == "group";
    let native = message_type(m) == "sticker";
    let parent = m["parent_id"].as_str().filter(|s| !s.is_empty());
    let mut media = Media::default();
    let keys = image_keys(m);
    let refresh = group
        && store
            .read(&r.context)
            .await?
            .feishu_need_members(&x.app_id, &x.chat_id)
            .await?;
    if keys.is_empty() && parent.is_none() && !refresh && !native {
        return Ok(media);
    }
    let bot = if x.binding.is_some() {
        cfg.shared(&x.app_id)?.bot.clone()
    } else {
        match store.read(&r.context).await?.feishu_media_bot(x).await {
            Ok(bot) => bot,
            Err(CoreError::Forbidden) => return Ok(media),
            Err(e) => return Err(e),
        }
    };
    let mut reader = Reader {
        cfg,
        scope: x.binding.as_ref(),
        private: None,
        app: &x.app_id,
        chat: &x.chat_id,
        group,
        message: &x.message_id,
        parent,
    };
    let ready = reader.prepare(store, &r.context).await.is_ok();
    if let Some(id) = parent {
        media.parent = store
            .read(&r.context)
            .await?
            .feishu_local_quote(x, id)
            .await?;
        if media.parent.is_none() && ready {
            media.parent = reader.get(Resource::Quote).await.ok()
        }
    }
    if refresh && ready {
        media.members = timeout(Duration::from_secs(20), reader.members())
            .await
            .ok()
            .and_then(Result::ok);
    }
    if ready && native && !group {
        let data: Value = serde_json::from_str(value(&m["content"])).unwrap_or_default();
        if let Some(key) = data["file_key"].as_str() {
            media.sticker = reader.get(Resource::Sticker { key: key.into() }).await.ok();
        }
    }
    let mut requests: Vec<_> = keys.into_iter().map(|k| (false, k)).collect();
    let has_image = !requests.is_empty() || native;
    if let Some(q) = &media.parent
        && q["deleted"] != true
    {
        requests.extend(image_keys(q).into_iter().map(|k| (true, k)));
    }
    requests.truncate(10);
    let mut first = None;
    let mut first_failed = false;
    let count = requests.len();
    for (i, (quoted, key)) in requests.into_iter().enumerate() {
        let image = if ready {
            reader
                .get(Resource::Image {
                    key: key.clone(),
                    quoted,
                })
                .await
                .ok()
        } else {
            None
        };
        let Some(image) = image else {
            if i == 0 && !quoted {
                first_failed = true
            }
            continue;
        };
        if i == 0 && !quoted {
            if !group && message_type(m) == "image" {
                media.sticker = Some(image.clone())
            }
            if input.is_some() {
                first = Some(image.clone())
            }
        }
        let files = r.state.service::<Files>()?;
        let name = if count > 1 {
            format!("飞书图片_{}", i + 1)
        } else {
            "飞书图片".into()
        };
        if let Ok((upload, object)) = prepare_image(&files, &bot, &name, &image) {
            media.images.push(ChatImage {
                key,
                quoted,
                upload,
                object,
            })
        }
    }
    if let Some(v) = input {
        enrich_judge(v, media.parent.as_ref(), first.as_ref(), has_image);
        if first_failed && extract(m).replace("[图片]", "").trim().is_empty() {
            v["imageDownloadFailed"] = true.into()
        }
        if let Some(members) = &media.members
            && let Some(name) = members[&x.sender_open_id].as_str()
        {
            v["currentMessage"]["sender"] = name.into();
        }
    }
    Ok(media)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn all_member_pages_or_no_cache() {
        let all=member_pages(|page|async move{
            let n=page.and_then(|v|v.parse::<usize>().ok()).unwrap_or(0);
            Ok(json!({"items":[{"open_id":format!("ou_{n}"),"name":format!("user{n}")}],"next":(n<12).then(||(n+1).to_string())}))
        }).await.unwrap();
        assert_eq!(all.as_object().unwrap().len(), 13);
        assert_eq!(all["ou_12"], "user12");
        assert!(
            member_pages(|_| async { Ok(json!({"items":[],"next":"again"})) })
                .await
                .is_err()
        );
    }
}
