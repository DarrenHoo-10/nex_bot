//! Owner-only preview metadata. Frame bytes never enter the database.
use super::*;
use crate::postgres::PgRead;
use core_domain::{
    access::Principal,
    domains::{sync_push::session, vault::VaultKey},
};

fn empty(ended: Option<&'static str>) -> Preview {
    Preview {
        device: None,
        name: None,
        platform: None,
        steps: vec![],
        calls: vec![],
        ended,
    }
}
impl PgRead {
    pub async fn computer_preview(&mut self, task: &str, key: &VaultKey) -> Result<Preview> {
        if !matches!(self.context().principal(),Principal::User(u) if u=="local-owner") {
            return Err(CoreError::Forbidden);
        }
        let sid = session(self.context())?.to_owned();
        if self.is_finance_session(&sid).await? {
            return Err(CoreError::Forbidden);
        }
        let wid = self.context().wid();
        let (status,ended,bot):(String,bool,String)=sqlx::query_as("SELECT t.status,t.ended_at IS NOT NULL,t.bot_id
            FROM app.tasks t JOIN app.bots b ON (b.wid,b.id,b.workspace_id,b.owner_user_id)=(t.wid,t.bot_id,t.workspace_id,t.owner_user_id)
            WHERE t.wid=$1 AND t.id=$2 AND t.workspace_id='personal' AND t.owner_user_id='local-owner' AND b.status='active'
              AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=t.wid AND f.task_id=t.id)")
            .bind(wid).bind(task).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)?;
        match status.as_str() {
            "cancelling" | "cancelled" => return Ok(empty(Some("cancelled"))),
            "failed" => return Ok(empty(Some("failed"))),
            "succeeded" => return Ok(empty(Some("finished"))),
            _ if ended => return Ok(empty(Some("finished"))),
            "running" | "awaiting_approval" => (),
            _ => return Ok(empty(None)),
        }
        // Choose the latest target before checking whether it is still bound.
        // Never fall back to an earlier machine after removal.
        let target: Option<(String,Option<String>,Option<String>)>=sqlx::query_as("SELECT t.target_id,d.name,d.platform
            FROM app.tool_calls t LEFT JOIN app.devices d ON (d.wid,d.id,d.workspace_id,d.owner_user_id)=(t.wid,t.target_id,t.workspace_id,t.owner_user_id) AND d.status='bound'
            WHERE t.wid=$1 AND t.task_id=$2 AND t.bot_id=$3 AND t.workspace_id='personal' AND t.owner_user_id='local-owner'
              AND t.tool_name='device.computer' AND t.target_kind='device' AND t.status<>'rejected' AND t.retention_stage=0
            ORDER BY t.created_at DESC,t.legacy_seq DESC LIMIT 1")
            .bind(wid).bind(task).bind(&bot).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some((device, name, platform)) = target else {
            return Ok(empty(None));
        };
        let Some(platform) =
            platform.filter(|p| matches!(p.as_str(), "linux" | "macos" | "windows"))
        else {
            return Ok(empty(Some("device_offline")));
        };
        let calls=sqlx::query_scalar::<_,String>("SELECT t.id FROM app.tool_calls t
            JOIN app.device_calls d ON (d.wid,d.id,d.bot_id,d.workspace_id,d.owner_user_id,d.device_id)=(t.wid,t.id,t.bot_id,t.workspace_id,t.owner_user_id,t.target_id)
            WHERE t.wid=$1 AND t.task_id=$2 AND t.bot_id=$3 AND t.workspace_id='personal' AND t.owner_user_id='local-owner'
              AND t.tool_name='device.computer' AND t.target_kind='device' AND t.target_id=$4 AND t.retention_stage=0
              AND t.status IN ('executing','succeeded','failed','unknown','cancelled') AND d.delivery_count>0 AND d.status<>'queued'
            ORDER BY t.created_at DESC,t.legacy_seq DESC LIMIT 32")
            .bind(wid).bind(task).bind(&bot).bind(&device).fetch_all(self.connection()).await.map_err(db_error)?;
        let recent=sqlx::query_as::<_,(String,String,String,i64,Option<Value>)>("SELECT id,status,arguments_json,created_at,
            CASE WHEN status='succeeded' AND result_json IS JSON OBJECT THEN result_json::jsonb#>'{structured,pointer}' END
            FROM app.tool_calls WHERE wid=$1 AND task_id=$2 AND bot_id=$3 AND workspace_id='personal' AND owner_user_id='local-owner'
              AND tool_name='device.computer' AND target_kind='device' AND retention_stage=0
              AND status IN ('executing','succeeded','failed','unknown','cancelled','rejected')
            ORDER BY created_at DESC,legacy_seq DESC LIMIT 5")
            .bind(wid).bind(task).bind(&bot).fetch_all(self.connection()).await.map_err(db_error)?;
        let masks = self.vault_masks(key).await?;
        let mut steps = Vec::new();
        for (id, status, args, at, pointer) in recent.into_iter().rev() {
            let phase = match status.as_str() {
                "executing" => "running",
                "succeeded" => "done",
                "unknown" => "unknown",
                _ => "failed",
            };
            let args: Value = serde_json::from_str(&args).unwrap_or(Value::Null);
            let summary = summary(&masks.mask_deep(&args).0);
            let mut step = json!({"type":"step","callId":id,"text":summary,"status":phase,"at":at});
            if let Some(p) = pointer
                && calls.contains(&id)
                && ["x", "y"]
                    .iter()
                    .all(|k| p[k].as_f64().is_some_and(|n| (0.0..=1.0).contains(&n)))
            {
                step["pointer"] = json!({"x":p["x"],"y":p["y"]});
            }
            steps.push(step)
        }
        Ok(Preview {
            device: Some(device),
            name: name.filter(|s| !s.is_empty()),
            platform: Some(platform),
            calls,
            steps,
            ended: None,
        })
    }
}

fn summary(args: &Value) -> String {
    let op = args["operation"].as_str().unwrap_or_default();
    let label = match op {
        "tools" => "查询界面能力",
        "check_permissions" => "检查系统权限",
        "list_apps" => "列出应用",
        "list_windows" => "列出窗口",
        "launch_app" => "启动应用",
        "get_window_state" => "观察窗口",
        "get_desktop_state" => "观察桌面",
        "get_screen_size" => "读取屏幕尺寸",
        "get_cursor_position" => "读取鼠标位置",
        "zoom" => "放大观察区域",
        "verify_state" => "验证界面状态",
        "bring_to_front" => "恢复窗口",
        "set_window_frame" => "调整窗口位置",
        "click" => "点击",
        "double_click" => "双击",
        "right_click" => "右键点击",
        "move_cursor" => "移动鼠标",
        "type_text" => "输入文本",
        "set_value" => "设置控件值",
        "press_key" => "按键",
        "hotkey" => "快捷键",
        "scroll" => "滚动",
        "drag" => "拖拽",
        "invoke_menu" => "调用菜单",
        "clipboard_read" => "读取剪贴板",
        "clipboard_write" => "写入剪贴板",
        "run_steps" => "批量操作",
        _ => op,
    };
    let p = &args["parameters"];
    let text = |key: &str| p[key].as_str().unwrap_or_default().trim();
    let list = |key: &str, sep: &str| {
        p[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(sep)
    };
    let suffix = match op {
        "launch_app" => ["name", "bundle_id", "aumid", "path"]
            .into_iter()
            .map(text)
            .find(|s| !s.is_empty())
            .or_else(|| p["urls"][0].as_str())
            .unwrap_or_default()
            .to_owned(),
        "run_steps" if p["steps"].is_array() => {
            format!("{} 步", p["steps"].as_array().map_or(0, Vec::len))
        }
        "type_text" if !text("text").is_empty() => format!("「{}」", limited(text("text"), 28)),
        "set_value" if p["value"].is_string() => format!(
            "「{}」",
            limited(p["value"].as_str().unwrap_or_default(), 28)
        ),
        "hotkey" => list("keys", "+"),
        "press_key" => text("key").to_owned(),
        "invoke_menu" => list("path", " > "),
        "get_window_state" if !text("query").is_empty() => format!("· {}", text("query")),
        _ if !text("element_token").is_empty() => text("element_token").to_owned(),
        _ if let (Some(x), Some(y)) = (p["x"].as_f64(), p["y"].as_f64()) => {
            format!("({}, {})", (x + 0.5).floor(), (y + 0.5).floor())
        }
        _ => String::new(),
    };
    limited(format!("{label} {suffix}").trim_end(), 60)
}
