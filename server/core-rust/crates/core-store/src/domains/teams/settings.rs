use super::*;
use core_wire::public::CliErrorCode;
pub(super) fn invalid(msg: impl Into<String>) -> CoreError {
    CoreError::Cli {
        code: CliErrorCode::Invalid,
        message: msg.into().into(),
    }
}
pub(super) fn conflict(msg: impl Into<String>) -> CoreError {
    CoreError::Cli {
        code: CliErrorCode::Conflict,
        message: msg.into().into(),
    }
}
pub(super) fn owner(ctx: &core_domain::access::WorkspaceContext, bot: bool) -> Result<()> {
    if matches!(ctx.principal(),Principal::User(id) if id=="local-owner") && ctx.session().is_some()
    {
        Ok(())
    } else {
        Err(CoreError::Legacy {
            status: 403,
            message: if bot {
                "此账号没有管理 Agent 关联的权限"
            } else {
                "此账号没有使用 Agent 会话的权限"
            }
            .into(),
            code: None,
        })
    }
}
pub(super) fn installed(cfg: &mut V, facts: &Snapshot) {
    let online = facts.devices.iter().filter(|d| d["online"] == true);
    if online.clone().next().is_some() {
        cfg["installedEngines"] = ENGINES
            .iter()
            .filter(|e| {
                online
                    .clone()
                    .any(|d| strings(&d["engines"], 5).iter().any(|x| x == **e))
            })
            .map(|e| V::from(*e))
            .collect()
    }
}
fn patch(mut cfg: V, input: &V) -> V {
    let a = input.get("settings").unwrap_or(input);
    if matches!(s(a, "dispatchMode"), "auto" | "off" | "prompt") {
        cfg["dispatchMode"] = a["dispatchMode"].clone()
    }
    if matches!(s(a, "workerReuse"), "auto" | "explicit" | "off") {
        cfg["workerReuse"] = a["workerReuse"].clone();
    }
    if let Some(n) = a["maxWorkers"].as_f64() {
        cfg["maxWorkers"] = (n.round().clamp(1., 20.) as i64).into()
    }
    if a["allowNexInAsk"].is_boolean() {
        cfg["allowNexInAsk"] = a["allowNexInAsk"].clone()
    }
    if matches!(s(a, "networkProxy"), "system" | "off") {
        cfg["networkProxy"] = a["networkProxy"].clone()
    }
    if a["script"].is_string() {
        cfg["script"] = s(a, "script")
            .chars()
            .take(16000)
            .collect::<String>()
            .into()
    }
    if let Some(engines) = a["enabledEngines"].as_array() {
        cfg["enabledEngines"] = ENGINES
            .iter()
            .filter(|e| engines.iter().any(|v| v == **e))
            .map(|e| V::from(*e))
            .collect()
    }
    for e in ENGINES {
        let mode = s(&a["defaultPermissions"], e);
        if matches!(mode, "default" | "readonly" | "full" | "auto" | "plan") {
            cfg["defaultPermissions"][e] = mode.into()
        }
    }
    cfg
}
fn target(v: &V, required: bool) -> Result<V> {
    if !v.is_object() {
        return Err(invalid("配置格式无效"));
    }
    if !v["deviceId"].is_null() && !v["deviceId"].is_string() || s(v, "deviceId").len() > 128 {
        return Err(invalid("设备 ID 无效"));
    }
    let device = s(v, "deviceId").trim();
    let e = s(v, "engine");
    if e.is_empty() && required {
        return Err(invalid("请选择 Harness"));
    }
    if !e.is_empty() && !ENGINES.contains(&e) && e != "zcode" {
        return Err(invalid("不支持的 Harness"));
    }
    let model = s(v, "model").trim();
    let effort = s(v, "effort").trim();
    if !v["model"].is_null() && !v["model"].is_string() {
        return Err(invalid("模型名称无效"));
    }
    if !model.is_empty() && !valid_model(model) {
        return Err(invalid("模型名称格式无效"));
    }
    if !v["effort"].is_null() && !v["effort"].is_string() {
        return Err(invalid("思考强度无效"));
    }
    if !effort.is_empty() && !valid_effort(e, effort) {
        return Err(invalid("思考强度不受当前 Harness 支持"));
    }
    Ok(
        json!({"deviceId":(!device.is_empty()).then_some(device),"engine":(!e.is_empty()).then_some(e),"model":model,"effort":effort}),
    )
}
fn empty() -> V {
    json!({"primary":{"deviceId":null,"engine":null,"model":"","effort":""},"fallback":null})
}
fn dispatch_config(raw: &V, old: &V, per_bot: bool) -> Result<V> {
    if !raw.is_object() && !raw.is_null() {
        return Err(invalid("配置格式无效"));
    }
    let mut cfg = if raw.is_null() {
        empty()
    } else if raw.get("team").is_some()
        && [
            "primary", "fallback", "deviceId", "engine", "model", "effort",
        ]
        .iter()
        .all(|k| raw.get(k).is_none())
    {
        if old.is_object() {
            old.clone()
        } else {
            empty()
        }
    } else {
        json!({"primary":target(raw.get("primary").unwrap_or(raw),false)?,"fallback":if raw["fallback"].is_null(){V::Null}else{target(&raw["fallback"],true)?}})
    };
    if let Some(team) = raw.get("team").or(old.get("team")) {
        let team = team
            .as_array()
            .filter(|v| v.len() <= 6)
            .ok_or_else(|| invalid("team 须为数组，最多 6 个角色"))?;
        let mut names = std::collections::BTreeSet::new();
        let mut roles = vec![];
        for member in team {
            if !member.is_object() {
                return Err(invalid("team 角色格式无效"));
            }
            let role = s(member, "role").trim();
            if role.is_empty() || role.chars().count() > 12 || role.chars().any(char::is_control) {
                return Err(invalid("角色名须为 1–12 字的单行文字"));
            }
            if !names.insert(role) {
                return Err(invalid(format!("角色「{role}」重复")));
            }
            if !ENGINES.contains(&s(member, "engine")) {
                return Err(invalid(format!("角色「{role}」不支持该协作引擎")));
            }
            let mut t = target(member, true)?;
            if let Some(o) = t.as_object_mut() {
                o.remove("deviceId");
            }
            t["role"] = role.into();
            roles.push(t);
        }
        if roles.is_empty() {
            if let Some(o) = cfg.as_object_mut() {
                o.remove("team");
            }
        } else {
            cfg["team"] = json!(roles)
        }
    }
    if per_bot
        && !raw.is_null()
        && cfg["primary"]["engine"].is_null()
        && cfg["team"].is_null()
        && raw.get("team").is_none()
    {
        return Err(invalid("请选择 Harness"));
    }
    Ok(cfg)
}
impl<M> PgTx<M> {
    pub(super) async fn team_defaults(&mut self) -> Result<V> {
        Ok(self.team_defaults_snapshot().await?.1)
    }
    async fn team_defaults_snapshot(&mut self) -> Result<(Option<String>, V)> {
        let raw: Option<String> = sqlx::query_scalar(
            "SELECT settings_json FROM app.cli_dispatch_defaults WHERE wid=app.current_wid() AND id=1"
        ).fetch_optional(self.connection()).await.map_err(db_error)?;
        let v: V = raw
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|_| CoreError::Internal)?
            .unwrap_or_default();
        Ok((
            raw,
            if v.is_object() {
                v
            } else {
                json!({"global":empty(),"bots":{}})
            },
        ))
    }
}
impl PgRead {
    pub async fn dispatch_defaults(&mut self) -> Result<V> {
        owner(self.context(), false)?;
        self.team_defaults().await
    }
}
impl PgWrite {
    pub async fn team_configure(&mut self, facts: &Snapshot, team: bool, a: &V) -> Result<V> {
        self.configure(team.then_some(facts), a).await
    }
    pub async fn save_dispatch_defaults(&mut self, a: &V) -> Result<V> {
        self.configure(None, a).await
    }
    async fn configure(&mut self, team: Option<&Snapshot>, a: &V) -> Result<V> {
        owner(self.context(), false)?;
        // Reapply the patch to the winning document on a lost CAS. A missing
        // row has a NULL token, so two first saves cannot overwrite each other.
        for _ in 0..12 {
            if let Some(result) = self.configure_once(team, a).await? {
                return Ok(result);
            }
        }
        Err(CoreError::Busy)
    }
    async fn configure_once(&mut self, team: Option<&Snapshot>, a: &V) -> Result<Option<V>> {
        let now = self.team_time().await?;
        let result = if let Some(facts) = team {
            let (raw, saved) = self.team_settings_snapshot().await?;
            let mut cfg = patch(saved, a);
            installed(&mut cfg, facts);
            if exec!(
                self,
                "INSERT INTO app.cli_team_settings(wid,id,settings_json,updated_at) VALUES(app.current_wid(),1,$1,$2)
                 ON CONFLICT(wid,id) DO UPDATE SET settings_json=excluded.settings_json,updated_at=excluded.updated_at
                 WHERE cli_team_settings.settings_json=$3",
                cfg.to_string(),
                now,
                raw
            ) == 0 {
                return Ok(None);
            }
            json!({"settings":cfg})
        } else {
            let (raw, mut cfg) = self.team_defaults_snapshot().await?;
            if a.get("botId").is_some() {
                let bot = s(a, "botId").trim();
                if bot.is_empty() || bot.len() > 128 {
                    return Err(invalid("助手 ID 无效"));
                }
                let raw = a.get("config").ok_or_else(|| invalid("缺少 config 参数"))?;
                if one!(
                    self,
                    "SELECT to_jsonb(true) FROM app.bots WHERE wid=app.current_wid() AND owner_user_id='local-owner' AND id=$1 AND status='active'",
                    bot
                ) != true
                {
                    return Err(invalid("目标助手不存在"));
                }
                let new = dispatch_config(raw, &cfg["bots"][bot], true)?;
                if new == empty() {
                    if let Some(o) = cfg["bots"].as_object_mut() {
                        o.remove(bot);
                    }
                } else {
                    cfg["bots"][bot] = new
                }
            } else if let Some(raw) = a.get("global") {
                cfg["global"] = dispatch_config(raw, &cfg["global"], false)?
            } else {
                return Err(invalid("请提供 global 或 botId/config"));
            }
            if exec!(
                self,
                "INSERT INTO app.cli_dispatch_defaults(wid,id,settings_json,updated_at) VALUES(app.current_wid(),1,$1,$2)
                 ON CONFLICT(wid,id) DO UPDATE SET settings_json=excluded.settings_json,updated_at=excluded.updated_at
                 WHERE cli_dispatch_defaults.settings_json=$3",
                cfg.to_string(),
                now,
                raw
            ) == 0 {
                return Ok(None);
            }
            cfg
        };
        self.team_changed(now).await?;
        Ok(Some(result))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roster_survives_legacy_target_reset() {
        let cfg = dispatch_config(
            &json!({"team":[{"role":"检查","engine":"pi"}]}),
            &empty(),
            true,
        )
        .unwrap();
        assert_eq!(
            dispatch_config(&V::Null, &cfg, true).unwrap()["team"],
            cfg["team"]
        );
        assert_eq!(
            dispatch_config(&json!({"team":[]}), &cfg, true).unwrap(),
            empty()
        );
        assert_eq!(
            patch(settings(), &json!({"maxWorkers":35}))["maxWorkers"],
            20
        );
    }
}
