//! D15 scoped persistence. The unencrypted key never enters a query.
mod commands;
pub use commands::{DirectoryNames, Listing};
mod registration;
pub use registration::{CatalogResult, DirectoryResult, ImageResult, RevokedImage};
mod state;
mod usage;
use crate::postgres::{PgTx, PgWrite, db_error};
use core_domain::{
    CoreError, Result,
    domains::models::{
        limits::{self, Scope},
        *,
    },
    legacy_crypto::WorkspaceCipher,
};
use serde_json::{Value, json};
use sqlx::Row;
pub use usage::*;
use zeroize::Zeroizing;

pub struct Catalog {
    pub at: i64,
    pub etag: Option<String>,
    pub document: Value,
}
impl Catalog {
    pub fn latest(cache: Option<&Self>) -> &Value {
        match cache {
            Some(c)
                if c.document["updatedAt"].as_str() >= limits::BUNDLED["updatedAt"].as_str() =>
            {
                &c.document
            }
            _ => &limits::BUNDLED,
        }
    }
}

impl<M: Send> PgTx<M> {
    /// No decrypted credential or transport response is kept in public state.
    pub async fn model_book(&mut self, bot: Option<&str>) -> Result<Book> {
        self.load_book(bot, true).await
    }
    /// Runtime validation does not need display names from the provider catalog.
    pub async fn selection_book(&mut self, bot: Option<&str>) -> Result<Book> {
        self.load_book(bot, false).await
    }
    async fn load_book(&mut self, bot: Option<&str>, names: bool) -> Result<Book> {
        let rows=sqlx::query_scalar::<_,Value>(
        "SELECT to_jsonb(c) || jsonb_build_object('ciphertext',s.ciphertext,
        'selection',to_jsonb(a),'models',v.models_json::jsonb,'models_version',coalesce(v.version,0),
        'image_models',coalesce(i.models_json::jsonb,'[]'::jsonb),'image_version',coalesce(i.version,0),
        'options',coalesce((SELECT jsonb_object_agg(o.model,jsonb_build_object('imageInput',o.image_input,'version',o.version)) FROM app.model_options o WHERE o.wid=c.wid AND o.connection_id=c.id),'{}'),
        'names',CASE WHEN $2 THEN coalesce((SELECT d.names FROM app.model_directory_names d WHERE d.wid=c.wid AND d.provider=c.provider_id AND d.endpoint=rtrim(c.endpoint,'/')),
        (SELECT jsonb_object_agg(n.model,n.display_name) FROM app.model_display_names n WHERE n.wid=c.wid AND n.provider=c.provider_id AND n.endpoint=rtrim(c.endpoint,'/')),'{}') ELSE '{}'::jsonb END)
        FROM app.model_connections c LEFT JOIN app.secrets s ON s.wid=c.wid AND s.id=c.credential_ref
        LEFT JOIN app.model_visibility v ON v.wid=c.wid AND v.provider=c.provider_id AND v.endpoint=rtrim(c.endpoint,'/')
        LEFT JOIN app.image_model_selections i ON i.wid=c.wid AND i.provider=c.provider_id AND i.endpoint=rtrim(c.endpoint,'/')
        LEFT JOIN app.agent_model_settings a ON a.wid=c.wid AND a.bot_id=$1 AND a.provider=c.provider_id AND a.endpoint=c.endpoint
        WHERE c.wid=app.current_wid() AND c.status<>'revoked' AND c.workspace_id='personal' AND c.owner_user_id='local-owner'
        ORDER BY c.is_default DESC,c.sort_order,c.created_at,c.legacy_seq").bind(bot).bind(names).fetch_all(self.connection()).await.map_err(db_error)?;
        Ok(Book(
            rows.into_iter()
                .map(|v| serde_json::from_value(v).map_err(|_| CoreError::Internal))
                .collect::<Result<_>>()?,
        ))
    }
    pub async fn model_catalog(&mut self) -> Result<Option<Catalog>> {
        let row = sqlx::query_as::<_, (i64, Option<String>, String)>(
            "SELECT updated_at,etag,providers FROM app.model_catalog WHERE wid=app.current_wid()",
        )
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        Ok(row.and_then(|(at, etag, s)| {
            serde_json::from_str(&s)
                .ok()
                .map(|document| Catalog { at, etag, document })
        }))
    }
    pub async fn model_overrides(&mut self, s: &Scope) -> Result<Manual> {
        let row=sqlx::query("SELECT context_window,max_output_tokens,context_budget FROM app.model_limit_overrides WHERE wid=app.current_wid() AND provider=$1 AND endpoint=$2 AND model=$3")
        .bind(&s.provider).bind(&s.endpoint).bind(&s.model).fetch_optional(self.connection()).await.map_err(db_error)?;
        Ok(row
            .map(|r| Manual {
                context_window: r.get(0),
                max_output_tokens: r.get(1),
                context_budget: r.get(2),
            })
            .unwrap_or_default())
    }
    pub async fn model_limits(&mut self, s: &Scope, refresh: Option<&str>) -> Result<Value> {
        let cached = self.model_catalog().await?;
        let catalog = Catalog::latest(cached.as_ref());
        let mut value = limits::resolve(catalog, s, self.model_overrides(s).await?);
        value["automatic"] = limits::resolve(catalog, s, Manual::default());
        if let Some(outcome) = refresh {
            value["refresh"] = json!(outcome)
        }
        Ok(value)
    }
    pub async fn saved_selection(&mut self, task: &str) -> Result<Option<Value>> {
        sqlx::query_scalar("SELECT selection_json::jsonb FROM app.task_model_selections WHERE wid=app.current_wid() AND task_id=$1")
        .bind(task).fetch_optional(self.connection()).await.map_err(db_error)
    }
    /// D08 supplies an authorized task and its owning bot. A saved selection
    /// (including botDefault) is a pinned request, never silently rerouted.
    pub async fn task_model(
        &mut self,
        cipher: &WorkspaceCipher,
        bot: &Bot<'_>,
        task: Option<&str>,
        conversation: Option<&Value>,
    ) -> Result<ModelConfig> {
        let saved = match task {
            Some(id) => self.saved_selection(id).await?,
            None => None,
        };
        let source = if let Some(v) = &saved {
            Use::Saved(v)
        } else if let Some(v) = conversation {
            Use::Input(v)
        } else {
            Use::Bot
        };
        let book = self.selection_book(Some(bot.id)).await?;
        let r = book.resolve(bot, source)?;
        let s = Scope {
            provider: r.selection.provider.clone(),
            endpoint: r.selection.endpoint.clone(),
            model: r.selection.model.clone(),
        };
        let limits = self.model_limits(&s, None).await?;
        let (ratio,samples)=sqlx::query_as::<_,(f64,i64)>("SELECT ratio,samples FROM app.model_calibration WHERE wid=app.current_wid() AND provider=$1 AND endpoint=$2 AND model=$3")
            .bind(&s.provider).bind(&s.endpoint).bind(&s.model).fetch_optional(self.connection()).await.map_err(db_error)?.unwrap_or((1.,0));
        let get = |k: &str| limits[k].as_i64().ok_or(CoreError::Internal);
        Ok(ModelConfig {
            selection: r.selection,
            api_key: r.connection.key(cipher)?,
            version: r.connection.version,
            image_input: r.image_input,
            context_window: get("contextWindow")?,
            max_output_tokens: get("maxOutputTokens")?,
            context_budget: get("contextBudget")?,
            ratio,
            samples,
            trusted: ratio.is_finite() && ratio >= 0.4 && samples >= 20,
        })
    }
}
impl PgWrite {
    pub async fn save_model_catalog(&mut self, catalog: &Catalog) -> Result<()> {
        sqlx::query("INSERT INTO app.model_catalog(wid,updated_at,etag,providers) VALUES(app.current_wid(),$1,$2,$3)
        ON CONFLICT(wid) DO UPDATE SET updated_at=excluded.updated_at,etag=excluded.etag,providers=excluded.providers")
        .bind(catalog.at).bind(&catalog.etag).bind(catalog.document.to_string()).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn remember_selection(&mut self, task: &str, selection: &Selection) -> Result<()> {
        let s = serde_json::to_string(selection).map_err(|_| CoreError::Internal)?;
        let changed=sqlx::query("INSERT INTO app.task_model_selections(wid,task_id,selection_json) VALUES(app.current_wid(),$1,$2)
            ON CONFLICT(wid,task_id) DO NOTHING").bind(task).bind(&s).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if changed == 0 && self.saved_selection(task).await? != Some(json!(selection)) {
            return Err(CoreError::InputMismatch);
        }
        Ok(())
    }
    /// Returns the connection to bind in D06 and the legacy response.
    pub async fn save_bot_model(&mut self, bot: &Bot<'_>, v: &Value) -> Result<(String, Value)> {
        let book = self.selection_book(Some(bot.id)).await?;
        let current = book
            .bot_connection(bot)
            .ok_or_else(|| fail("请先配置模型连接"))?;
        let dest = if let Some(id) = v.get("connectionId") {
            book.require(text(id, 100)?)?
        } else {
            current
        };
        if dest.status != "active" {
            return Err(fail("供应商不存在或已删除"));
        }
        if !dest.enabled {
            return Err(fail("这个供应商已停用"));
        }
        if v.get("connectionId").is_none()
            && (v["provider"] != dest.provider_id || v["endpoint"] != dest.endpoint)
        {
            return Err(fail("模型连接已变化，请重新选择"));
        }
        let ver = current.selected()["model_selection_version"]
            .as_i64()
            .unwrap_or(0);
        if !version(&v["version"], ver) {
            return Err(fail("模型已在其他设备更新，请重新选择"));
        }
        let model = if v["model"] == "" {
            ""
        } else {
            text(&v["model"], 200)?
        };
        let reasoning = choice(v)?;
        sqlx::query("INSERT INTO app.agent_model_settings(wid,bot_id,provider,endpoint,model,reasoning,version) VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6)
          ON CONFLICT(wid,bot_id,provider,endpoint) DO UPDATE SET model=excluded.model, reasoning=coalesce(excluded.reasoning,agent_model_settings.reasoning),version=greatest(excluded.version,agent_model_settings.version+1)")
            .bind(bot.id).bind(&dest.provider_id).bind(&dest.endpoint).bind(model).bind(reasoning).bind(ver+1).execute(self.connection()).await.map_err(db_error)?;
        let mut result = json!({"model":model});
        if let Some(r) = reasoning {
            result["reasoning"] = json!(r)
        }
        self.wake_model_maintenance(Some(&dest.id)).await?;
        Ok((dest.id.clone(), result))
    }
}
