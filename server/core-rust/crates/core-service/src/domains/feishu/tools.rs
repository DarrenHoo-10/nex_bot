//! D17 supplies the authorized connector version, task and durable call id.
//! No arbitrary URL or bearer token is exposed to the runner.
use super::*;
use core_store::postgres::PgStore;
use zeroize::Zeroizing;

pub struct ToolCall<'a> {
    pub store: &'a PgStore,
    pub context: &'a WorkspaceContext,
    pub fence: &'a WriteFence,
    pub connector: &'a str,
    pub task: &'a str,
    pub version: i64,
    pub other_group: bool,
    pub operation: &'a str,
    pub parameters: &'a Value,
}
impl Feishu {
    async fn access(
        &self,
        c: &ToolCall<'_>,
        app: &transport::Credentials,
        rejected: Option<&str>,
    ) -> Result<Zeroizing<String>> {
        let permit = self.permit(&app.app)?;
        if rejected.is_none()
            && let Some(token) = c
                .store
                .read(c.context)
                .await?
                .feishu_cached_access(&app.app, c.task, c.other_group, &self.cipher)
                .await?
        {
            return Ok(Zeroizing::new(token));
        }
        // A rotating grant is the only operation requiring a write transaction.
        c.store.validate(c.context, c.fence).await?;
        let mut tx = c.store.write(c.context, c.fence).await?;
        let access = tx
            .feishu_access_for_request(&app.app, c.task, c.other_group, &self.cipher, rejected)
            .await?;
        if permit.is_cancelled() {
            return Err(CoreError::StaleFence);
        }
        tx.commit().await?;
        match access {
            Access::Ready(s) => Ok(Zeroizing::new(s)),
            Access::Backoff => Err(CoreError::Busy),
            Access::Wait(attempt) => {
                let observe = async {
                    let mut delay = Duration::from_millis(50);
                    loop {
                        tokio::select! {
                            _=permit.cancelled()=>return Err(CoreError::StaleFence),
                            _=tokio::time::sleep(delay)=>(),
                        }
                        if let Some(token) = c
                            .store
                            .read(c.context)
                            .await?
                            .feishu_refresh_observation(&app.app, attempt, &self.cipher)
                            .await?
                        {
                            return Ok(Zeroizing::new(token));
                        }
                        delay = (delay * 2).min(Duration::from_millis(500));
                    }
                };
                timeout(Duration::from_secs(15), observe)
                    .await
                    .map_err(|_| CoreError::Timeout)?
            }
            Access::Refresh { attempt, token } => {
                let token = Zeroizing::new(token);
                let outcome = if permit.is_cancelled() {
                    Err(CoreError::StaleFence)
                } else {
                    oauth::exchange(
                        app,
                        json!({"grant_type":"refresh_token","refresh_token":token.as_str()}),
                    )
                    .await
                    .and_then(|body| oauth::grant(&body, Some(&token)))
                };
                c.store
                    .register_result(
                        c.context,
                        c.fence,
                        &RefreshResult {
                            app: &app.app,
                            attempt,
                            cipher: &self.cipher,
                            grant: outcome.as_ref().map_err(Clone::clone),
                        },
                    )
                    .await?;
                let grant = outcome.map_err(|e| match e {
                    CoreError::Unauthorized | CoreError::StaleFence => e,
                    _ => CoreError::Busy,
                })?;
                Ok(Zeroizing::new(value(&grant["accessToken"]).to_owned()))
            }
        }
    }
    /// The enclosing D17 outbox has to enter sending before write calls and
    /// record UnknownEffect on disconnect or timeout. Only explicit token
    /// rejection permits one new attempt with refreshed credentials.
    pub async fn feishu_object(&self, c: ToolCall<'_>) -> Result<Value> {
        let v = c.parameters;
        let path = text(&v["path"], 4096)?;
        let write_op = match c.operation {
            "feishu_read" => false,
            "feishu_write" => true,
            _ => return Err(error("未知工具")),
        };
        if !path.starts_with("/open-apis/")
            || path.split('/').any(|s| matches!(s, "." | ".."))
            || !path
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_./{}:-".contains(&b))
        {
            return Err(error(
                "path 必须以 /open-apis/ 开头，只能包含字母数字与 ./{}:-",
            ));
        }
        if write_op
            && ["im", "bot", "application"].contains(&path.split('/').nth(2).unwrap_or_default())
        {
            return Err(error("消息投递必须使用已核实内容和目的地的投递通道"));
        }
        let as_user = v["as"] == "user";
        let mut tx = c.store.read(c.context).await?;
        self.hooks
            .check_connector(&mut tx, c.connector, c.version)
            .await?;
        let origin = tx
            .feishu_authorize_tool(c.task, as_user, c.other_group, None)
            .await?;
        let info = tx.feishu_app(c.connector).await?;
        let app = value(&info["app_id"]);
        let permit = self.permit(app)?;
        let credentials = tx.private_credentials(app, &self.cipher).await?;
        let masks = tx.vault_masks(&self.vault).await?;
        let query = v["params"].as_object().cloned().unwrap_or_default();
        let body = v.get("body").cloned().unwrap_or_else(|| json!({}));
        if !body.is_object() {
            return Err(error("body 必须是对象"));
        }
        if body.to_string().encode_utf16().count() > 64000 {
            return Err(error("body 过大（上限 64KB）"));
        }
        let body = safe_feishu_body(path, &query, &body, &masks)?;
        drop(tx);
        if let Some(m) = origin.as_ref().filter(|m| !m["binding"].is_null()) {
            let scope: Scope =
                serde_json::from_value(m["binding"].clone()).map_err(|_| CoreError::Forbidden)?;
            self.verify_scope(&scope).await?;
        }
        let query: Vec<(&str, String)> = query
            .iter()
            .filter(|(_, v)| !v.is_null() && v.as_str() != Some(""))
            .map(|(k, v)| {
                (
                    k.as_str(),
                    v.as_str().map_or_else(|| v.to_string(), str::to_owned),
                )
            })
            .collect();
        let mut rejected: Option<Zeroizing<String>> = None;
        loop {
            let token = if as_user {
                self.access(&c, &credentials, rejected.as_ref().map(|s| s.as_str()))
                    .await?
            } else {
                credentials.authenticate().await?.into_token()
            };
            let mut tx = c.store.read(c.context).await?;
            self.hooks
                .check_connector(&mut tx, c.connector, c.version)
                .await?;
            if tx
                .feishu_authorize_tool(c.task, as_user, c.other_group, None)
                .await?
                != origin
            {
                return Err(CoreError::Forbidden);
            }
            drop(tx);
            if permit.is_cancelled() {
                return Err(CoreError::StaleFence);
            }
            if write_op {
                c.store.validate(c.context, c.fence).await?;
            }
            let client = transport::client()?;
            let url = format!("{}{path}", credentials.origin()?);
            let req = if write_op {
                client.post(url).json(&body)
            } else {
                client.get(url)
            };
            let response =
                oauth::json_response(req.query(&query).bearer_auth(token.as_str())).await?;
            // Only explicit token refusal proves that the action was not run.
            // Never replay an ambiguous POST or a permission denial.
            if as_user
                && rejected.is_none()
                && matches!(
                    number(&response["code"]),
                    Some(99991661 | 99991663 | 99991668 | 99991671 | 99991676 | 99991677)
                )
            {
                rejected = Some(token);
                continue;
            }
            if matches!(
                number(&response["code"]),
                Some(99991672 | 99991679 | 99991676)
            ) {
                let layer = if response["code"] == 99991672 {
                    "app"
                } else {
                    "user"
                };
                let scopes: Vec<&str> = response["error"]["permission_violations"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|i| i["subject"].as_str())
                    .collect();
                return Ok(json!({"error":"missing_scope","layer":layer,"scopes":scopes}));
            }
            return Ok(response);
        }
    }
}

