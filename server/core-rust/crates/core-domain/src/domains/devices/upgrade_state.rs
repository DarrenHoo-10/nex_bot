use crate::domains::sync_push::now_ms;
use serde_json::{Value, json};

pub fn active(v: &Value) -> bool {
    matches!(
        v["phase"].as_str(),
        Some("checking" | "downloading" | "installing" | "restarting")
    )
}
pub fn failed(v: &mut Value, reason: &str) {
    v["phase"] = json!("failed");
    v["error"] = json!(reason);
    v["updatedAt"] = json!(now_ms())
}
pub fn current(v: Option<Value>, refresh: bool) -> Option<Value> {
    let mut v = v?;
    let elapsed = now_ms().saturating_sub(v["updatedAt"].as_i64().unwrap_or_default());
    if !active(&v) && (refresh || elapsed > 600000) {
        return None;
    }
    if v["phase"] == "restarting" && elapsed > 300000 {
        failed(&mut v, "等待设备重启重连超时，请检查设备运行状态")
    } else if active(&v) && elapsed > 900000 {
        failed(&mut v, "后台升级超时，请重试")
    }
    Some(v)
}
