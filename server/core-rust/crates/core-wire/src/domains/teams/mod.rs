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
    pub fn valid(&self) -> bool {
        let fits = |s: &str, limit: usize| {
            !s.is_empty() && s.encode_utf16().count() <= limit && !s.contains('\0')
        };
        self.kind == "cli.team.call"
            && fits(&self.call_id, 64)
            && fits(&self.command, 64)
            && self.args.is_object()
            && self
                .args
                .get("_teamBinding")
                .is_none_or(|v| v.as_str().is_some_and(super::cli_sessions::team_binding_id))
            && self
                .r#ref
                .as_deref()
                .map_or(self.command == "open" && !self.native, |reference| {
                    reference.split_once(':').is_some_and(|(engine, id)| {
                        matches!(engine, "pi" | "claude" | "codex" | "agy" | "zcode")
                            && fits(id, 200)
                    })
                })
    }
    pub fn request(&self) -> Option<String> {
        self.request_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .filter(|s| s.encode_utf16().count() <= 128)
            .map(str::to_owned)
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
            let message = body["error"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("协作命令失败");
            reply["error"] =
                String::from_utf16_lossy(&message.encode_utf16().take(1000).collect::<Vec<_>>())
                    .into()
        }
        reply
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn team_call_keeps_only_well_formed_binding_proofs() {
        let mut call: TeamCall = serde_json::from_value(json!({"type":"cli.team.call",
            "callId":"call","ref":"codex:worker","command":"task","args":{"_teamBinding":"instance-2"}})).unwrap();
        assert!(call.valid());
        assert_eq!(call.args["_teamBinding"], "instance-2");
        for bad in [json!(null), json!(true), json!(""), json!("a b")] {
            call.args["_teamBinding"] = bad;
            assert!(!call.valid());
        }
    }
    #[test]
    fn replay_uses_current_transport_id() {
        let call:TeamCall=serde_json::from_value(json!({"type":"cli.team.call","callId":"b","requestId":" x ","ref":"pi:1","command":"report","args":{}})).unwrap();
        assert_eq!(
            call.reply(&json!({"ok":true,"callId":"a","data":{"worker":"pi-1"},"error":"old"})),
            json!({"type":"cli.team.result","callId":"b","requestId":"x","ok":true,"data":{"worker":"pi-1"}})
        );
    }
    #[test]
    fn limits_are_utf16_units() {
        let mut call:TeamCall=serde_json::from_value(json!({"type":"cli.team.call","callId":"local","requestId":"🤖".repeat(65),"ref":"codex:l","command":"start","args":{}})).unwrap();
        assert!(call.valid());
        assert!(call.request().is_none());
        let result = call.reply(&json!({"ok":false,"error":"🤖".repeat(600)}));
        assert_eq!(
            result["error"].as_str().unwrap().encode_utf16().count(),
            1000
        );
        call.r#ref = None;
        assert!(!call.valid());
        call.command = "open".into();
        assert!(call.valid());
    }
}
