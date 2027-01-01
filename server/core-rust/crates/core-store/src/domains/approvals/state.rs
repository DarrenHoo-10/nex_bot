use super::*;
use crate::postgres::PgRead;

impl PgRead {
    pub async fn state_approval_rules(&mut self) -> Result<Vec<Value>> {
        let rows=sqlx::query_as::<_,(Value,bool,Option<String>)>(
            "SELECT to_jsonb(r)-'wid',coalesce(p.version=r.policy_version AND CASE
              WHEN r.action LIKE 'device.%' THEN d.status='bound' AND g.status='active' AND g.policy_version=r.resource_version
              WHEN r.action='connector.call' THEN c.enabled=1 AND c.version=r.resource_version AND EXISTS(
                   SELECT FROM jsonb_array_elements(c.tools_json::jsonb) AS tool
                   WHERE tool->>'name'=r.operation OR tool=to_jsonb(r.operation))
              WHEN r.action='agent.update' THEN a.status='active'
              WHEN r.action='skill.delete' THEN EXISTS (SELECT FROM app.bot_skills s WHERE s.bot_id=r.bot_id AND s.id=r.target_id)
              ELSE true END,false),CASE WHEN r.action LIKE 'device.%' OR r.action LIKE 'cli.%' THEN d.name
              WHEN r.action='connector.call' THEN c.name ELSE a.name END
             FROM app.agent_approval_rules r JOIN app.bots b ON b.id=r.bot_id
             LEFT JOIN app.bot_policies p ON p.bot_id=b.id
             LEFT JOIN app.devices d ON d.id=CASE WHEN r.action LIKE 'cli.%' AND r.action<>'cli.start'
                   THEN split_part(r.target_id,':',1) ELSE r.target_id END AND d.owner_user_id='local-owner'
             LEFT JOIN app.device_local_grants g ON g.device_id=d.id AND g.local_grant_id='shared'
             LEFT JOIN app.personal_connectors c ON c.id=r.target_id AND c.owner_user_id='local-owner'
             LEFT JOIN app.bots a ON a.id=r.target_id AND a.owner_user_id='local-owner'
             WHERE b.owner_user_id='local-owner' AND b.workspace_id='personal' AND b.status='active' ORDER BY r.created_at,r.id")
            .fetch_all(self.connection()).await.map_err(db_error)?;
        rows.into_iter()
            .map(|(mut row, active, name)| {
                let action = row["action"].as_str().ok_or(CoreError::Internal)?;
                let target = row["target_id"].as_str().unwrap_or_default();
                let operation = row["operation"].as_str().unwrap_or_default();
                let label = rule_label(action, target, operation, name.as_deref());
                let active = active && rememberable(action, false).is_ok();
                row["active"] = json!(active);
                row["label"] = json!(label);
                Ok(row)
            })
            .collect()
    }
}

fn rule_label(action: &str, target: &str, operation: &str, name: Option<&str>) -> String {
    let label = match action {
        "skill.delete" => return format!("删除自定义技能 · {target}"),
        "user.avatar" => return "修改你的账号头像".to_owned(),
        "device.exec" => "执行终端命令",
        "device.computer" => "操作电脑",
        "connector.call" => "调用连接器",
        "agent.create" => "创建助手",
        "agent.update" => "更新助手",
        "memory.delete" => "撤回记忆",
        "memory.forget" => "清理记忆",
        "secret.delete" => "删除密钥",
        "cli.start" => "启动 Agent 会话",
        "cli.send" => "给 Agent 会话发消息",
        "cli.interrupt" => "中断 Agent 会话",
        other => other,
    };
    let remote = action.starts_with("cli.") && action != "cli.start";
    let id = if remote {
        target.split(':').next().unwrap_or_default()
    } else {
        target
    };
    [
        label,
        name.unwrap_or(id),
        if remote { "" } else { operation },
    ]
    .into_iter()
    .filter(|s| !s.is_empty())
    .collect::<Vec<_>>()
    .join(" · ")
}

impl PgRead {
    pub async fn state_approval_cards(&mut self, key: &VaultKey) -> Result<Vec<(Value, Option<String>)>> {
        owner(self.context())?;
        let cards =
            sqlx::query_as::<_, (Value, Option<String>, Option<String>, Option<String>)>(include_str!("cards.sql"))
                .fetch_all(self.connection())
                .await
                .map_err(db_error)?;
        cards
            .into_iter()
            .map(|(mut card, hint, name, device_name)| {
                if let Some(raw) = hint
                    && let Some(reason) = review::review_reason(key, &raw)?
                {
                    card["review_reason"] = json!(reason);
                }
                let args: Value = serde_json::from_str(
                    card["arguments_json"].as_str().ok_or(CoreError::Internal)?,
                )
                .map_err(|_| CoreError::Internal)?;
                let snapshot: Value = serde_json::from_str(
                    card["authorization_snapshot_json"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or("{}"),
                )
                .map_err(|_| CoreError::Internal)?;
                let mismatch = snapshot["secretOriginMismatch"] == true;
                let action = card["tool_name"].as_str().ok_or(CoreError::Internal)?;
                let disabled = snapshot["rememberDisabled"] == true
                    || rememberable(action, mismatch).is_err()
                    || args["action"] == "memory.access";
                let label = if let Some(label) = share_label(&args) {
                    label
                } else if mismatch {
                    let scenes = snapshot["secretMismatchScenes"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join("、");
                    format!(
                        "使用密钥「{}」· 目标域名不一致",
                        if scenes.is_empty() { "密钥" } else { &scenes }
                    )
                } else if let Ok(scope) = scope(&args) {
                    rule_label(
                        scope.action,
                        scope.target,
                        &scope.operation,
                        name.as_deref(),
                    )
                } else {
                    rule_label(action, "", "", None)
                };
                card["remember_label"] = json!(label);
                card["remember_disabled"] = json!(disabled);
                Ok((card, device_name))
            })
            .collect()
    }
}

// Until the D27 title projection is installed, use the document reference
// fallback shared by the legacy client for documents with no visible title.
fn share_label(args: &Value) -> Option<String> {
    if args["action"] != "memory.access" {
        return None;
    }
    let raw = args["documentId"]
        .as_str()
        .or_else(|| args["ref"].as_str())
        .unwrap_or_default();
    let id = raw.strip_prefix("memory:").unwrap_or(raw);
    let level = args["accessLevel"]
        .as_str()
        .or_else(|| args["level"].as_str())?;
    let label = match level.trim().to_ascii_uppercase().as_str() {
        "L1" => "L1 公开（对所有人开放）",
        "L2" => "L2 内部（对内部与群聊开放）",
        "L3" => "L3 仅自己（仅对自己开放）",
        _ => return None,
    };
    Some(format!("将《{id}》权限调整为 {label}"))
}
