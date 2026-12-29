//! Pure protocol validation, observation matching, secret-safe media masking,
//! and image-reference projection for `device.computer` (aligned with
//! `server/personal-os/{policy,computer,runtime}.ts`).
use super::{bad, device_read, device_secret_refs};
use crate::{CoreError, Result, domains::runtime::media as tool_media, domains::vault::Masks};
use core_wire::runner::v1::Media;
use serde_json::{Map, Value};
use url::Url;

pub const OBSERVATION_TTL_MS: i64 = 120_000;
pub const MAX_PARAMETERS_BYTES: usize = 32_000;
pub const MAX_COMPUTER_IMAGES: usize = tool_media::MAX_COMPUTER_IMAGES;
pub const MAX_MEDIA_BYTES: usize = tool_media::MAX_MEDIA_BYTES;
const MAX_RUN_STEPS: usize = 32;
const MAX_INSPECT_DEPTH: usize = 12;

pub const COMPUTER_READS: &[&str] = &[
    "tools",
    "check_permissions",
    "list_apps",
    "list_windows",
    "get_window_state",
    "get_desktop_state",
    "get_screen_size",
    "get_cursor_position",
    "zoom",
    "verify_state",
    "clipboard_read",
];

pub const COMPUTER_WRITES: &[&str] = &[
    "launch_app",
    "bring_to_front",
    "set_window_frame",
    "click",
    "double_click",
    "right_click",
    "move_cursor",
    "type_text",
    "set_value",
    "press_key",
    "hotkey",
    "scroll",
    "drag",
    "invoke_menu",
    "clipboard_write",
    "run_steps",
];

const RUN_STEPS_ALLOWED_TOOLS: &[&str] = &[
    "click",
    "double_click",
    "right_click",
    "set_value",
    "type_text",
    "press_key",
    "hotkey",
    "scroll",
    "drag",
    "move_cursor",
];

const FORBIDDEN_KEYS: &[&str] = &[
    "session",
    "session_id",
    "socket",
    "url",
    "profile",
    "screenshot_out_file",
];

const WINDOW_ONLY_OPERATIONS: &[&str] = &[
    "get_window_state",
    "verify_state",
    "zoom",
    "bring_to_front",
    "set_window_frame",
    "invoke_menu",
    "set_value",
    "double_click",
    "right_click",
];

const DUAL_SCOPE_WRITES: &[&str] = &[
    "click",
    "type_text",
    "press_key",
    "hotkey",
    "scroll",
    "drag",
    "move_cursor",
];

const RUN_STEPS_OUTER_TARGET_KEYS: &[&str] = &[
    "pid",
    "window_id",
    "target",
    "element_token",
    "delivery_mode",
    "scope",
    "screenshot_id",
];

const RUN_STEPS_CHECK_OUTER_TARGET_KEYS: &[&str] = &["pid", "window_id", "target", "element_token"];

