use super::*;
use crate::domains::approvals::{app_only, sensitive};
use regex::Regex;
use std::sync::LazyLock;

fn hidden(tool: &str, args: &str, policy: &Value, redacted: bool) -> bool {
    static FIELD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)"(?:[^"\\]*(?:password|secret|token|api[_-]?key|private[_-]?key|authorization|credential)|密码|密钥)"\s*:"#)
            .expect("WeCom sensitive field")
    });
    static CONTROL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[\p{Cc}\p{Cf}]").expect("control or format"));
    if redacted
        || tool.encode_utf16().count() > 30
        || args.encode_utf16().count() > 112
        || CONTROL.is_match(tool)
        || CONTROL.is_match(args)
    {
        return true;
    }
    let Ok(snapshot) = serde_json::from_str::<Value>(policy.as_str().unwrap_or_default()) else {
        return true;
    };
    let blocked = !snapshot.is_object()
        || snapshot["secretOriginMismatch"] == true
        || snapshot["rememberDisabled"] == true;
    app_only(tool, args, blocked) || sensitive(tool) || sensitive(args) || FIELD.is_match(args)
}

pub fn approval(row: &Value, redacted: bool) -> Value {
    let tool = s(&row["tool_name"]);
    let args = s(&row["arguments_json"]);
    if hidden(tool, args, &row["policy"], redacted) {
        return json!({"markdown":"请在 NexBot 中审批此操作"});
    }
    let digest = s(&row["argument_hash"]);
    json!({"card":{"card_type":"button_interaction","task_id":row["id"],"main_title":{"title":"请求审批","desc":tool},"sub_title_text":args,"button_list":[{"text":"同意","style":1,"key":format!("allow:{digest}")},{"text":"拒绝","style":2,"key":format!("deny:{digest}")}]}})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_credentials_invalid_snapshots_and_malformed_arguments() {
        let card = |args: &str, policy: Value| {
            approval(
                &json!({"tool_name":"run","arguments_json":args,"policy":policy}),
                false,
            )
        };
        for marker in [
            ["-----BEGIN RSA ", "PRIVATE KEY-----"].concat(),
            ["sec_", "abcdefghijkl.field"].concat(),
            ["api key", " = ", "sample"].concat(),
            format!("{}{}", "ghp_", "x".repeat(24)),
        ] {
            assert!(card(&json!({"value":marker}).to_string(), json!("{}"))["card"].is_null());
        }
        for snapshot in [
            Value::Null,
            json!("null"),
            json!("[1]"),
            json!("broken"),
            json!(1),
        ] {
            assert!(card("{}", snapshot)["card"].is_null());
        }
        assert!(card("broken", json!("{}"))["card"].is_null());
        assert!(card(r#"{"limit":5}"#, json!("{}"))["card"].is_object());
    }

    #[test]
    fn payload_uses_field_suffixes_policy_vault_and_decoded_refs() {
        let blocked = |tool: &str, args: &str, policy: &str, redacted: bool| {
            approval(
                &json!({"tool_name":tool,"arguments_json":args,"policy":policy}),
                redacted,
            )["card"]
                .is_null()
        };
        for field in [
            "refreshToken",
            "PaSsWoRd",
            "mySECRET",
            "api_key",
            "api-key",
            "privateKey",
            "authorization",
            "credential",
            "密码",
            "密钥",
        ] {
            assert!(blocked("run", &json!({(field):1}).to_string(), "{}", false));
        }
        for args in [
            r#"{"tokenCount":1}"#,
            r#"{"密码提示":"yes"}"#,
            r#"{"value":"short sk-"}"#,
        ] {
            assert!(!blocked("report.tokens", args, "{}", false));
        }
        for args in [
            r#"{"secretary":"token count"}"#,
            r#"{"x":"\u0073ec_abcdefghijkl.field"}"#,
            r#"{"sec_abcdefghijkl.field":1}"#,
            "{",
            r#"{"nested":"{{secret:"}"#,
        ] {
            assert!(blocked("run", args, "{}", false));
        }
        for snapshot in [
            r#"{"secretOriginMismatch":true}"#,
            r#"{"rememberDisabled":true}"#,
            "{",
            "null",
        ] {
            assert!(blocked("run", "{}", snapshot, false));
        }
        for tool in ["plan.x", "secret.x", "control\n", "format\u{202a}"] {
            assert!(blocked(tool, "{}", "{}", false));
        }
        assert!(blocked("run", "{}", "{}", true));
        assert!(!blocked(
            &"🙂".repeat(15),
            &json!("🙂".repeat(55)).to_string(),
            "{}",
            false
        ));
        assert!(blocked(&"🙂".repeat(16), "{}", "{}", false));
        assert!(blocked(
            "run",
            &json!("🙂".repeat(56)).to_string(),
            "{}",
            false
        ));
    }
}
