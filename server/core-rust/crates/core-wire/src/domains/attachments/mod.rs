use serde::{Deserialize, Serialize};
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct File {
    pub id: String,
    pub bot_id: String,
    pub name: String,
    pub mime: String,
    pub size: i64,
}
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Query {
    pub bot: Option<String>,
    pub bot_id: Option<String>,
    pub attachment_id: Option<String>,
    pub call_id: Option<String>,
    pub path: Option<String>,
    pub preview: String,
    pub compact: String,
    pub download: String,
}
#[derive(Serialize, Deserialize, PartialEq, Debug)]
pub struct Annotation {
    pub id: String,
    pub start: i64,
    pub end: i64,
    pub body: String,
}
#[derive(Serialize)]
#[serde(untagged, rename_all_fields = "camelCase")]
pub enum ArchiveResult {
    Next { next_part: i32 },
    Complete { attachment: File },
    Cancelled { cancelled: bool },
}