const PROTECTED_BUNDLE_IDS: &[&str] = &[
    "cn.nexorai.nexbot.mac",
    "cn.nexorai.nexbot",
    "com.nexbot.client",
    "com.openmausbot.app",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TargetRef {
    Window { pid: i64, window_id: i64 },
    Snapshot { snapshot_id: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ObservationNeed {
    None,
    Desktop,
    WindowListOrState(Vec<TargetRef>),
    WindowState(Vec<TargetRef>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComputerPlan {
    pub operation: String,
    pub read_only: bool,
    pub observation: ObservationNeed,
}

pub fn is_computer_operation(op: &str) -> bool {
    COMPUTER_READS.contains(&op) || COMPUTER_WRITES.contains(&op)
}

pub fn is_computer_read(op: &str) -> bool {
    device_read("device.computer", Some(op))
}

fn positive_int(value: &Value) -> Option<i64> {
    value.as_i64().filter(|&n| n > 0)
}

fn optional_positive_int(map: &Map<String, Value>, key: &str) -> Result<Option<i64>> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => positive_int(v)
            .map(Some)
            .ok_or_else(|| bad("电脑操作目标 pid 或 window_id 须为正整数")),
    }
}

fn check_forbidden_keys(value: &Value, depth: usize) -> Result<()> {
    if depth > MAX_INSPECT_DEPTH {
        return Err(bad("电脑操作参数嵌套过深"));
    }
    match value {
        Value::Array(items) => {
            for item in items {
                check_forbidden_keys(item, depth + 1)?;
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                if FORBIDDEN_KEYS.contains(&k.as_str()) {
                    return Err(bad("不允许指定外部 computer use 会话、连接或文件输出"));
                }
                check_forbidden_keys(v, depth + 1)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn has_desktop_scope(value: &Value, depth: usize) -> bool {
    if depth > MAX_INSPECT_DEPTH {
        return false;
    }
    match value {
        Value::Array(items) => items.iter().any(|item| has_desktop_scope(item, depth + 1)),
        Value::Object(map) => {
            if map.get("scope").and_then(Value::as_str) == Some("desktop") {
                return true;
            }
            if map
                .get("target")
                .and_then(Value::as_object)
                .and_then(|t| t.get("kind"))
                .and_then(Value::as_str)
                == Some("desktop")
            {
                return true;
            }
            map.values().any(|v| has_desktop_scope(v, depth + 1))
        }
        _ => false,
    }
}

fn normalize_exe_path(raw: &str) -> String {
    raw.trim()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase()
}

fn is_protected_bundle_id(raw: &str) -> bool {
    let lowered = raw.trim().to_ascii_lowercase();
    if lowered.is_empty() {
        return false;
    }
    PROTECTED_BUNDLE_IDS.contains(&lowered.as_str())
        || lowered.starts_with("cn.nexorai.nexbot.")
        || lowered.starts_with("com.nexbot.client.")
}

fn is_protected_executable(raw: &str) -> bool {
    let normalized = normalize_exe_path(raw);
    if normalized.is_empty() {
        return false;
    }
    if normalized.contains("/nexbot.app/")
        || normalized.ends_with("/nexbot.app")
        || normalized == "nexbot.app"
    {
        return true;
    }
    let basename = normalized.rsplit('/').next().unwrap_or(&normalized);
    matches!(
        basename,
        "nexbot"
            | "nexbot.exe"
            | "nexbot client"
            | "nexbot client.exe"
            | "openmausbot"
            | "openmausbot.exe"
            | "nexbot-win-helper.exe"
            | "nexbot-mac-helper"
    )
}

fn is_protected_app_name(raw: &str) -> bool {
    let lowered = raw.trim().to_ascii_lowercase();
    let base = lowered
        .strip_suffix(".app")
        .or_else(|| lowered.strip_suffix(".exe"))
        .unwrap_or(&lowered);
    matches!(
        base,
        "nexbot" | "nexbot client" | "openmausbot" | "nexbot-win-helper" | "nexbot-mac-helper"
    )
}

fn is_protected_launch_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    if let Ok(url) = Url::parse(trimmed) {
        let scheme = url.scheme().to_ascii_lowercase();
        if matches!(scheme.as_str(), "nexbot" | "openmausbot") {
            return true;
        }
        if scheme == "file" {
            let decoded = percent_encoding::percent_decode_str(url.path()).decode_utf8_lossy();
            if is_protected_executable(&decoded) {
                return true;
            }
        }
        return false;
    }
    is_protected_executable(trimmed)
}

fn validate_launch_app(params: &Map<String, Value>) -> Result<()> {
    let has_spec = ["name", "bundle_id", "aumid", "path", "launch_path"]
        .iter()
        .any(|k| {
            params
                .get(*k)
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
        })
        || params
            .get("urls")
            .and_then(Value::as_array)
            .is_some_and(|urls| !urls.is_empty());
    if !has_spec {
        return Err(bad(
            "launch_app 需要指定 name、bundle_id、aumid、path、launch_path 或 urls",
        ));
    }
    for key in ["bundle_id", "aumid"] {
        if let Some(val) = params.get(key).and_then(Value::as_str)
            && is_protected_bundle_id(val)
        {
            return Err(bad("不能启动或操控 NexBot 自身应用"));
        }
    }
    if let Some(name) = params.get("name").and_then(Value::as_str)
        && (is_protected_app_name(name) || is_protected_executable(name))
    {
        return Err(bad("不能启动或操控 NexBot 自身应用"));
    }
    for key in ["path", "launch_path"] {
        if let Some(p) = params.get(key).and_then(Value::as_str)
            && is_protected_executable(p)
        {
            return Err(bad("不能启动或操控 NexBot 自身应用"));
        }
    }
    if let Some(urls) = params.get("urls").and_then(Value::as_array) {
        for item in urls {
            let Some(u) = item.as_str() else {
                return Err(bad("launch_app 的 urls 须为字符串数组"));
            };
            if is_protected_launch_url(u) {
                return Err(bad("不能启动或操控 NexBot 自身应用"));
            }
        }
    }
    Ok(())
}

fn parse_element_token_snapshot(raw: &Value) -> Result<Option<String>> {
    match raw {
        Value::Null => Ok(None),
        Value::String(token) => {
            let trimmed = token.trim();
            let Some((snapshot, elem)) = trimmed.split_once(':') else {
                return Err(bad("element_token 格式无效，须为 <snapshot_id>:<element>"));
            };
            if snapshot.trim().is_empty()
                || elem.trim().is_empty()
                || snapshot.len() > 128
                || snapshot.chars().any(char::is_control)
            {
                return Err(bad("element_token 格式无效，须为 <snapshot_id>:<element>"));
            }
            Ok(Some(snapshot.trim().to_owned()))
        }
        _ => Err(bad("element_token 格式无效，须为字符串")),
    }
}

struct ExtractedTarget<'a> {
    target_obj: Option<&'a Map<String, Value>>,
    target_kind: Option<&'a str>,
    pid: Option<i64>,
    window_id: Option<i64>,
}

fn extract_window_target_ids(params: &Map<String, Value>) -> Result<ExtractedTarget<'_>> {
    let target_obj = match params.get("target") {
        None | Some(Value::Null) => None,
        Some(Value::Object(obj)) => Some(obj),
        Some(_) => return Err(bad("目标格式无效，target 必须是对象")),
    };
    let target_kind = target_obj
        .and_then(|t| t.get("kind"))
        .and_then(Value::as_str);
    let target_pid = target_obj
        .map(|t| optional_positive_int(t, "pid"))
        .transpose()?
        .flatten();
    let top_pid = optional_positive_int(params, "pid")?;
    if let (Some(a), Some(b)) = (target_pid, top_pid)
        && a != b
    {
        return Err(bad("目标冲突：target.pid 与顶层 pid 不一致"));
    }
    let target_wid = target_obj
        .map(|t| optional_positive_int(t, "window_id"))
        .transpose()?
        .flatten();
    let top_wid = optional_positive_int(params, "window_id")?;
    if let (Some(a), Some(b)) = (target_wid, top_wid)
        && a != b
    {
        return Err(bad("目标冲突：target.window_id 与顶层 window_id 不一致"));
    }
    Ok(ExtractedTarget {
        target_obj,
        target_kind,
        pid: target_pid.or(top_pid),
        window_id: target_wid.or(top_wid),
    })
}

fn check_exact_secret_template(raw: &str) -> bool {
    let Some(inner) = raw
        .strip_prefix("{{secret:")
        .and_then(|s| s.strip_suffix("}}"))
    else {
        return false;
    };
    let Some((id, field)) = inner.split_once('.') else {
        return false;
    };
    crate::domains::vault::item_id(id).is_ok()
        && !field.is_empty()
        && field.len() <= 32
        && field.as_bytes()[0].is_ascii_lowercase()
        && field
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn validate_secret_boundaries(
    args: &Value,
    operation: &str,
    params: &Map<String, Value>,
) -> Result<()> {
    let has_template = args.to_string().contains("{{secret:");
    let refs = device_secret_refs(args);
    if !has_template && refs.is_empty() {
        return Ok(());
    }
    if !matches!(operation, "type_text" | "set_value") {
        return Err(bad("该电脑操作不支持密钥引用"));
    }
    let mut allowed_key = None;
    for key in ["text", "value"] {
        if key == "value" && operation != "set_value" {
            continue;
        }
        if let Some(raw) = params.get(key).and_then(Value::as_str)
            && (raw.contains("{{secret:")
                || !device_secret_refs(&Value::String(raw.to_owned())).is_empty())
        {
            if !check_exact_secret_template(raw) {
                return Err(bad(
                    "device.computer 中该参数必须是完整的 {{secret:sec_x.field}} 模板",
                ));
            }
            if allowed_key.replace(key).is_some() {
                return Err(bad("该电脑操作仅支持单个密钥引用字段"));
            }
        }
    }
    let Some(target_key) = allowed_key else {
        return Err(bad("该参数不支持密钥引用"));
    };
    let mut stripped = args.clone();
    if let Some(p) = stripped
        .get_mut("parameters")
        .and_then(Value::as_object_mut)
    {
        p.remove(target_key);
    }
    if stripped.to_string().contains("{{secret:") || !device_secret_refs(&stripped).is_empty() {
        return Err(bad("该参数不支持密钥引用"));
    }
    Ok(())
}

fn push_unique(targets: &mut Vec<TargetRef>, item: TargetRef) {
    if !targets.contains(&item) {
        targets.push(item);
    }
}

fn resolve_step_target(
    map: &Map<String, Value>,
    fallback: Option<&TargetRef>,
    targets: &mut Vec<TargetRef>,
) -> Result<()> {
    let extracted = extract_window_target_ids(map)?;
    if extracted.target_obj.is_some() && extracted.target_kind != Some("window") {
        return Err(bad("run_steps 仅支持窗口目标，不能使用全局桌面输入"));
    }
    let token = map
        .get("element_token")
        .map(parse_element_token_snapshot)
        .transpose()?
        .flatten();
    if let Some(snapshot_id) = token {
        push_unique(targets, TargetRef::Snapshot { snapshot_id });
        if let (Some(pid), Some(window_id)) = (extracted.pid, extracted.window_id) {
            push_unique(targets, TargetRef::Window { pid, window_id });
        } else if extracted.pid.is_some() ^ extracted.window_id.is_some() {
            return Err(bad("run_steps 步骤目标不完整，须同时提供 pid 和 window_id"));
        }
        return Ok(());
    }
    match (extracted.pid, extracted.window_id) {
        (Some(pid), Some(window_id)) => {
            push_unique(targets, TargetRef::Window { pid, window_id });
            Ok(())
        }
        (None, None) => {
            if let Some(fb) = fallback {
                push_unique(targets, fb.clone());
                Ok(())
            } else {
                Err(bad(
                    "run_steps 步骤必须指定有效的窗口 pid/window_id 或 element_token",
                ))
            }
        }
        _ => Err(bad("run_steps 步骤目标不完整，须同时提供 pid 和 window_id")),
    }
}

fn validate_run_steps(params: &Map<String, Value>) -> Result<Vec<TargetRef>> {
    if has_desktop_scope(&Value::Object(params.clone()), 0) {
        return Err(bad("run_steps 仅支持窗口目标，不能使用全局桌面输入"));
    }
    let steps = params
        .get("steps")
        .and_then(Value::as_array)
        .filter(|s| !s.is_empty() && s.len() <= MAX_RUN_STEPS)
        .ok_or_else(|| bad("run_steps 的 steps 须为 1 到 32 步的非空数组"))?;

    let batch = extract_window_target_ids(params)?;
    if batch.target_obj.is_some() && batch.target_kind != Some("window") {
        return Err(bad("run_steps 仅支持窗口目标，不能使用全局桌面输入"));
    }
    if batch.pid.is_some() ^ batch.window_id.is_some() {
        return Err(bad("run_steps 顶层目标不完整，须同时提供 pid 和 window_id"));
    }
    let batch_target = batch
        .pid
        .zip(batch.window_id)
        .map(|(pid, window_id)| TargetRef::Window { pid, window_id });

    let mut targets = Vec::new();
    for raw_step in steps {
        let Some(step) = raw_step.as_object() else {
            return Err(bad("run_steps 每一步必须是对象"));
        };
        let shortcuts: Vec<&str> = step
            .keys()
            .map(String::as_str)
            .filter(|k| RUN_STEPS_ALLOWED_TOOLS.contains(k) || *k == "wait_for" || *k == "expect")
            .collect();
        if let Some(tool_val) = step.get("tool").filter(|v| !v.is_null()) {
            let Some(tool_name) = tool_val.as_str() else {
                return Err(bad("run_steps 的 tool 须为字符串"));
            };
            if !RUN_STEPS_ALLOWED_TOOLS.contains(&tool_name) {
                return Err(bad("run_steps 不支持该子操作"));
            }
            if !shortcuts.is_empty() {
                return Err(bad("run_steps 步骤不能同时指定 tool 与其他操作字段"));
            }
            let Some(args_obj) = step.get("args").and_then(Value::as_object) else {
                return Err(bad("run_steps 的 tool 步骤必须提供对象类型的 args"));
            };
            for outer_key in step.keys() {
                if outer_key != "tool"
                    && outer_key != "args"
                    && !RUN_STEPS_OUTER_TARGET_KEYS.contains(&outer_key.as_str())
                {
                    return Err(bad("run_steps 步骤包含不支持的外层动作参数"));
                }
            }
            let mut merged = args_obj.clone();
            for &k in RUN_STEPS_OUTER_TARGET_KEYS {
                if let Some(outer_val) = step.get(k).filter(|v| !v.is_null()) {
                    if let Some(inner_val) = merged.get(k).filter(|v| !v.is_null())
                        && inner_val != outer_val
                    {
                        return Err(bad("run_steps 步骤外层目标与 args 参数冲突"));
                    }
                    merged.insert(k.to_owned(), outer_val.clone());
                }
            }
            resolve_step_target(&merged, batch_target.as_ref(), &mut targets)?;
            continue;
        }
        if shortcuts.len() != 1 {
            return Err(bad("run_steps 步骤必须唯一指定 tool、wait_for 或 expect"));
        }
        let key = shortcuts[0];
        if key == "wait_for" || key == "expect" {
            for outer_key in step.keys() {
                if outer_key != key
                    && !RUN_STEPS_CHECK_OUTER_TARGET_KEYS.contains(&outer_key.as_str())
                {
                    return Err(bad("run_steps 检查步骤包含不支持的外层字段"));
                }
            }
            if key == "wait_for" {
                if !step.get("wait_for").is_some_and(Value::is_object) {
                    return Err(bad("run_steps 的 wait_for 必须是对象"));
                }
            } else {
                let valid = match step.get("expect") {
                    Some(Value::Object(_)) => true,
                    Some(Value::Array(arr)) => !arr.is_empty() && arr.iter().all(Value::is_object),
                    _ => false,
                };
                if !valid {
                    return Err(bad("run_steps 的 expect 必须是对象或非空对象数组"));
                }
            }
            let outer = extract_window_target_ids(step)?;
            if outer.target_obj.is_some() && outer.target_kind != Some("window") {
                return Err(bad("请选定一个窗口，不能使用全局桌面检查"));
            }
            if outer.pid.is_some() ^ outer.window_id.is_some() {
                return Err(bad(
                    "run_steps 的检查步骤目标不完整，须同时提供 pid 和 window_id",
                ));
            }
            if let Some(snapshot_id) = step
                .get("element_token")
                .map(parse_element_token_snapshot)
                .transpose()?
                .flatten()
            {
                push_unique(&mut targets, TargetRef::Snapshot { snapshot_id });
            }
            if let (Some(pid), Some(window_id)) = (outer.pid, outer.window_id) {
                push_unique(&mut targets, TargetRef::Window { pid, window_id });
            } else if let Some(fb) = &batch_target {
                push_unique(&mut targets, fb.clone());
            }
            continue;
        }
        let Some(nested) = step.get(key).and_then(Value::as_object) else {
            return Err(bad("run_steps 子操作参数必须是对象"));
        };
        for outer_key in step.keys() {
            if outer_key != key && !RUN_STEPS_OUTER_TARGET_KEYS.contains(&outer_key.as_str()) {
                return Err(bad("run_steps 步骤包含不支持的外层动作参数"));
            }
        }
        let mut merged = nested.clone();
        for &k in RUN_STEPS_OUTER_TARGET_KEYS {
            if let Some(outer_val) = step.get(k).filter(|v| !v.is_null()) {
                if let Some(inner_val) = merged.get(k).filter(|v| !v.is_null())
                    && inner_val != outer_val
                {
                    return Err(bad("run_steps 步骤外层目标与子操作参数冲突"));
                }
                merged.insert(k.to_owned(), outer_val.clone());
            }
        }
        resolve_step_target(&merged, batch_target.as_ref(), &mut targets)?;
    }

    if let Some(obs) = params.get("observe").filter(|v| !v.is_null()) {
        let Some(obs_obj) = obs.as_object() else {
            return Err(bad("run_steps 的 observe 必须是对象"));
        };
        let obs_ids = extract_window_target_ids(obs_obj)?;
        if obs_ids.target_obj.is_some() && obs_ids.target_kind != Some("window") {
            return Err(bad("run_steps 的 observe 仅支持窗口目标"));
        }
        if obs_ids.pid.is_some() ^ obs_ids.window_id.is_some() {
            return Err(bad(
                "run_steps 的 observe 目标不完整，须同时提供 pid 和 window_id",
            ));
        }
    }

    if targets.is_empty() {
        return Err(bad("run_steps 必须至少指定一个有效的窗口目标"));
    }
    Ok(targets)
}

/// Validates `device.computer` arguments and classifies required observation
/// preconditions before approval or DCP dispatch.
pub fn validate_computer_args(args: &Value) -> Result<ComputerPlan> {
    if args.get("action").and_then(Value::as_str) != Some("device.computer") {
        return Err(CoreError::Forbidden);
    }
    let operation = args
        .get("operation")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.encode_utf16().count() <= 80)
        .ok_or_else(|| bad("不支持的 computer use 操作"))?;
    if !is_computer_operation(operation) {
        return Err(bad("不支持的 computer use 操作"));
    }
    let empty = Map::new();
    let params = match args.get("parameters") {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(obj)) => {
            if serde_json::to_string(obj)
                .map_err(|_| bad("电脑操作参数无效"))?
                .len()
                > MAX_PARAMETERS_BYTES
            {
                return Err(bad("电脑操作参数无效"));
            }
            obj
        }
        Some(_) => return Err(bad("电脑操作参数无效")),
    };
    check_forbidden_keys(&Value::Object(params.clone()), 0)?;
    validate_secret_boundaries(args, operation, params)?;

    let read_only = is_computer_read(operation);
    if operation == "launch_app" {
        validate_launch_app(params)?;
        return Ok(ComputerPlan {
            operation: operation.to_owned(),
            read_only: false,
            observation: ObservationNeed::None,
        });
    }
    if operation == "clipboard_write" {
        let has_clip = ["text", "image_path", "file_path"].iter().any(|k| {
            params
                .get(*k)
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
        });
        if !has_clip {
            return Err(bad(
                "clipboard_write 需要指定 text、image_path 或 file_path",
            ));
        }
        return Ok(ComputerPlan {
            operation: operation.to_owned(),
            read_only: false,
            observation: ObservationNeed::None,
        });
    }
    if operation == "run_steps" {
        let targets = validate_run_steps(params)?;
        return Ok(ComputerPlan {
            operation: operation.to_owned(),
            read_only: false,
            observation: ObservationNeed::WindowState(targets),
        });
    }
    if read_only {
        if WINDOW_ONLY_OPERATIONS.contains(&operation) {
            let extracted = extract_window_target_ids(params)?;
            let is_desktop = params.get("scope").and_then(Value::as_str) == Some("desktop")
                || extracted.target_kind == Some("desktop");
            if is_desktop
                || (extracted.target_obj.is_some() && extracted.target_kind != Some("window"))
            {
                return Err(bad("请选定一个窗口，不能使用全局桌面输入"));
            }
            if let Some(tok) = params.get("element_token") {
                parse_element_token_snapshot(tok)?;
            }
        }
        return Ok(ComputerPlan {
            operation: operation.to_owned(),
            read_only: true,
            observation: ObservationNeed::None,
        });
    }

    // Remaining single-step GUI writes (window-only or dual-scope).
    let extracted = extract_window_target_ids(params)?;
    let is_desktop = params.get("scope").and_then(Value::as_str) == Some("desktop")
        || extracted.target_kind == Some("desktop");
    let token = params
        .get("element_token")
        .map(parse_element_token_snapshot)
        .transpose()?
        .flatten();

    if WINDOW_ONLY_OPERATIONS.contains(&operation) {
        if is_desktop || (extracted.target_obj.is_some() && extracted.target_kind != Some("window"))
        {
            return Err(bad("请选定一个窗口，不能使用全局桌面输入"));
        }
    } else if DUAL_SCOPE_WRITES.contains(&operation) && is_desktop {
        if extracted.target_obj.is_some() && extracted.target_kind != Some("desktop") {
            return Err(bad("桌面目标格式无效，target.kind 须为 desktop"));
        }
        if extracted.pid.is_some() || extracted.window_id.is_some() {
            return Err(bad("目标冲突：桌面目标不能同时指定窗口 pid 或 window_id"));
        }
        if token.is_some() {
            return Err(bad("目标冲突：桌面目标不能同时指定 element_token"));
        }
        return Ok(ComputerPlan {
            operation: operation.to_owned(),
            read_only: false,
            observation: ObservationNeed::Desktop,
        });
    } else if extracted.target_obj.is_some() && extracted.target_kind != Some("window") {
        return Err(bad("目标格式无效，target.kind 须为 window 或 desktop"));
    }

    let mut targets = Vec::new();
    if let Some(snapshot_id) = token {
        push_unique(&mut targets, TargetRef::Snapshot { snapshot_id });
        if let (Some(pid), Some(window_id)) = (extracted.pid, extracted.window_id) {
            push_unique(&mut targets, TargetRef::Window { pid, window_id });
        } else if extracted.pid.is_some() ^ extracted.window_id.is_some() {
            return Err(bad(
                "必须传入观察到的 pid 和 window_id（或先调用 get_desktop_state 后使用桌面坐标）",
            ));
        }
    } else if let (Some(pid), Some(window_id)) = (extracted.pid, extracted.window_id) {
        push_unique(&mut targets, TargetRef::Window { pid, window_id });
    } else {
        return Err(bad(
            "必须传入观察到的 pid 和 window_id（或先调用 get_desktop_state 后使用桌面坐标）",
        ));
    }

    let observation = if matches!(operation, "bring_to_front" | "set_window_frame") {
        ObservationNeed::WindowListOrState(targets)
    } else {
        ObservationNeed::WindowState(targets)
    };
    Ok(ComputerPlan {
        operation: operation.to_owned(),
        read_only: false,
        observation,
    })
}

fn result_failed(result: &Value) -> bool {
    let Some(obj) = result.as_object() else {
        return true;
    };
    obj.get("isError") == Some(&Value::Bool(true))
        || obj.get("ok") == Some(&Value::Bool(false))
        || obj.get("error").is_some_and(|v| !v.is_null())
}

fn extract_snapshot_id(structured: &Value) -> Option<&str> {
    structured
        .get("snapshot_id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            structured
                .get("observation")
                .and_then(|o| {
                    o.get("snapshot_id")
                        .or_else(|| o.get("state").and_then(|s| s.get("snapshot_id")))
                })
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
        })
}

fn has_non_empty_images(result: &Value) -> bool {
    result
        .get("images")
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items.iter().any(|item| {
                item.get("data")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty())
            })
        })
}

