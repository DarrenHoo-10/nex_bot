use super::*;
use crate::domains::approvals::app_only;
use regex::Regex;
use std::sync::LazyLock;

// shared/secrets.ts uses a non-Unicode JS regexp: count UTF-16 code units,
// use ASCII word boundaries and ignore ASCII case. Preserve the original
// strings for vault masking, Unicode control checks and the card itself.
fn js_units(text: &str) -> String {
    text.encode_utf16()
        .map(|unit| match unit {
            0xfeff => ' ',
            0x85 => '!',
            n => char::from_u32(u32::from(n))
                .unwrap_or(char::REPLACEMENT_CHARACTER)
                .to_ascii_lowercase(),
        })
        .collect()
}

fn looks_secret(raw: &str) -> bool {
    static LIKE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"-----begin [^\r\n\x{2028}\x{2029}]*private key-----|(?-u:\bsk-[\w-]{16,})|(?:密码|密钥|password|api[_ -]?key)\s*[:=：]\s*\S{6,}")
            .expect("shared credential pattern")
    });
    LIKE.is_match(&js_units(raw))
}

fn hidden(tool: &str, args: &str, policy: &Value, redacted: bool) -> bool {
    static FIELD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#""(?:[^"\\]*(?:password|secret|token|api[_-]?key|private[_-]?key|authorization|credential)|密码|密钥)"\s*:"#)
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
    let Ok(snapshot) = serde_json::from_str::<Value>(policy.as_str().unwrap_or("{}")) else {
        return true;
    };
    let blocked = snapshot.is_null()
        || snapshot["secretOriginMismatch"] == true
        || snapshot["rememberDisabled"] == true;
    app_only(tool, args, blocked)
        || looks_secret(&format!("{tool} {args}"))
        || FIELD.is_match(&js_units(args))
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
    fn credential_boundaries_follow_js_code_units() {
        for label in [
            "密码", "密钥", "password", "PASSword", "ApiKey", "api key", "API_KEY", "api-key",
        ] {
            for delimiter in [":", "：", "="] {
                for space in ["", "\u{feff}", "\u{3000}", "\n"] {
                    let prefix = format!("{label}{space}{delimiter}{space}");
                    assert!(!looks_secret(&format!("{prefix}12🙂3")));
                    assert!(looks_secret(&format!("{prefix}12🙂34")));
                }
            }
        }
        let prefix = ["-----", "BEGIN "].concat();
        let suffix = ["PRIVATE", " KEY-----"].concat();
        for (middle, expected) in [
            ("", true),
            ("Some ", true),
            ("\r", false),
            ("\n", false),
            ("\u{2028}", false),
            ("\u{2029}", false),
        ] {
            assert_eq!(looks_secret(&format!("{prefix}{middle}{suffix}")), expected);
        }
        for length in [15, 16, 17] {
            let candidate = format!("sK-{}", "x".repeat(length));
            for before in ["", "中", "-", "🙂"] {
                assert_eq!(looks_secret(&format!("{before}{candidate}")), length >= 16);
            }
            for before in ["a", "0", "_"] {
                assert!(!looks_secret(&format!("{before}{candidate}")));
            }
        }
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
            r#"{"secretary":"token count"}"#,
            r#"{"tokenCount":1}"#,
            r#"{"密码提示":"yes"}"#,
            r#"{"value":"short sk-"}"#,
        ] {
            assert!(!blocked("report.tokens", args, "{}", false));
        }
        for args in [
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
