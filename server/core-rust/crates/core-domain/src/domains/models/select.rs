use super::*;
use crate::legacy_crypto::WorkspaceCipher;
use serde::Deserialize;
use serde_json::json;
use zeroize::Zeroizing;

/// Loaded in provider order. This struct is deliberately not serializable:
/// only public_view may cross the workspace boundary.
#[derive(Deserialize)]
pub struct Connection {
    pub id: String,
    pub workspace_id: String,
    pub owner_user_id: String,
    pub display_name: String,
    pub provider_id: String,
    pub endpoint: String,
    pub credential_ref: Option<String>,
    pub ciphertext: Option<String>,
    pub default_model: String,
    pub status: String,
    pub enabled: bool,
    pub is_default: bool,
    pub version: i64,
    pub models: Option<Vec<String>>,
    pub models_version: i64,
    pub image_models: Vec<String>,
    pub image_version: i64,
    pub names: Value,
    pub options: Value,
    pub selection: Option<Value>,
}
impl Connection {
    pub fn public_view(&self) -> Value {
        let mut options = self.options.clone();
        if let Some(m) = options.as_object_mut() {
            for option in m.values_mut() {
                option["reasoning"] = json!(EFFORT)
            }
        }
        let mut value = json!({"id":self.id,"name":self.display_name,"names":self.names,"provider":self.provider_id,
        "endpoint":self.endpoint,"defaultModel":self.default_model,"enabled":self.enabled,"isDefault":self.is_default,
        "configured":self.ciphertext.is_some(),"version":self.version,"models":self.models,"modelsVersion":self.models_version,"options":options});
        if self.provider_id == "openai" {
            value["imageModels"] = json!({"models":self.image_models,"version":self.image_version})
        }
        value
    }
    pub fn selected(&self) -> Value {
        let row = self.selection.as_ref().unwrap_or(&Value::Null);
        json!({"selected_connection":self.id,"selected_model":row["model"].as_str().unwrap_or(""),"selected_reasoning":row["reasoning"],"model_selection_version":row["version"].as_i64().unwrap_or(0)})
    }
    pub fn key(&self, cipher: &WorkspaceCipher) -> Result<Zeroizing<String>> {
        cipher.decrypt(
            self.ciphertext
                .as_deref()
                .ok_or_else(|| fail("请先在设置中配置 API Key 和模型"))?,
        )
    }
    pub fn available(&self) -> bool {
        self.status == "active" && self.enabled
    }
    pub fn visible(&self, model: &str) -> bool {
        self.models
            .as_ref()
            .is_none_or(|v| v.iter().any(|x| x == model))
    }
}
pub struct Book(pub Vec<Connection>);
pub struct Bot<'a> {
    pub id: &'a str,
    pub connection: Option<&'a str>,
    pub external: bool,
}
pub struct Resolved<'a> {
    pub connection: &'a Connection,
    pub selection: Selection,
    pub image_input: bool,
}
/// Passed only to the trusted model adapter. Selection alone is safe to persist.
pub struct ModelConfig {
    pub selection: Selection,
    pub version: i64,
    pub api_key: Zeroizing<String>,
    pub image_input: bool,
    pub context_window: i64,
    pub max_output_tokens: i64,
    pub context_budget: i64,
    pub ratio: f64,
    pub samples: i64,
    pub trusted: bool,
}
pub enum Use<'a> {
    Bot,
    Input(&'a Value),
    Saved(&'a Value),
}
impl Book {
    pub fn default_connection(&self) -> Option<&Connection> {
        self.0
            .iter()
            .find(|r| r.is_default)
            .or_else(|| self.0.iter().find(|r| r.id == "default"))
    }
    pub fn find(&self, id: &str) -> Option<&Connection> {
        self.0.iter().find(|r| r.id == id)
    }
    pub fn require(&self, id: &str) -> Result<&Connection> {
        self.find(id).ok_or_else(|| fail("供应商不存在或已删除"))
    }
    pub fn bot_connection(&self, bot: &Bot<'_>) -> Option<&Connection> {
        if bot.external {
            return None;
        }
        bot.connection
            .and_then(|id| self.find(id))
            .filter(|c| c.available())
            .or_else(|| self.default_connection())
    }
    pub fn status(&self, bot: &Bot<'_>) -> Value {
        let Some(c) = self.bot_connection(bot).filter(|c| c.status == "active") else {
            return json!({"ready":false,"reason":"no_provider"});
        };
        let reason = if c.ciphertext.is_none() {
            Some("no_key")
        } else if c.default_model.is_empty() && c.selected()["selected_model"] == "" {
            Some("no_model")
        } else {
            None
        };
        match reason {
            Some(reason) => json!({"ready":false,"reason":reason,"provider":c.display_name}),
            None => json!({"ready":true,"provider":c.display_name}),
        }
    }
    pub fn resolve(&self, bot: &Bot<'_>, source: Use<'_>) -> Result<Resolved<'_>> {
        let missing = || fail("请先在设置中配置 API Key 和模型");
        let mut input = &Value::Null;
        let bot_default = match source {
            Use::Bot => true,
            Use::Input(v) => {
                input = v;
                false
            }
            Use::Saved(v) => {
                input = v;
                v["botDefault"] == true
            }
        };
        let c = if matches!(source, Use::Bot) {
            self.bot_connection(bot).ok_or_else(missing)?
        } else {
            if !input.is_object() {
                return Err(fail("单轮模型选择无效"));
            }
            let id = match input.get("connectionId") {
                Some(id) => text(id, 100)?,
                None => self
                    .bot_connection(bot)
                    .ok_or_else(|| fail("请先配置模型连接"))?
                    .id
                    .as_str(),
            };
            self.find(id)
                .filter(|c| {
                    c.enabled && c.workspace_id == "personal" && c.owner_user_id == "local-owner"
                })
                .ok_or_else(|| fail("单轮模型连接不可用"))?
        };
        let requested = match input.get("model") {
            Some(m) if m != "" => Some(text(m, 200)?),
            _ => None,
        };
        if bot.external || c.status != "active" || c.ciphertext.is_none() {
            return Err(missing());
        }
        let saved = c.selection.as_ref().unwrap_or(&Value::Null);
        let model = requested
            .or_else(|| saved["model"].as_str().filter(|s| !s.is_empty()))
            .unwrap_or(&c.default_model);
        if model.is_empty() {
            return Err(fail(format!("请先为「{}」选择模型", c.display_name)));
        }
        let scope = limits::Scope::parse(
            &json!({"provider":c.provider_id,"endpoint":c.endpoint,"model":model}),
        )?;
        if !bot_default && !c.visible(&scope.model) {
            return Err(fail("此模型未在本人连接中启用"));
        }
        if input.get("provider").is_some_and(|p| p != &scope.provider)
            || input.get("endpoint").is_some_and(|e| e != &scope.endpoint)
        {
            return Err(fail("单轮模型连接已变化"));
        }
        // store.ts passes a stored "off" as no preference, but a per-turn
        // "off" is explicit and must survive a restart.
        let reasoning = choice(input)?
            .or_else(|| saved["reasoning"].as_str().filter(|s| EFFORT.contains(s)))
            .unwrap_or("high");
        let image_input = c.options[&scope.model]["imageInput"]
            .as_bool()
            .unwrap_or(true);
        Ok(Resolved {
            connection: c,
            image_input,
            selection: Selection {
                connection_id: c.id.clone(),
                model: scope.model,
                provider: scope.provider,
                endpoint: scope.endpoint,
                reasoning: reasoning.into(),
                bot_default,
            },
        })
    }
    pub fn images(&self) -> Vec<Value> {
        let rows: Vec<_> = self
            .0
            .iter()
            .filter(|c| c.available() && c.provider_id == "openai" && c.ciphertext.is_some())
            .flat_map(|c| c.image_models.iter().map(move |m| (m, c)))
            .collect();
        rows.iter()
            .map(|(m, c)| {
                let id = if rows.iter().filter(|(name, _)| name == m).count() > 1 {
                    format!("{m}@{}", c.display_name)
                } else {
                    m.to_string()
                };
                json!({"id":id,"name":id,"model":m,"connectionId":c.id})
            })
            .collect()
    }
}

impl Book {
    /// Secret-free subset for D03. Bot status uses the per-bot book loaded
    /// with its agent_model_settings, and the external chat gate bypasses it.
    pub fn state(&self) -> Value {
        let default = self.default_connection();
        let mut value = json!({"connections":self.0.iter().map(Connection::public_view).collect::<Vec<_>>(),
            "modelVisibility":{"models":default.and_then(|c|c.models.as_ref()),"version":default.map_or(0,|c|c.models_version)},
            "imageModelSelection":{"models":default.map_or(&[][..],|c|c.image_models.as_slice()),"version":default.map_or(0,|c|c.image_version)},
            "modelStatusDefault":self.status(&Bot{id:"",connection:None,external:false})});
        if let Some(c) = default {
            value["config"] = json!({"id":c.id,"provider_id":c.provider_id,"endpoint":c.endpoint,"default_model":c.default_model,"configured":i32::from(c.ciphertext.is_some())});
        }
        value
    }
}