impl Feishu {
    /// D17 binds call to a durable tool invocation before entering here.
    pub async fn feishu_interactive(&self, c: ToolCall<'_>, call: &str) -> Result<Value> {
        let mut read = c.store.read(c.context).await?;
        self.hooks
            .check_connector(&mut read, c.connector, c.version)
            .await?;
        let app = read.feishu_group_app(c.connector).await?;
        let op = value(&c.parameters["operation"]);
        let manage = Management {
            task: c.task,
            other_group: c.other_group,
            connector: c.connector,
            tool: c.operation,
            args: c.parameters,
            configured: self.channels.configured(),
        };
        let admin = matches!(c.operation, "feishu_group_config" | "feishu_sticker_manage");
        let origin = read
            .feishu_authorize_tool(
                c.task,
                admin || c.operation == "feishu_delivery",
                c.other_group,
                None,
            )
            .await?;
        let scope = origin
            .as_ref()
            .and_then(|m| m.get("binding"))
            .filter(|b| !b.is_null())
            .map(|b| serde_json::from_value::<Scope>(b.clone()).map_err(|_| CoreError::Forbidden))
            .transpose()?;
        drop(read);
        if let Some(s) = scope {
            self.verify_scope(&s).await?;
        }
        let mut read = c.store.read(c.context).await?;
        self.hooks
            .check_connector(&mut read, c.connector, c.version)
            .await?;
        if admin && matches!(op, "list" | "get" | "decisions") {
            return read.feishu_manage_read(&manage).await;
        }
        if c.operation == "feishu_delivery" && op == "list" {
            return read.feishu_delivery_list(c.task, c.other_group).await;
        }
        drop(read);
        let mut tx = c.store.write(c.context, c.fence).await?;
        tx.lock_workflow().await?;
        if tx.feishu_group_app(c.connector).await?["app_id"] != app["app_id"]
            || tx.feishu_origin(c.task).await? != origin
        {
            return Err(CoreError::Conflict);
        }
        let result = if admin {
            tx.feishu_manage_write(call, &manage).await?
        } else if c.operation == "feishu_delivery" {
            tx.feishu_delivery_tool(c.task, c.other_group, call, c.parameters)
                .await?
        } else {
            tx.feishu_action(
                c.task,
                call,
                value(&app["app_id"]),
                c.operation,
                c.parameters,
                &self.vault,
            )
            .await?
        };
        tx.commit().await?;
        Ok(result)
    }
}

