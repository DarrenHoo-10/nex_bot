use super::network::{Network, Purpose, endpoint, provider};
use super::*;
use uuid::Uuid;

fn connection<'a>(book: &'a Book, v: &Value) -> Result<Option<&'a Connection>> {
    match v.get("connectionId") {
        Some(id) => book.require(text(id, 100)?).map(Some),
        None => Ok(book.default_connection()),
    }
}
fn scope(c: &Connection, model: &str) -> Result<Scope> {
    Scope::parse(&json!({"provider":c.provider_id,"endpoint":c.endpoint,"model":model}))
}
fn stale() -> CoreError {
    fail("供应商已在其他设备修改，请刷新后再试")
}
fn key(v: &Value) -> Option<&str> {
    v["apiKey"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}
pub struct Listing {
    pub provider: String,
    pub endpoint: String,
    pub key: Zeroizing<String>,
}
impl Listing {
    pub fn new(
        book: &Book,
        cipher: &WorkspaceCipher,
        v: &Value,
        network: &Network,
    ) -> Result<Self> {
        let conn = match v.get("connectionId") {
            Some(id) => book.find(text(id, 100)?),
            None => book.default_connection(),
        };
        let saved = conn.filter(|c| c.ciphertext.is_some());
        if v.get("connectionId").is_some() && saved.is_none() && key(v).is_none() {
            return Err(fail("请先填写这个供应商的 API Key"));
        }
        if v.get("connectionId").is_none()
            && let Some(c) = saved
        {
            if c.status != "active" {
                return Err(fail("请先在设置中配置 API Key 和模型"));
            }
            if c.default_model.is_empty() {
                return Err(fail(format!("请先为「{}」选择模型", c.display_name)));
            }
        }
        let (provider, endpoint) = if let Some(c) =
            conn.filter(|_| v.get("connectionId").is_some() && v.get("endpoint").is_none())
        {
            (
                c.provider_id.clone(),
                endpoint(&json!(c.endpoint), network, Purpose::List)?,
            )
        } else {
            (
                provider(&v["provider"], false)?.into(),
                endpoint(&v["endpoint"], network, Purpose::List)?,
            )
        };
        let key = match key(v) {
            Some(k) => Zeroizing::new(k.to_string()),
            None => saved
                .filter(|c| {
                    c.provider_id == provider && c.endpoint.trim_end_matches('/') == endpoint
                })
                .ok_or_else(|| fail("请填写 API Key 后获取模型列表"))?
                .key(cipher)?,
        };
        if key.encode_utf16().count() > 8192 {
            return Err(fail("API Key 过长"));
        }
        Ok(Self {
            provider,
            endpoint,
            key,
        })
    }
}
impl PgWrite {
    pub async fn model_command(
        &mut self,
        links: &dyn Links<Self, crate::postgres::PgRead>,
        cipher: &WorkspaceCipher,
        network: &Network,
        action: Action,
        v: &Value,
    ) -> Result<Value> {
        let book = self.selection_book(None).await?;
        let mut change = Change {
            audit: None,
            summary: None,
        };
        let id: String;
        let mut result = json!({"ok":true});
        match action {
            Action::Images | Action::Visibility => {
                let images = action == Action::Images;
                let c = connection(&book, v)?;
                if images {
                    if c.is_none_or(|c| {
                        v.get("connectionId").is_none()
                            && (v["provider"] != c.provider_id || v["endpoint"] != c.endpoint)
                    }) {
                        return Err(fail("模型连接已变化，请重新选择"));
                    }
                } else if v.get("connectionId").is_none() {
                    let s = Scope::parse(
                        &json!({"provider":v["provider"],"endpoint":v["endpoint"],"model":"visibility"}),
                    )?;
                    if c.is_none_or(|r| {
                        s.provider != r.provider_id
                            || s.endpoint != r.endpoint.trim_end_matches('/')
                    }) {
                        return Err(fail("模型连接已变化，请重新打开设置"));
                    }
                }
                let c = c.ok_or(CoreError::Internal)?;
                if images && c.provider_id != "openai" {
                    return Err(fail("当前模型连接不支持生图"));
                }
                if !images {
                    scope(c, "visibility")?;
                }
                let models = list(v, images)?;
                let ver = if images {
                    c.image_version
                } else {
                    c.models_version
                };
                if !version(&v["version"], ver) {
                    return Err(fail(if images {
                        "生图模型选择已变化，请刷新"
                    } else {
                        "显示模型已被修改，请重新打开设置"
                    }));
                }
                let table = if images {
                    "image_model_selections"
                } else {
                    "model_visibility"
                };
                sqlx::query(&format!("INSERT INTO app.{table}(wid,provider,endpoint,models_json,version) VALUES(app.current_wid(),$1,$2,$3,$4)
             ON CONFLICT (wid,provider,endpoint) DO UPDATE SET models_json=excluded.models_json,version=excluded.version"))
             .bind(&c.provider_id).bind(c.endpoint.trim_end_matches('/')).bind(models.as_ref().map(|m|json!(m).to_string())).bind(ver+1)
             .execute(self.connection()).await.map_err(db_error)?;
                if !images {
                    self.wake_model_maintenance(Some(&c.id)).await?;
                    change.summary = Some(v["connectionId"].as_str());
                }
                result = json!({"models":models,"version":ver+1});
            }
            Action::Options => {
                let c = book.require(text(&v["connectionId"], 100)?)?;
                let model = text(&v["model"], 200)?;
                let prev = &c.options[model];
                let ver = prev["version"].as_i64().unwrap_or(0);
                if !version(&v["version"], ver) {
                    return Err(fail("模型设置已在其他设备修改，请刷新后再试"));
                }
                if !v["reasoning"].is_null()
                    && !v["reasoning"].as_array().is_some_and(|a| {
                        a.iter()
                            .all(|s| s.as_str().is_some_and(|x| EFFORT.contains(&x)))
                    })
                {
                    return Err(fail("推理档位无效"));
                }
                let image = match v.get("imageInput") {
                    None => Some(prev["imageInput"].as_bool().unwrap_or(true)),
                    Some(Value::Null) => None,
                    Some(x) => Some(x != false && x != "" && x.as_f64() != Some(0.)),
                };
                let s = scope(c, model)?;
                if v.get("contextWindow").is_some() || v.get("maxOutputTokens").is_some() {
                    self.write_limits(&s, v, false).await?
                }
                sqlx::query("INSERT INTO app.model_options(wid,connection_id,model,image_input,reasoning_levels_json,version)
             VALUES(app.current_wid(),$1,$2,$3,$4,1) ON CONFLICT(wid,connection_id,model) DO UPDATE SET image_input=excluded.image_input, reasoning_levels_json=excluded.reasoning_levels_json, version=model_options.version+1")
             .bind(&c.id).bind(model).bind(image).bind(json!(EFFORT).to_string()).execute(self.connection()).await.map_err(db_error)?;
                change.audit = Some((
                    "model.options.update",
                    &c.id,
                    json!({"model":model,"reasoning":EFFORT,"imageInput":image}),
                ));
                result =
                    json!({"imageInput":image.unwrap_or(true),"reasoning":EFFORT,"version":ver+1});
            }
            Action::Save | Action::Config => {
                let config = action == Action::Config;
                let existing = if config {
                    book.default_connection()
                } else {
                    match v.get("id") {
                        None | Some(Value::Null) => None,
                        Some(s) if s == "" => None,
                        Some(s) => Some(book.require(text(s, 100)?)?),
                    }
                };
                if let Some(c) = existing {
                    self.protect(links, c, cipher, Some(v), network).await?;
                }
                if !config && existing.is_some_and(|c| !version(&v["version"], c.version)) {
                    return Err(stale());
                }
                let name = if config {
                    existing.map_or("Default", |c| &c.display_name)
                } else {
                    if v["name"].as_str().is_none_or(|n| n.trim().is_empty()) {
                        return Err(fail("请填写供应商名称"));
                    }
                    text(&v["name"], 60)?
                };
                let enabled = config || v["enabled"] != false;
                if !enabled && existing.is_some_and(|c| c.is_default) {
                    return Err(fail("默认供应商不能停用，请先把其他供应商设为默认"));
                }
                let provider = provider(&v["provider"], true)?;
                let address = endpoint(&v["endpoint"], network, Purpose::Save)?;
                let model = if config {
                    let m = text(&v["model"], 200)?;
                    self.write_limits(
                        &Scope {
                            provider: provider.into(),
                            endpoint: address.clone(),
                            model: m.into(),
                        },
                        v,
                        true,
                    )
                    .await?;
                    m
                } else {
                    match v.get("defaultModel") {
                        None => existing.map_or("", |c| c.default_model.as_str()),
                        Some(m) if m.is_null() || m == "" => "",
                        Some(m) => text(m, 200)?,
                    }
                };
                if let Some(dup) = book.0.iter().find(|c| {
                    c.provider_id == provider
                        && c.endpoint == address
                        && existing.is_none_or(|e| e.id != c.id)
                }) {
                    return Err(fail(format!(
                        "「{}」已使用相同的 API 格式和地址",
                        dup.display_name
                    )));
                }
                let fresh = book.default_connection().is_none();
                id = existing.map(|c| c.id.clone()).unwrap_or_else(|| {
                    if fresh {
                        "default".into()
                    } else {
                        Uuid::new_v4().to_string()
                    }
                });
                let credential=sqlx::query_scalar::<_,Option<String>>("SELECT credential_ref FROM app.model_connections WHERE wid=app.current_wid() AND id=$1")
                .bind(&id).fetch_optional(self.connection()).await.map_err(db_error)?.flatten().unwrap_or_else(||if id=="default"{"model-key".into()}else{format!("model-key:{id}")});
                if let Some(secret) = key(v) {
                    if secret.encode_utf16().count() > 8192 {
                        return Err(fail("请输入有效内容（长度超出限制或为空）"));
                    }
                    sqlx::query("INSERT INTO app.secrets(wid,id,ciphertext) VALUES(app.current_wid(),$1,$2) ON CONFLICT(wid,id) DO UPDATE SET ciphertext=excluded.ciphertext")
                    .bind(&credential).bind(cipher.encrypt(secret)?).execute(self.connection()).await.map_err(db_error)?;
                } else {
                    if existing.is_some_and(|c| c.credential_ref.is_some() && c.endpoint != address)
                    {
                        return Err(fail("更换服务地址后请重新填写 API Key"));
                    }
                    if !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.secrets WHERE wid=app.current_wid() AND id=$1)").bind(&credential).fetch_one(self.connection()).await.map_err(db_error)?{return Err(fail("请配置 API Key"))}
                }
                if existing.is_some() {
                    sqlx::query("UPDATE app.model_connections SET display_name=$2,provider_id=$3,endpoint=$4,default_model=$5,enabled=$6,version=version+1 WHERE wid=app.current_wid() AND id=$1")
                    .bind(&id).bind(name).bind(provider).bind(&address).bind(model).bind(enabled).execute(self.connection()).await.map_err(db_error)?;
                } else {
                    // sort_order is a legacy UI preference, independent of legacy_seq.
                    sqlx::query("INSERT INTO app.model_connections(wid,id,workspace_id,owner_user_id,display_name,provider_id,endpoint,credential_ref,default_model,status,created_at,enabled,is_default,sort_order)
                 VALUES(app.current_wid(),$1,'personal','local-owner',$2,$3,$4,$5,$6,'active',$7,$8,$9,
                    coalesce((SELECT sort_order FROM app.model_connections WHERE wid=app.current_wid() ORDER BY sort_order DESC LIMIT 1),0)+1)
                 ON CONFLICT(wid,id) DO UPDATE SET display_name=excluded.display_name,provider_id=excluded.provider_id,endpoint=excluded.endpoint,credential_ref=excluded.credential_ref,default_model=excluded.default_model,status='active',enabled=excluded.enabled,is_default=excluded.is_default,version=model_connections.version+1")
                    .bind(&id).bind(name).bind(provider).bind(&address).bind(&credential).bind(model).bind(now()).bind(enabled).bind(fresh).execute(self.connection()).await.map_err(db_error)?;
                }
                if fresh {
                    links.reassign(self, None, Some(&id)).await?;
                }
                change.summary = Some((!config).then_some(id.as_str()));
                change.audit = Some(if config {
                    (
                        "model.configure",
                        &id,
                        json!({"provider":provider,"model":model}),
                    )
                } else {
                    result = json!({"id":id});
                    (
                        if existing.is_some() {
                            "model.connection.update"
                        } else {
                            "model.connection.create"
                        },
                        &id,
                        json!({"provider":provider,"enabled":enabled}),
                    )
                });
            }
            Action::Default | Action::Remove => {
                let c = book.require(text(&v["id"], 100)?)?;
                if action == Action::Default {
                    if !c.enabled {
                        return Err(fail("请先启用这个供应商"));
                    }
                    if v.get("version").is_some() && !version(&v["version"], c.version) {
                        return Err(stale());
                    }
                    let model = match v.get("model") {
                        None => c.default_model.as_str(),
                        Some(m) => text(m, 200)?,
                    };
                    if model.is_empty() {
                        return Err(fail("请先为这个供应商选择默认模型"));
                    }
                    if v.get("model").is_some() && !c.visible(model) {
                        return Err(fail("所选模型未启用"));
                    }
                    sqlx::query("UPDATE app.model_connections SET is_default=(id=$1),default_model=CASE WHEN id=$1 THEN $2 ELSE default_model END,version=version+1 WHERE wid=app.current_wid() AND (id=$1 OR is_default)")
                    .bind(&c.id).bind(model).execute(self.connection()).await.map_err(db_error)?;
                    change.audit =
                        Some(("model.connection.default", &c.id, json!({"model":model})));
                } else {
                    self.protect(links, c, cipher, None, network).await?;
                    if !version(&v["version"], c.version) {
                        return Err(stale());
                    }
                    if c.is_default {
                        return Err(fail("默认供应商不能删除，请先把其他供应商设为默认"));
                    }
                    links
                        .reassign(
                            self,
                            Some(&c.id),
                            book.default_connection().map(|x| x.id.as_str()),
                        )
                        .await?;
                    sqlx::query("DELETE FROM app.secrets WHERE wid=app.current_wid() AND id=$1")
                        .bind(&c.credential_ref)
                        .execute(self.connection())
                        .await
                        .map_err(db_error)?;
                    sqlx::query("DELETE FROM app.model_options WHERE wid=app.current_wid() AND connection_id=$1").bind(&c.id).execute(self.connection()).await.map_err(db_error)?;
                    sqlx::query("UPDATE app.model_connections SET status='revoked',enabled=false,version=version+1 WHERE wid=app.current_wid() AND id=$1").bind(&c.id).execute(self.connection()).await.map_err(db_error)?;
                    change.audit = Some(("model.connection.remove", &c.id, json!({})));
                    change.summary = Some(Some(&c.id));
                }
            }
            _ => return Err(CoreError::Invalid),
        }
        if matches!(action, Action::Save | Action::Config | Action::Options | Action::Default)
            && (action != Action::Save || v["enabled"] != false)
            && let Some((_, id, _)) = &change.audit
        {
            self.wake_model_maintenance(Some(*id)).await?;
        }
        links.changed(self, change).await?;
        sqlx::query("SELECT app.emit(app.current_wid(),'state',$1)")
            .bind(now())
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(result)
    }
    async fn protect(
        &mut self,
        links: &dyn Links<Self, crate::postgres::PgRead>,
        c: &Connection,
        cipher: &WorkspaceCipher,
        v: Option<&Value>,
        network: &Network,
    ) -> Result<()> {
        if !links.running(self, &c.id).await? {
            return Ok(());
        }
        if let Some(v) = v
            && v["provider"] == c.provider_id
            && endpoint(&v["endpoint"], network, Purpose::Save)? == c.endpoint
            && v["enabled"] != false
            && (key(v).is_none() || key(v) == Some(c.key(cipher)?.as_str()))
        {
            return Ok(());
        }
        Err(fail("该供应商正在使用，暂不能更换连接、停用或删除"))
    }
    async fn write_limits(&mut self, s: &Scope, v: &Value, budget: bool) -> Result<()> {
        let m = limits::overrides(v, self.model_overrides(s).await?, budget)?;
        sqlx::query("INSERT INTO app.model_limit_overrides(wid,provider,endpoint,model,context_window,max_output_tokens,context_budget)
     VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6) ON CONFLICT(wid,provider,endpoint,model) DO UPDATE SET context_window=excluded.context_window,max_output_tokens=excluded.max_output_tokens,context_budget=excluded.context_budget")
      .bind(&s.provider).bind(&s.endpoint).bind(&s.model).bind(m.context_window).bind(m.max_output_tokens).bind(m.context_budget).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn save_model_names(
        &mut self,
        listing: &Listing,
        items: &DirectoryNames<'_>,
    ) -> Result<()> {
        self.save_directory(&listing.provider, &listing.endpoint, items)
            .await
    }
    pub(super) async fn save_directory(
        &mut self,
        p: &str,
        e: &str,
        items: &DirectoryNames<'_>,
    ) -> Result<()> {
        if !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.model_connections WHERE wid=app.current_wid() AND provider_id=$1 AND endpoint=$2 AND status<>'revoked')").bind(p).bind(e).fetch_one(self.connection()).await.map_err(db_error)?{return Ok(())}
        // A truncated listing changes only the models actually returned.
        // Hash join the old keys rather than subtracting each key in turn.
        sqlx::query("WITH old AS (
            SELECT coalesce((SELECT names FROM app.model_directory_names WHERE wid=app.current_wid() AND provider=$1 AND endpoint=$2),
                (SELECT jsonb_object_agg(model,display_name) FROM app.model_display_names WHERE wid=app.current_wid() AND provider=$1 AND endpoint=$2),
                '{}'::jsonb) AS names
        ), retained AS (
            SELECT jsonb_object_agg(k,v) AS names FROM old, jsonb_each(old.names) AS entries(k,v)
            WHERE NOT EXISTS (SELECT FROM unnest($4::text[]) removed(id) WHERE removed.id=entries.k)
        ) INSERT INTO app.model_directory_names(wid,provider,endpoint,names)
            VALUES(app.current_wid(),$1,$2,CASE WHEN $3 THEN coalesce((SELECT names FROM retained),'{}'::jsonb) || $5::jsonb ELSE $5::jsonb END)
            ON CONFLICT(wid,provider,endpoint) DO UPDATE SET names=excluded.names
            WHERE model_directory_names.names IS DISTINCT FROM excluded.names")
            .bind(p).bind(e).bind(items.has_more).bind(items.models).bind(&items.names)
            .execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
}

/// Encode only the legacy maximum before acquiring any write lock. A last
/// provider page can cross the cap even when pagination stops at 10k.
pub struct DirectoryNames<'a> {
    has_more: bool,
    models: &'a [String],
    names: String,
}
impl<'a> DirectoryNames<'a> {
    pub fn prepare(items: &'a Directory) -> Result<Self> {
        let names = items
            .names
            .iter()
            .take(10_000)
            .collect::<std::collections::BTreeMap<_, _>>();
        Ok(Self {
            has_more: items.has_more,
            models: if items.has_more { &items.models } else { &[] },
            names: serde_json::to_string(&names).map_err(|_| CoreError::Internal)?,
        })
    }
}
