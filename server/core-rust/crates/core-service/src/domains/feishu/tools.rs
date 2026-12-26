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
    ) -> Result<Zeroizing<String>> {
        let permit = self.permit(&app.app)?;
        if let Some(token) = c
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
            .feishu_user_access(&app.app, c.task, c.other_group, &self.cipher)
            .await?;
        if permit.is_cancelled() {
            return Err(CoreError::StaleFence);
        }
        tx.commit().await?;
        match access {
            Access::Ready(s) => Ok(Zeroizing::new(s)),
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
                let mut tx = c.store.write(c.context, c.fence).await?;
                tx.feishu_refresh_result(
                    &app.app,
                    attempt,
                    &self.cipher,
                    outcome.as_ref().map_err(Clone::clone),
                )
                .await?;
                tx.commit().await?;
                Ok(Zeroizing::new(value(&outcome?["accessToken"]).to_owned()))
            }
        }
    }
    /// The enclosing D17 outbox has to enter sending before write calls and
    /// record UnknownEffect on disconnect or timeout. There is no internal replay.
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
        if masks.contains(path) || masks.contains(&json!(&query).to_string()) {
            return Err(CoreError::Forbidden);
        }
        let body = v.get("body").cloned().unwrap_or_else(|| json!({}));
        if !body.is_object() {
            return Err(error("body 必须是对象"));
        }
        if body.to_string().encode_utf16().count() > 64000 {
            return Err(error("body 过大（上限 64KB）"));
        }
        fn leaks(v: &Value, m: &core_domain::domains::vault::Masks) -> bool {
            match v {
                Value::Object(obj) => obj.iter().any(|(k, v)| m.contains(k) || leaks(v, m)),
                Value::Array(a) => a.iter().any(|v| leaks(v, m)),
                _ => false,
            }
        }
        if leaks(&body, &masks) {
            return Err(CoreError::Forbidden);
        }
        let body: Value = serde_json::from_str(&masks.redact(&body.to_string()))
            .map_err(|_| CoreError::Invalid)?;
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
        let token = if as_user {
            self.access(&c, &credentials).await?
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
        let response = oauth::json_response(req.query(&query).bearer_auth(token.as_str())).await?;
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
        Ok(response)
    }
}