fn structured_window_ids(obj: &Value) -> Option<(i64, i64)> {
    let pid = obj.get("pid").and_then(positive_int)?;
    let wid = obj.get("window_id").and_then(positive_int)?;
    Some((pid, wid))
}

fn args_window_ids(args: &Value) -> Option<(i64, i64)> {
    let params = args.get("parameters")?.as_object()?;
    let target = params.get("target").and_then(Value::as_object);
    let pid = target
        .and_then(|t| t.get("pid").and_then(positive_int))
        .or_else(|| params.get("pid").and_then(positive_int))?;
    let wid = target
        .and_then(|t| t.get("window_id").and_then(positive_int))
        .or_else(|| params.get("window_id").and_then(positive_int))?;
    Some((pid, wid))
}

/// Checks whether a succeeded prior `device.computer` call (same conversation,
/// device, socket generation, and local policy version) satisfies `need`.
pub fn observation_satisfies(
    records: &[(Option<String>, String, Option<String>)],
    need: &ObservationNeed,
) -> Result<()> {
    match need {
        ObservationNeed::None => Ok(()),
        ObservationNeed::Desktop => {
            let ok = records.iter().any(|(op, _, res_json)| {
                if op.as_deref() != Some("get_desktop_state") {
                    return false;
                }
                let Some(raw) = res_json.as_deref() else {
                    return false;
                };
                serde_json::from_str::<Value>(raw).is_ok_and(|res| !result_failed(&res))
            });
            if ok {
                Ok(())
            } else {
                Err(bad(
                    "桌面观察已过期，请先调用 get_desktop_state 观察当前桌面后再操作",
                ))
            }
        }
        ObservationNeed::WindowListOrState(targets) | ObservationNeed::WindowState(targets) => {
            let allow_list = matches!(need, ObservationNeed::WindowListOrState(_));
            if targets.is_empty() {
                return Err(bad(
                    "窗口观察已过期，请重新观察 get_window_state 后操作；list_windows 不能替代截图观察",
                ));
            }
            for target in targets {
                let matched = records.iter().any(|(op, args_json, res_json)| {
                    record_matches_target(
                        op.as_deref(),
                        args_json,
                        res_json.as_deref(),
                        target,
                        allow_list,
                    )
                });
                if !matched {
                    return Err(match target {
                        TargetRef::Snapshot { .. } => bad(
                            "element_token 对应的快照未知或已过期，请重新观察该窗口后获取新的 element_token",
                        ),
                        TargetRef::Window { .. } if allow_list => bad(
                            "请先重新观察 list_windows，使用其中真实的 pid 和 window_id 恢复或调整窗口",
                        ),
                        TargetRef::Window { .. } => bad(
                            "窗口观察已过期，请重新观察 get_window_state 后操作；list_windows 不能替代截图观察",
                        ),
                    });
                }
            }
            Ok(())
        }
    }
}