use crate::domains::attachments::Files;
use base64::{Engine, engine::general_purpose::STANDARD};
use core_domain::legacy_digest::{canonical, hash};
impl Feishu {
    /// D08 rechecks the live worker and policy version after attachment I/O.
    pub async fn save_chat_sticker<F: Future<Output = Result<()>>>(
        &self,
        c: ToolCall<'_>,
        call: &str,
        files: &Files,
        reauthorize: impl FnOnce() -> F,
    ) -> Result<Value> {
        use core_store::domains::attachments::Blob;
        if c.other_group || c.operation != "sticker.save" {
            return Err(CoreError::Forbidden);
        }
        let file = text(&c.parameters["attachmentId"], 100)?;
        let mut read = c.store.read(c.context).await?;
        let source = read.feishu_sticker_source(c.task, file).await?;
        let blob = read.attachment_blob(file).await?;
        drop(read);
        let parts = match blob {
            Blob::Local(parts) => parts,
            Blob::Remote { key, digest } => {
                let oss = files.objects.as_ref().ok_or(CoreError::MissingService)?;
                if key != oss.key(file)? {
                    return Err(CoreError::Forbidden);
                }
                let encrypted = oss.get(&key).await?.ok_or(CoreError::NotFound)?;
                if hash(&encrypted) != digest {
                    return Err(CoreError::InputMismatch);
                }
                vec![encrypted]
            }
        };
        let mut data = vec![];
        for part in parts {
            STANDARD
                .decode_vec(files.key.decrypt(&part)?.as_bytes(), &mut data)
                .map_err(|_| CoreError::Invalid)?;
            if data.len() > 10 * 1024 * 1024 {
                return Err(CoreError::TooLarge);
            }
        }
        if data.len() as i64 != source.file.size {
            return Err(CoreError::InputMismatch);
        }
        reauthorize().await?;
        let mut tx = c.store.write(c.context, c.fence).await?;
        let result = tx
            .feishu_chat_sticker(c.task, call, c.parameters, &STANDARD.encode(data))
            .await?;
        tx.commit().await?;
        Ok(result)
    }
    /// D17 entry point for Feishu connector calls. A resource read creates
    /// an attachment and its chat message under the same durable call key.
    pub async fn feishu_call(&self, c: ToolCall<'_>, call: &str, files: &Files) -> Result<Value> {
        if !matches!(c.operation, "feishu_read" | "feishu_write") {
            return self.feishu_interactive(c, call).await;
        }
        let path = value(&c.parameters["path"]);
        let segments: Vec<_> = path.split('/').collect();
        let [
            "",
            "open-apis",
            "im",
            "v1",
            "messages",
            mid,
            "resources",
            key,
        ] = segments.as_slice()
        else {
            return self.feishu_object(c).await;
        };
        if c.operation != "feishu_read"
            || c.parameters["as"] == "user"
            || !matches!(value(&c.parameters["params"]["type"]), "" | "image")
        {
            return Err(CoreError::Forbidden);
        }
        let mut read = c.store.read(c.context).await?;
        self.hooks
            .check_connector(&mut read, c.connector, c.version)
            .await?;
        let app = read.feishu_group_app(c.connector).await?;
        let app = value(&app["app_id"]);
        let origin = read
            .feishu_authorize_tool(c.task, false, c.other_group, None)
            .await?;
        let (bot, _, _) = read.feishu_task_chat(c.task).await?;
        let digest = hash(&canonical(&json!([
            "resource",
            c.task,
            c.connector,
            c.parameters
        ])));
        if let Some(prior) = read.feishu_tool_result(call, &digest).await? {
            return Ok(prior);
        }
        drop(read);
        let mut scope = None;
        let mut chat = "";
        if let Some(m) = &origin {
            if m["app_id"] != app {
                return Err(CoreError::Forbidden);
            }
            chat = value(&m["chat_id"]);
            if !m["binding"].is_null() {
                scope = Some(
                    serde_json::from_value::<Scope>(m["binding"].clone())
                        .map_err(|_| CoreError::Forbidden)?,
                )
            }
        } else if c.other_group {
            return Err(CoreError::Forbidden);
        }
        let mut reader = media::Reader {
            cfg: self,
            scope: scope.as_ref(),
            private: None,
            app,
            chat,
            group: origin.as_ref().is_some_and(|m| m["chat_type"] == "group"),
            message: mid,
            parent: None,
        };
        reader.prepare(c.store, c.context).await?;
        if !chat.is_empty()
            && let Some(api) = &reader.private
        {
            let info = api.message(mid).await?;
            if info["chat_id"] != chat || info["message_id"] != *mid {
                return Err(CoreError::Forbidden);
            }
        }
        let data = reader
            .get(Resource::Image {
                key: key.to_string(),
                quoted: false,
            })
            .await?;
        let (upload, object) = media::prepare_image(files, &bot, "飞书图片", &data)?;
        if let Some(s) = &scope {
            self.verify_scope(s).await?
        } else {
            self.permit(app)?;
        }
        let mut read = c.store.read(c.context).await?;
        self.hooks
            .check_connector(&mut read, c.connector, c.version)
            .await?;
        drop(read);
        let mut tx = c.store.write(c.context, c.fence).await?;
        tx.lock_workflow().await?;
        if tx
            .feishu_authorize_tool(c.task, false, c.other_group, None)
            .await?
            != origin
            || tx.feishu_group_app(c.connector).await?["app_id"] != app
        {
            return Err(CoreError::Conflict);
        }
        let cli = files.references.cli_bytes(&mut tx).await?;
        let result = tx
            .feishu_tool_image(
                c.task,
                call,
                &digest,
                ChatImage {
                    key: key.to_string(),
                    quoted: false,
                    upload,
                    object,
                },
                cli,
            )
            .await?;
        tx.commit().await?;
        Ok(result)
    }
}
