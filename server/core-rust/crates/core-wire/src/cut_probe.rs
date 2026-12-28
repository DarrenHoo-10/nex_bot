//! Private G -> W requests on the existing signed service connection.
//! No public route, browser credential, generic task or todo fields.
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const PATH: &str = "/internal/cut/probe";
pub const ROUTE: &str = "POST /internal/cut/probe";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub cut_id: Uuid,
    pub operation: Operation,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    Status,
    Read,
    Handshake,
    Complete { id: String },
    Event { id: String, cursor: i64, boot: Uuid },
    Remove { id: String },
}
