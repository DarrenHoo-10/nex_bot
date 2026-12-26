//! Device team frames. Only the authenticated DCP link supplies a device ID.
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct TeamCall {
    #[serde(rename = "type")]
    pub kind: String,
    pub call_id: String,
    pub request_id: Option<String>,
    pub r#ref: Option<String>,
    pub command: String,
    pub args: Value,
    #[serde(default)]
    pub native: bool,
}
impl TeamCall {
    pub fn request(&self) -> Option<String> {
        self.request_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(128).collect())
    }
    pub fn reply(&self, body: &Value) -> Value {
        let mut reply =
            json!({"type":"cli.team.result","callId":self.call_id,"ok":body["ok"]==true});
        for key in ["text", "data", "status", "uncertain"] {
            if let Some(v) = body.get(key) {
                reply[key] = v.clone()
            }
        }
        if let Some(id) = self.request() {
            reply["requestId"] = id.into()
        }
        if body["ok"] != true {
            reply["error"] = body["error"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("协作命令失败")
                .into()
        }
        reply
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replay_uses_current_transport_id() {
        let call:TeamCall=serde_json::from_value(json!({"type":"cli.team.call","callId":"b","requestId":" x ","ref":"pi:1","command":"report","args":{}})).unwrap();
        assert_eq!(
            call.reply(&json!({"ok":true,"callId":"a","data":{"worker":"pi-1"},"error":"old"})),
            json!({"type":"cli.team.result","callId":"b","requestId":"x","ok":true,"data":{"worker":"pi-1"}})
        );
    }
}
