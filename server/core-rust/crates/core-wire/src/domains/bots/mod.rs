//! D06 preview data. Only these counts and short blocker summaries go to clients.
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
    pub counts: Counts,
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
