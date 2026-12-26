use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DeviceQuery {
    pub id: String,
    pub lease: Option<String>,
    pub started_at: String,
    pub seq: String,
    pub task_id: String,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Paired {
    pub device_id: String,
    pub token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub core_id: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Receipt<'a> {
    pub call_id: String,
    pub argument_hash: String,
    pub result_hash: String,
    #[serde(borrow)]
    pub result: &'a serde_json::value::RawValue,
    #[serde(default)]
    pub failed: bool,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Command<'a> {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub call_id: &'a str,
    pub canonical_envelope: &'a str,
    pub argument_hash: &'a str,
    pub local_policy_version: i64,
    pub lease_seq: u32,
    pub lease_ms: i64,
    pub lease_expires_at: i64,
    pub deadline_at: i64,
    pub args: &'a Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret_material: Option<&'a Value>,
}
#[derive(Clone)]
pub struct Outstanding {
    pub id: String,
    pub argument_hash: String,
    pub task_status: String,
    pub operation: Option<String>,
}
impl Outstanding {
    pub fn frame(&self, v2: bool, phone: bool) -> Value {
        let mut item = json!({"id":self.id,"argument_hash":self.argument_hash});
        if !v2 {
            item["task_status"] = json!(self.task_status);
            if phone {
                item["operation"] = json!(self.operation)
            }
        }
        item
    }
    pub fn cancel(&self) -> Value {
        json!({"type":"cancel","callId":self.id,"argumentHash":self.argument_hash})
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DeviceStatus {
    Online,
    Sleeping,
    Offline,
}
impl DeviceStatus {
    pub fn from_presence(online: bool, wakeable: bool) -> Self {
        if online {
            Self::Online
        } else if wakeable {
            Self::Sleeping
        } else {
            Self::Offline
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum WakeState {
    Idle,
    Waking,
    Failed,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WakeInfo {
    pub wakeable: bool,
    pub wake_state: WakeState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wake_error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WakeResult {
    pub device_id: String,
    pub ok: bool,
    pub online: bool,
    pub status: DeviceStatus,
    pub detail: String,
}
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BoundDevice {
    pub id: String,
    pub name: String,
    pub platform: String,
    pub online: bool,
    pub status: DeviceStatus,
    pub wakeable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wake_state: Option<WakeState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wake_error: Option<String>,
}
