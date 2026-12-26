//! D02 wire types. Credentials deliberately do not implement Debug.
use crate::public::NicknameQuota;
use serde::{Deserialize, Serialize};
pub const ENVELOPE: &str = "x-nex-route";
pub const SIGNATURE: &str = "x-nex-signature";
pub const CHECK: &str = "/internal/identity/check";

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Login {
    pub token: String,
    pub session_id: String,
    pub expires_at: i64,
    pub core_id: String,
    pub protocol: String,
    pub version: u8,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub nickname: String,
    pub is_custom: bool,
    pub version: i64,
    pub quota: NicknameQuota,
}
#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Upstream {
    pub cookie: String,
    pub csrf: String,
    pub subject: String,
    pub display_name: String,
    pub email: Option<String>,
    pub expires_at: i64,
    #[serde(default)]
    pub is_internal: bool,
}
#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Choice {
    pub provider: String,
    pub ticket: String,
    pub expires_at: i64,
}
#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Challenge {
    pub name: String,
    pub instance_hash: Option<String>,
    pub account: String,
    pub nonce: String,
    pub version: i64,
    pub purpose: String,
    pub operator: Option<String>,
    pub method: Option<String>,
    pub provider: Option<String>,
    pub verifier: Option<String>,
    pub redirect_uri: Option<String>,
    #[serde(default)]
    pub app_return: bool,
    pub upstream: Option<Upstream>,
    pub apple_nonce: Option<String>,
    pub choice: Option<Choice>,
}
#[derive(Serialize, Clone)]
pub struct Client {
    pub session_id: String,
    pub name: String,
    pub last_seen_at: i64,
    pub created_at: i64,
    pub expires_at: i64,
    pub revoked_at: Option<i64>,
    #[serde(skip)]
    pub client_instance_hash: Option<String>,
}
