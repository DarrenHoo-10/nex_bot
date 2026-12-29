//! Pure frozen-card classification shared by the offline importer and W.
//! A positive result grants no authority without a matching immutable proof.
use core_domain::{
    CoreError, Result,
    domains::{
        approvals::{app_only, sensitive},
        external_bots::net,
        vault,
    },
    legacy_digest::{canonical, hash},
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub const FACTS_SQL: &str = include_str!("legacy_facts.sql");
pub const VERSION: &str = "legacy-approval-v1";
type References = BTreeMap<String, (String, String)>;

fn pair(value: &str) -> Result<(String, String)> {
    let (id, key) = value.split_once('.').ok_or(CoreError::Forbidden)?;
    vault::item_id(id)?;
    if key.is_empty()
        || key.len() > 32
        || !key.as_bytes()[0].is_ascii_lowercase()
        || !key
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
    {
        return Err(CoreError::Forbidden);
    }
    Ok((id.to_string(), key.to_string()))
}
fn no_secret_references(args: &Value) -> bool {
    refs(args).is_ok_and(|r| r.is_empty())
}
pub(crate) fn refs(args: &Value) -> Result<References> {
    let mut refs = References::new();
    let mut rest = args.clone();
    match args["action"].as_str() {
        Some("device.exec") if args.get("secretEnv").is_some() => {
            let env = args["secretEnv"]
                .as_object()
                .filter(|v| v.len() <= 16)
                .ok_or(CoreError::Forbidden)?;
            for (name, r) in env {
                if name.is_empty()
                    || name.len() > 64
                    || name.as_bytes()[0].is_ascii_digit()
                    || !name.bytes().all(|b| b == b'_' || b.is_ascii_alphanumeric())
                {
                    return Err(CoreError::Forbidden);
                }
                refs.insert(name.clone(), pair(r.as_str().ok_or(CoreError::Forbidden)?)?);
            }
            rest["secretEnv"] = Value::Null;
        }
        Some("device.computer")
            if matches!(args["operation"].as_str(), Some("type_text" | "set_value")) =>
        {
            for key in ["text", "value"] {
                if key == "value" && args["operation"] != "set_value" {
                    continue;
                }
                if let Some(r) = args["parameters"][key]
                    .as_str()
                    .and_then(|s| s.strip_prefix("{{secret:")?.strip_suffix("}}"))
                {
                    if refs.insert("text".into(), pair(r)?).is_some() {
                        return Err(CoreError::Forbidden);
                    }
                    rest["parameters"][key] = Value::Null;
                }
            }
        }
        Some("web.fetch") => {
            net::validate_fetch(args)?;
            for (id, k) in net::references(args) {
                refs.insert(format!("{id}.{k}"), (id, k));
            }
            rest["headers"] = Value::Null;
            rest["body"] = Value::Null;
        }
        _ => (),
    }
    if rest.get("secretEnv").is_some_and(|v| !v.is_null()) || rest.to_string().contains("{{secret:")
    {
        return Err(CoreError::Forbidden);
    }
    Ok(refs)
}

pub(crate) fn derive(record: &Value) -> Option<Value> {
    if record["valid"] != true {
        return None;
    }
    let raw = record["raw"].as_str()?;
    let original: Value = serde_json::from_str(raw).ok()?;
    let fields = original.as_object()?;
    if !fields.keys().all(|k| {
        matches!(
            k.as_str(),
            "policyVersion"
                | "localPolicyVersion"
                | "topicAudience"
                | "topicConversationId"
                | "rememberDisabled"
        )
    }) || original["policyVersion"] != record["policy"]
        || record["policy"].as_i64()? <= 0
        || original.get("rememberDisabled").is_some_and(|v| v != true)
        || !fields.contains_key("localPolicyVersion")
    {
        return None;
    }
    match record["topic"].as_str() {
        Some(id)
            if original["topicAudience"] == "private" && original["topicConversationId"] == id => {}
        None if !fields.contains_key("topicAudience")
            && !fields.contains_key("topicConversationId") => {}
        _ => return None,
    }
    let args_raw = record["args"].as_str()?;
    let args: Value = serde_json::from_str(args_raw).ok()?;
    let action = record["action"].as_str()?;
    let target = record["target"].as_str()?;
    if args["action"] != action
        || canonical(&args) != args_raw
        || !no_secret_references(&args)
        || app_only(action, args_raw, false)
        || sensitive(args_raw)
    {
        return None;
    }
    // Only original target forms with a provable, versioned resource.
    // Unversioned requests and actions needing extra grants go to reissue.
    let local = match action {
        "device.exec"
            if record["kind"] == "device"
                && args["deviceId"] == target
                && args["command"]
                    .as_str()
                    .is_some_and(|v| !v.trim().is_empty())
                && original["localPolicyVersion"].as_i64()? > 0
                && original["localPolicyVersion"] == record["grant"] =>
        {
            Some(record["grant"].as_i64()?)
        }
        "ask.choice"
            if record["kind"] == "connector"
                && record["bot"] == target
                && original["localPolicyVersion"].is_null() =>
        {
            None
        }
        _ => return None,
    };
    let expected = canonical(
        &json!({"version":1,"callId":record["call"],"taskId":record["task"],"botId":record["bot"],"capability":action,"targetId":target,"arguments":args}),
    );
    if record["envelope"] != expected || record["digest"] != hash(&expected) {
        return None;
    }
    Some(
        json!({"policyVersion":record["policy"],"modeVersion":record["mode"],
        "channel":null,"public":false,"requireApproval":true,"rememberDisabled":true,
        "secretOriginMismatch":false,"resourceVersion":local.unwrap_or(0),"localVersion":local,"vaultVersions":{}}),
    )
}

/// This is a classification of the immutable frozen proposal only. The
/// consumer additionally requires an authentic PG record and live permission.
pub fn disposition(row: &Value) -> Result<&'static str> {
    if row["linked"] != true {
        return Err(CoreError::Conflict);
    }
    if row["unsent"] != true {
        return Ok("reconcile");
    }
    Ok(if derive(row).is_some() {
        "resume"
    } else {
        "reissue"
    })
}