fn record_matches_target(
    op: Option<&str>,
    args_json: &str,
    res_json: Option<&str>,
    target: &TargetRef,
    allow_list: bool,
) -> bool {
    let Some(op) = op else {
        return false;
    };
    let Some(raw_res) = res_json else {
        return false;
    };
    let Ok(res) = serde_json::from_str::<Value>(raw_res) else {
        return false;
    };
    if result_failed(&res) {
        return false;
    }
    let structured = res.get("structured").unwrap_or(&Value::Null);
    match op {
        "get_window_state" => {
            if extract_snapshot_id(structured).is_none()
                && !has_non_empty_images(&res)
                && res
                    .get("text")
                    .and_then(Value::as_str)
                    .is_none_or(|s| s.trim().is_empty())
            {
                return false;
            }
            match target {
                TargetRef::Snapshot { snapshot_id } => {
                    extract_snapshot_id(structured) == Some(snapshot_id.as_str())
                }
                TargetRef::Window { pid, window_id } => {
                    let observed = structured_window_ids(structured).or_else(|| {
                        serde_json::from_str::<Value>(args_json)
                            .ok()
                            .and_then(|a| args_window_ids(&a))
                    });
                    observed == Some((*pid, *window_id))
                }
            }
        }
        "run_steps" => {
            if structured
                .get("observation_error")
                .is_some_and(|v| !v.is_null())
                || structured.get("failed_at").is_some_and(|v| !v.is_null())
                || structured.get("failed_step").is_some_and(|v| !v.is_null())
                || structured.get("ok") == Some(&Value::Bool(false))
            {
                return false;
            }
            let has_obs = structured
                .get("observation")
                .is_some_and(|o| o.is_object() && o.get("ok") != Some(&Value::Bool(false)))
                || structured.get("observed").is_some_and(Value::is_object);
            if !has_obs {
                return false;
            }
            match target {
                TargetRef::Snapshot { snapshot_id } => {
                    extract_snapshot_id(structured) == Some(snapshot_id.as_str())
                }
                TargetRef::Window { pid, window_id } => {
                    let observed = structured
                        .get("observed")
                        .and_then(structured_window_ids)
                        .or_else(|| {
                            structured
                                .get("observation")
                                .and_then(|o| o.get("state").unwrap_or(o).as_object())
                                .map(|o| Value::Object(o.clone()))
                                .and_then(|v| structured_window_ids(&v))
                        });
                    observed == Some((*pid, *window_id))
                }
            }
        }
        "list_windows" | "launch_app" if allow_list => {
            let TargetRef::Window { pid, window_id } = target else {
                return false;
            };
            structured
                .get("windows")
                .and_then(Value::as_array)
                .is_some_and(|windows| {
                    windows
                        .iter()
                        .any(|w| structured_window_ids(w) == Some((*pid, *window_id)))
                })
        }
        _ => false,
    }
}

