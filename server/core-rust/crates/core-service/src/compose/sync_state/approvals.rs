use super::*;
use regex::Regex;
use std::{collections::HashMap, sync::LazyLock};

pub(super) async fn cards(tx: &mut PgRead, key: &VaultKey) -> Result<Value> {
    let entries = tx.state_approval_cards(key).await?;
    let masks = tx.vault_masks(key).await?;
    let mut labels = HashMap::new();
    if entries.iter().any(|(r, _)| {
        r["arguments_json"]
            .as_str()
            .is_some_and(|s| s.contains("sec_"))
    }) {
        let items = tx.vault_list("").await?;
        for item in items["items"].as_array().ok_or(CoreError::Internal)? {
            let field =
                |v: &Value, k: &str| v[k].as_str().map(str::to_owned).ok_or(CoreError::Internal);
            let id = field(item, "id")?;
            let scene = field(item, "scene")?;
            for f in core_domain::domains::vault::fields(&item["form"])? {
                labels.insert(
                    format!("{id}.{}", field(f, "key")?),
                    format!("🔑 {scene} · {}", field(f, "label")?),
                );
            }
        }
    }
    let mut rows = Vec::with_capacity(entries.len());
    for (mut row, device_name) in entries {
        let raw_args = row["arguments_json"].as_str().ok_or(CoreError::Internal)?;
        let tool_name = row["tool_name"].as_str().ok_or(CoreError::Internal)?;
        let auth_snap = row["authorization_snapshot_json"]
            .as_str()
            .unwrap_or("{}");
        let assessed = core_domain::domains::sync_push::preview::assess_bot_approval(
            &masks,
            tool_name,
            raw_args,
            auth_snap,
            device_name.as_deref(),
        );
        let mut args: Value =
            serde_json::from_str(raw_args).map_err(|_| CoreError::Internal)?;
        display(&mut args, &labels, 0);
        row["display_arguments_json"] = Value::String(args.to_string());
        row["quick"] = json!(assessed.quick);
        row["command"] = json!(assessed.command);
        row["mobile_preview"] = json!(assessed.preview);
        rows.push(row);
    }
    Ok(json!({"approvals":rows}))
}

fn display(v: &mut Value, labels: &HashMap<String, String>, depth: u8) {
    if labels.is_empty() || depth > 32 {
        return;
    }
    static REF: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"\{\{secret:(sec_[a-z2-7]{12}\.[a-z][a-z0-9_]{0,31})\}\}|(sec_[a-z2-7]{12}\.[a-z][a-z0-9_]{0,31})").unwrap()
    });
    match v {
        Value::String(text) => {
            let word = |b: &u8| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_';
            *text = REF
                .replace_all(text, |cap: &regex::Captures<'_>| {
                    let found = cap.get(0).expect("reference");
                    if cap.get(2).is_some()
                        && (text
                            .as_bytes()
                            .get(found.start().wrapping_sub(1))
                            .is_some_and(word)
                            || text.as_bytes().get(found.end()).is_some_and(word))
                    {
                        return found.as_str().to_owned();
                    }
                    let id = cap.get(1).or_else(|| cap.get(2)).expect("reference id");
                    labels
                        .get(id.as_str())
                        .cloned()
                        .unwrap_or_else(|| found.as_str().to_owned())
                })
                .into_owned();
        }
        Value::Object(o) => o.values_mut().for_each(|v| display(v, labels, depth + 1)),
        Value::Array(a) => a.iter_mut().for_each(|v| display(v, labels, depth + 1)),
        _ => {}
    }
}

#[tokio::test]
async fn pending_card_includes_the_origin_and_the_rendered_arguments() {
    use core_store::postgres::fixture::{call, isolated};
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=super::tests::context(db.wid,Principal::User("local-owner".into())).await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        let seed=include_str!("../../../../../fixtures/D09/approval-parents.sql");
        db.seed(&store,&ctx,&fence,seed).await;
        db.seed(&store,&ctx,&fence,"INSERT INTO app.approvals(wid,id,tool_call_id,workspace_id,owner_user_id,argument_hash,bot_policy_version,status,created_at,expires_at)
        VALUES(app.current_wid(),'card','call','personal','local-owner',repeat('a',64),1,'pending',3,9007199254740991)").await;
        let mut tx=store.read(&ctx).await.unwrap();
        let out=cards(&mut tx,&super::tests::fixture_live("test").vault).await.unwrap();
        let card=&out["approvals"][0];
        assert_eq!(card["root_conversation_id"],"conv");
        assert_eq!(card["root_bot_id"],"b");
        assert_eq!(card["call_id"],"call");
        assert_eq!(card["tool_name"],"device.exec");
        assert_eq!(card["display_arguments_json"],card["arguments_json"]);
        assert_eq!(card["remember_label"],"执行终端命令 · dev");
        assert_eq!(card["remember_disabled"],false);
        assert!(card.get("review_reason").is_none());
        assert!(card["quick"].is_boolean());
        assert!(card["command"].is_boolean());
        assert!(card["mobile_preview"].is_string());
        let mut args=json!({"v":["{{secret:sec_abcdefghijkl.pin}}","sec_abcdefghijkl.pin"]});
        display(&mut args,&HashMap::from([("sec_abcdefghijkl.pin".into(),"🔑 示例 · 口令".into())]),0);
        assert_eq!(args["v"],json!(["🔑 示例 · 口令","🔑 示例 · 口令"]));
    }).await;
}
