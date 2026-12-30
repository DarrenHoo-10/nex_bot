//! D06 preview data. Older clients require the complete counts object.
use serde::Serialize;
#[derive(Default, Serialize)]
pub struct Counts {
    pub conversations: i64,
    pub messages: i64,
    pub memories: i64,
    pub routines: i64,
    pub todos: i64,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub preview_id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub counts: Option<Counts>,
    pub blocked: bool,
    pub blockers: Vec<String>,
    pub stoppable: bool,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Operation {
    pub operation_id: String,
    pub replacement_id: Option<String>,
    pub status: &'static str,
}
