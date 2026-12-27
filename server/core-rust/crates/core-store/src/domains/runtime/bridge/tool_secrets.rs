//! Version pins are the only secret metadata recorded with a proposal.
//! Resolve material only for an executing, authorized sink on a write handle.
use super::*;
use crate::domains::vault::Audit;
use core_domain::domains::external_bots::net;
use std::collections::BTreeMap;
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
fn refs(args: &Value) -> Result<References> {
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

impl Workspace {
    pub(super) async fn pins<M: Send>(&self, tx: &mut PgTx<M>, args: &Value) -> Result<Value> {
        let mut versions = json!({});
        for (id, field) in refs(args)?.into_values() {
            let (_, _, version) = tx.vault_describe_ref(&id, &field).await?;
            versions[id] = json!(version);
        }
        Ok(versions)
    }
    pub(super) async fn device_material(
        &self,
        tx: &mut PgWrite,
        op: &Operation,
    ) -> Result<Option<Value>> {
        tx.lock_workflow().await?;
        self.verify_tool(tx, op).await?;
        let args = json!(op.args);
        let fields = refs(&args)?;
        if fields.is_empty() {
            return Ok(None);
        }
        let sink = match op.action.as_str() {
            "device.exec" => "exec",
            "device.computer" => "type",
            _ => return Err(CoreError::Forbidden),
        };
        let (bot,pins):(String,Value)=get!(tx,"SELECT bot_id,authorization_snapshot_json::jsonb->'vaultVersions' FROM app.tool_calls
            WHERE wid=app.current_wid() AND id=$1 AND status='executing' AND target_kind='device' FOR UPDATE",&op.call_id).ok_or(CoreError::Forbidden)?;
        let actor = format!("bot:{bot}");
        let audit = Audit {
            actor: &actor,
            call: Some(&op.call_id),
            channel: tx.tool_caller(&op.task).await?.channel.unwrap_or("app"),
            sink: Some(sink),
        };
        let mut result = if sink == "exec" {
            json!({"env":{}})
        } else {
            json!({})
        };
        for (name, (id, key)) in fields {
            let version = pins[&id].as_i64().ok_or(CoreError::Forbidden)?;
            let values = tx
                .vault_resolve(
                    &self.vault,
                    &id,
                    version,
                    std::slice::from_ref(&key),
                    &audit,
                )
                .await?;
            let value = values.field(&key).ok_or(CoreError::Forbidden)?;
            if sink == "exec" {
                result["env"][name] = json!(value)
            } else {
                result["text"] = json!(value)
            }
        }
        Ok(Some(result))
    }
}

impl Workspace {
    pub async fn fetch_material(
        &self,
        tx: &mut PgWrite,
        op: &Operation,
    ) -> Result<(Value, core_domain::domains::vault::Masks, bool)> {
        tx.lock_workflow().await?;
        self.verify_tool(tx, op).await?;
        let mut args = json!(op.args);
        let (bot,pins):(String,Value)=get!(tx,"SELECT bot_id,authorization_snapshot_json::jsonb->'vaultVersions' FROM app.tool_calls
            WHERE wid=app.current_wid() AND id=$1 AND status='executing' AND tool_name='web.fetch' FOR UPDATE",&op.call_id).ok_or(CoreError::Forbidden)?;
        let actor = format!("bot:{bot}");
        let audit = Audit {
            actor: &actor,
            call: Some(&op.call_id),
            channel: tx.tool_caller(&op.task).await?.channel.unwrap_or("app"),
            sink: Some("fetch"),
        };
        let mut values = BTreeMap::new();
        for (name, (id, key)) in refs(&args)? {
            let version = pins[&id].as_i64().ok_or(CoreError::Forbidden)?;
            let resolved = tx
                .vault_resolve(
                    &self.vault,
                    &id,
                    version,
                    std::slice::from_ref(&key),
                    &audit,
                )
                .await?;
            values.insert(
                name,
                resolved.field(&key).ok_or(CoreError::Forbidden)?.to_owned(),
            );
        }
        net::substitute(&mut args, &values)?;
        args["method"] = json!(
            args["method"]
                .as_str()
                .unwrap_or("GET")
                .trim()
                .to_ascii_uppercase()
        );
        if args.get("headers").is_none() {
            args["headers"] = json!({});
        }
        Ok((args, tx.vault_masks(&self.vault).await?, !values.is_empty()))
    }
}
