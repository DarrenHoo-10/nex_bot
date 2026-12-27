//! D02 wire types. Credentials deliberately do not implement Debug.
use crate::public::NicknameQuota;
use serde::{Deserialize, Serialize};
pub const ENVELOPE: &str = "x-nex-route";
pub const SIGNATURE: &str = "x-nex-signature";
pub const CHECK: &str = "/internal/identity/check";
pub const COLLECTOR_OWNER: &str = "/internal/collector/owner";

/// Public identity fields for a collector, scoped to the primary workspace.
#[derive(Serialize, Deserialize, PartialEq, Eq)]
pub struct CollectorOwner {
    pub subject: String,
    pub display: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Login {
    // N returns this only after accepting onboarding in the grant transaction.
    // G exposes it only on the registration response.
    #[serde(default, skip_serializing)]
    pub needs_nickname: bool,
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
    pub needs_nickname: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggested_nickname: Option<String>,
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
    #[serde(skip_serializing_if = "Option::is_none")]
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
    // Only persisted inside the encrypted login secret. Retries may use
    // a completed response only for the same submitted step and browser.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_digest: Option<String>,
    #[serde(default)]
    pub legacy_grant: bool,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance_hash: Option<String>,
    pub account: String,
    pub nonce: String,
    pub version: i64,
    pub purpose: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operator: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verifier: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
    #[serde(default)]
    pub app_return: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream: Option<Upstream>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub apple_nonce: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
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
