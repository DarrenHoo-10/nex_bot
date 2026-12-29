//! D15. Public provider lists and durable task selections never carry credentials.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Selection {
    pub connection_id: String,
    pub model: String,
    pub reasoning: String,
    pub provider: String,
    pub endpoint: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bot_default: bool,
}

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Directory {
    pub models: Vec<String>,
    pub has_more: bool,
    pub names: BTreeMap<String, String>,
}
#[derive(Serialize, Deserialize, Default, Clone, Copy)]
#[serde(rename_all = "camelCase")]
pub struct Manual {
    pub context_window: Option<i64>,
    pub max_output_tokens: Option<i64>,
    pub context_budget: Option<i64>,
}