/// Masks a device result object with `Masks`, dropping any image/video entry
/// whole if its base64 or decoded bytes contain a secret (never corrupting
/// image bytes with inline redaction markers).
pub fn mask_device_value(value: &Value, masks: &Masks) -> (Value, usize) {
    tool_media::mask_media_value(value, masks)
}

pub fn allowed_image_mime(mime: &str) -> bool {
    tool_media::allowed_image_mime(mime)
}

/// Strips base64 `images` from a `device.computer` tool result before sending
/// the JSON body over the runner pipe, returning `Media` entries referencing
/// the stored call result via `tool-image:<call_id>:<index>`.
pub fn extract_computer_images(result: &mut Value, call_id: &str) -> Vec<Media> {
    tool_media::extract_tool_images("device.computer", result, call_id)
}

/// Parses a `tool-image:<call_id>:<index>` attachment reference produced by
/// `extract_computer_images` / `extract_tool_images`.
pub fn parse_tool_image_ref(reference: &str) -> Option<(&str, usize)> {
    tool_media::parse_tool_image_ref(reference)
}

/// Extracts and decodes the `index`-th image bytes from a stored
/// `device.computer` `result_json` payload for chunked `MediaRead` streaming.
pub fn decode_stored_computer_image(result_json: &str, index: usize) -> Option<Vec<u8>> {
    tool_media::decode_stored_tool_image("device.computer", result_json, index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine, engine::general_purpose::STANDARD};
    use serde_json::json;

    #[test]
    fn validates_operations_forbidden_keys_protected_launch_and_desktop_run_steps() {
        let read = validate_computer_args(&json!({
            "action": "device.computer",
            "deviceId": "dev-1",
            "operation": "get_window_state",
            "parameters": {"pid": 123, "window_id": 456, "query": "Save"}
        }))
        .unwrap();
        assert!(read.read_only);
        assert_eq!(read.observation, ObservationNeed::None);

        let click = validate_computer_args(&json!({
            "action": "device.computer",
            "deviceId": "dev-1",
            "operation": "click",
            "parameters": {"pid": 123, "window_id": 456, "x": 10, "y": 20}
        }))
        .unwrap();
        assert!(!click.read_only);
        assert_eq!(
            click.observation,
            ObservationNeed::WindowState(vec![TargetRef::Window {
                pid: 123,
                window_id: 456
            }])
        );

        let desktop_click = validate_computer_args(&json!({
            "action": "device.computer",
            "deviceId": "dev-1",
            "operation": "click",
            "parameters": {"scope": "desktop", "x": 10, "y": 20}
        }))
        .unwrap();
        assert_eq!(desktop_click.observation, ObservationNeed::Desktop);

        // Forbidden operation (`run_script`), forbidden keys, protected NexBot launch, desktop run_steps.
        assert!(
            validate_computer_args(&json!({
                "action": "device.computer",
                "deviceId": "dev-1",
                "operation": "run_script"
            }))
            .is_err()
        );
        assert!(
            validate_computer_args(&json!({
                "action": "device.computer",
                "deviceId": "dev-1",
                "operation": "get_window_state",
                "parameters": {"pid": 1, "window_id": 2, "screenshot_out_file": "/tmp/a.png"}
            }))
            .is_err()
        );
        assert!(
            validate_computer_args(&json!({
                "action": "device.computer",
                "deviceId": "dev-1",
                "operation": "launch_app",
                "parameters": {"bundle_id": "cn.nexorai.nexbot.mac"}
            }))
            .is_err()
        );
        assert!(
            validate_computer_args(&json!({
                "action": "device.computer",
                "deviceId": "dev-1",
                "operation": "launch_app",
                "parameters": {"urls": ["nexbot://settings"]}
            }))
            .is_err()
        );
        assert!(
            validate_computer_args(&json!({
                "action": "device.computer",
                "deviceId": "dev-1",
                "operation": "run_steps",
                "parameters": {
                    "steps": [{"tool": "click", "args": {"scope": "desktop", "x": 1, "y": 2}}]
                }
            }))
            .is_err()
        );
        assert!(
            validate_computer_args(&json!({
                "action": "device.computer",
                "deviceId": "dev-1",
                "operation": "click",
                "parameters": {"pid": 1, "window_id": 2, "note": "{{secret:sec_abcdefghijkl.pass}}"}
            }))
            .is_err()
        );
        assert!(
            validate_computer_args(&json!({
                "action": "device.computer",
                "deviceId": "dev-1",
                "operation": "type_text",
                "parameters": {"pid": 1, "window_id": 2, "text": "{{secret:sec_abcdefghijkl.pass}}"}
            }))
            .is_ok()
        );
    }

    #[test]
    fn observation_matching_separates_list_windows_window_state_and_desktop() {
        let list_rec = (
            Some("list_windows".into()),
            json!({"action": "device.computer", "operation": "list_windows"}).to_string(),
            Some(
                json!({
                    "structured": {"windows": [{"pid": 10, "window_id": 20}]},
                    "isError": false
                })
                .to_string(),
            ),
        );
        let state_rec = (
            Some("get_window_state".into()),
            json!({"action": "device.computer", "operation": "get_window_state", "parameters": {"pid": 10, "window_id": 20}}).to_string(),
            Some(
                json!({
                    "text": "ok",
                    "structured": {"pid": 10, "window_id": 20, "snapshot_id": "snap-1"},
                    "isError": false
                })
                .to_string(),
            ),
        );
        let target = TargetRef::Window {
            pid: 10,
            window_id: 20,
        };
        assert!(
            observation_satisfies(
                &[list_rec.clone()],
                &ObservationNeed::WindowListOrState(vec![target.clone()])
            )
            .is_ok()
        );
        assert!(
            observation_satisfies(
                &[list_rec],
                &ObservationNeed::WindowState(vec![target.clone()])
            )
            .is_err()
        );
        assert!(
            observation_satisfies(
                &[state_rec.clone()],
                &ObservationNeed::WindowState(vec![target])
            )
            .is_ok()
        );
        assert!(
            observation_satisfies(
                &[state_rec],
                &ObservationNeed::WindowState(vec![TargetRef::Snapshot {
                    snapshot_id: "snap-1".into()
                }])
            )
            .is_ok()
        );
    }

    #[test]
    fn masks_drop_secret_tainted_images_and_extract_clean_image_refs() {
        let mut masks = Masks::default();
        masks.include_injected("top-secret-password-99");
        let clean_b64 = STANDARD.encode(b"\x89PNG\r\n\x1a\nclean");
        let tainted_b64 = STANDARD.encode(b"prefix top-secret-password-99 suffix");
        let raw = json!({
            "text": "saw top-secret-password-99",
            "structured": {"pid": 1, "window_id": 2},
            "images": [
                {"type": "image", "mimeType": "image/png", "data": clean_b64},
                {"type": "image", "mimeType": "image/png", "data": tainted_b64}
            ]
        });
        let (mut masked, count) = mask_device_value(&raw, &masks);
        assert!(count >= 2);
        assert!(
            !masked["text"]
                .as_str()
                .unwrap()
                .contains("top-secret-password-99")
        );
        assert_eq!(masked["images"].as_array().unwrap().len(), 1);
        assert_eq!(masked["images"][0]["data"], clean_b64);

        let stored = masked.to_string();
        let media = extract_computer_images(&mut masked, "call-1");
        assert!(masked.get("images").is_none());
        assert_eq!(media.len(), 1);
        assert_eq!(media[0].attachment_ref, "tool-image:call-1:0");
        assert_eq!(media[0].mime, "image/png");
        assert_eq!(
            parse_tool_image_ref(&media[0].attachment_ref),
            Some(("call-1", 0))
        );
        assert_eq!(
            decode_stored_computer_image(&stored, 0).as_deref(),
            Some(&b"\x89PNG\r\n\x1a\nclean"[..])
        );
    }
}
