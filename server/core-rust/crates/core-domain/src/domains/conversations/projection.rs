//! Public task cards, derived from already sanitized local call records.
use super::*;
fn clip(v: &Value, max: usize) -> Option<String> {
    v.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| prefix(s, max))
}
pub fn ask(call: &Value) -> Option<Value> {
    if call["status"] != "succeeded" {
        return None;
    }
    let args = &call["args"];
    let note = clip(&args["note"], 300);
    match call["tool_name"].as_str()? {
        "ask.choice" => {
            let options = args["fields"]
                .as_array()?
                .iter()
                .filter_map(|opt| {
                    let mut item = json!({"label":clip(&opt["label"],40)?});
                    if let Some(detail) = clip(&opt["detail"], 160) {
                        item["detail"] = json!(detail);
                    }
                    Some(item)
                })
                .take(4)
                .collect::<Vec<_>>();
            if options.len() < 2 {
                return None;
            }
            let mut card = json!({"id":call["id"],"kind":"choice","title":clip(&args["title"],120)?,"options":options});
            if let Some(note) = note {
                card["note"] = json!(note)
            }
            Some(card)
        }
        "ask.connect" => {
            let sources: Vec<_> = args["sources"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| clip(v, 200))
                .take(4)
                .collect();
            Some(
                json!({"id":call["id"],"kind":"connect","tool":clip(&args["tool"],40)?,"note":note?,"sources":sources}),
            )
        }
        _ => None,
    }
}
fn computer(args: &Value) -> String {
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
        other => other,
    };
    let p = &args["parameters"];
    let detail = match op {
        "launch_app" => ["name", "bundle_id", "aumid", "path"]
            .iter()
            .find_map(|k| p[k].as_str())
            .or_else(|| p["urls"][0].as_str())
            .map(String::from),
        "run_steps" => p["steps"]
            .as_array()
            .map(|list| format!("{} 步", list.len())),
        "type_text" | "set_value" => {
            return format!(
                "{label}「{}」",
                clip(&p[if op == "type_text" { "text" } else { "value" }], 28).unwrap_or_default()
            );
        }
        "press_key" => clip(&p["key"], 60),
        "hotkey" | "invoke_menu" => p[if op == "hotkey" { "keys" } else { "path" }]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(if op == "hotkey" { "+" } else { " > " })
            }),
        "get_window_state" if p["query"].is_string() => {
            clip(&p["query"], 60).map(|s| format!("· {s}"))
        }
        _ => clip(&p["element_token"], 60).or_else(|| {
            Some(format!(
                "({}, {})",
                p["x"].as_f64()?.round(),
                p["y"].as_f64()?.round()
            ))
        }),
    };
    prefix(
        &detail.map_or_else(|| label.into(), |d| format!("{label} {d}")),
        60,
    )
}
pub fn step(call: &Value) -> Value {
    let name = call["tool_name"].as_str().unwrap_or_default();
    let a = &call["args"];
    let first = |keys: &[&str], limit| keys.iter().find_map(|key| clip(&a[*key], limit));
    let summary = match name {
        "memory.write" if a["scope"] == "context" => Some("工作笔记".into()),
        "memory.write" | "memory.search" | "memory.reflect" => first(&["title", "query"], 80),
        "memory.core.update" => Some("核心记忆".into()),
        "memory.topic" => Some(prefix(
            &format!("主题{}", a["op"].as_str().unwrap_or_default()),
            40,
        )),
        "device.read" | "device.list" => Some(clip(&a["path"], 120).unwrap_or_else(|| ".".into())),
        "device.exec" => clip(&a["command"], 80),
        "device.computer" => Some(computer(a)),
        "agent.create" => clip(&a["name"], 80),
        _ if name.starts_with("routine.") => first(&["name", "routineId"], 80),
        _ if name.starts_with("skill.") => first(&["title", "skillId"], 120),
        _ => None,
    }
    .unwrap_or_else(|| call["target_id"].as_str().unwrap_or_default().into());
    let mut result = call["result"].clone();
    let screen = matches!(name, "device.phone" | "device.computer")
        && result["images"].as_array().is_some_and(|items| {
            items
                .iter()
                .any(|v| v["mimeType"].is_string() && v["data"].is_string())
        });
    if let Some(o) = result.as_object_mut() {
        o.remove("images");
        if o.get("command")
            .and_then(|c| c.get("sealedLinuxInstallation"))
            .is_some_and(Value::is_string)
        {
            o.insert("command".into(), json!("[一次性安装命令已隐藏]"));
        }
    }
    let preview = if call["status"] == "failed" {
        "操作未能完成，请稍后再试。".into()
    } else if result.is_null() || name == "device.phone" {
        String::new()
    } else {
        prefix(
            &serde_json::to_string_pretty(&result).unwrap_or_default(),
            1600,
        )
    };
    let mut view = json!({"id":call["id"],"tool_name":name,"status":call["status"],"summary":summary,"preview":preview,"created_at":call["created_at"]});
    if screen {
        view["screen"] = json!(true)
    }
    view
}

#[test]
fn never_render_images_or_errors_as_text() {
    let mut record = json!({"tool_name":"device.computer","status":"succeeded","args":{"operation":"click","parameters":{"x":3,"y":5}},"result":{"images":[{"mimeType":"image/png","data":"raw-screen"}]}});
    let view = step(&record);
    assert_eq!(view["summary"], "点击 (3, 5)");
    assert_eq!(view["screen"], true);
    assert!(!view.to_string().contains("raw-screen"));
    record["status"] = json!("failed");
    record["result"] = json!("private error");
    assert!(!step(&record).to_string().contains("private error"));
}
