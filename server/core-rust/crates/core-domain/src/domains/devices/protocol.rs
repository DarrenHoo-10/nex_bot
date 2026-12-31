use crate::{
    CoreError, Result,
    domains::sync_push::error,
    legacy_digest::{JsValue, hash, json_stringify},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use core_wire::domains::devices::Outstanding;
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{Value, json};
use std::collections::{HashSet, VecDeque};
use uuid::Uuid;
pub fn bad(message: &'static str) -> CoreError {
    error(400, message)
}
pub fn machine_id(value: Option<&str>) -> Option<String> {
    let raw = value?.trim();
    ((8..=256).contains(&raw.encode_utf16().count())
        && !raw.chars().any(|c| c < ' ' || c == '\u{7f}'))
    .then(|| hash(&raw.to_lowercase()))
}
pub fn normalize(code: &str) -> String {
    code.to_uppercase()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(32)
        .collect()
}
pub fn ticket() -> Result<String> {
    let mut bytes = [0; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| CoreError::Internal)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}
pub fn make_code() -> Result<String> {
    let mut bytes = [0; 12];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| CoreError::Internal)?;
    let code: String = bytes
        .iter()
        .map(|&n| b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ"[(n % 32) as usize] as char)
        .collect();
    Ok(format!("{}-{}-{}", &code[..4], &code[4..8], &code[8..]))
}
pub fn limited(s: &str, max: usize) -> String {
    String::from_utf16_lossy(&s.encode_utf16().take(max).collect::<Vec<_>>())
}
pub fn platform(value: &Value) -> &'static str {
    match value.as_str() {
        Some("linux") => "linux",
        Some("macos") => "macos",
        _ => "windows",
    }
}
pub struct Hello {
    pub policy: i64,
    pub scope: Value,
    pub capabilities: Vec<String>,
    pub cli: Option<Value>,
    pub preview: bool,
    pub sync: bool,
    pub platform: &'static str,
    pub machine: Option<String>,
}
// Transitional shared/cli-agents.ts capability() projection. Replace with
// D25's shared parser when the domain is available.
fn cli_capability(v: &Value) -> Option<Value> {
    const ENGINES: &[&str] = &["claude", "codex", "zcode", "agy", "pi"];
    const FEATURES: &[&str] = &[
        "search",
        "launchOptions",
        "attach",
        "models",
        "dirs",
        "permissions",
        "inboxSteer",
        "permissionModes",
        "skills",
        "gitBranch",
        "sessionManage",
        "team",
        "teamHandoff",
        "files",
        "probe",
        "conversation",
        "compact",
        "regenerate",
        "dispatchChecks",
        "forkAt",
        "accounts",
        "harnesses",
        "terminalRecovery",
        "harnessUpgrade5m",
        "ossAttach",
        "claudeSettings",
        "harnessInstall",
        "accountApi",
        "accountShell",
        "agyPool",
    ];
    fn list(data: &Value, known: &[&str], max: usize, strict: bool) -> Option<Value> {
        let rows = data.as_array().filter(|a| a.len() <= max)?;
        let mut selected = vec![];
        for entry in rows {
            let name = entry.as_str().filter(|s| s.encode_utf16().count() <= 64)?;
            if !known.contains(&name) {
                if strict {
                    return None;
                }
            } else if !selected.contains(&name) {
                selected.push(name)
            }
        }
        Some(json!(selected))
    }
    let t = &v["terminal"];
    if v["version"].as_f64() != Some(1.) || t["name"] != "herdr-core" {
        return None;
    }
    let version = t["version"]
        .as_str()
        .filter(|s| (1..=64).contains(&s.encode_utf16().count()))?;
    let mut terminal = json!({"name":"herdr-core","version":version,"ready":t["ready"].as_bool()?});
    if let Some(e) = t.get("error") {
        terminal["error"] = json!(e.as_str().filter(|s| s.encode_utf16().count() <= 1000)?)
    }
    let mut out =
        json!({"version":1,"engines":list(&v["engines"],ENGINES,10,true)?,"terminal":terminal});
    if v["turnLedger"].as_f64() == Some(1.) {
        out["turnLedger"] = json!(1)
    }
    if let Some(e) = v.get("forkEngines") {
        out["forkEngines"] = list(e, ENGINES, 10, true)?
    }
    if let Some(f) = v.get("features") {
        out["features"] = list(f, FEATURES, 32, false)?
    }
    if let Some(b) = v.get("agyNeedsUpdate")
        && b.as_bool()?
    {
        out["agyNeedsUpdate"] = json!(true)
    }
    Some(out)
}
impl Hello {
    pub fn parse(v: &Value, phone: bool, cli_available: bool) -> Result<Self> {
        let policy = v["policyVersion"]
            .as_i64()
            .or_else(|| v["policyVersion"].as_str()?.parse().ok())
            .filter(|n| (1..=9007199254740991).contains(n))
            .ok_or(CoreError::Invalid)?;
        if phone != (v["platform"] == "android") || phone && v["phone"] != true {
            return Err(CoreError::Forbidden);
        }
        let raw = &v["identity"];
        let mut identity = json!({});
        for (k, n) in [
            ("hostname", 255),
            ("os", 80),
            ("release", 100),
            ("architecture", 30),
        ] {
            identity[k] = json!(limited(raw[k].as_str().unwrap_or_default(), n))
        }
        let supported = if phone {
            vec!["device.info", "device.phone"]
        } else if let Some(names) = raw["supported"].as_array() {
            names
                .iter()
                .filter_map(Value::as_str)
                .filter(|s| {
                    matches!(
                        *s,
                        "device.info"
                            | "device.read"
                            | "device.list"
                            | "device.exec"
                            | "device.computer"
                            | "cli.agents"
                            | "secret-material"
                    )
                })
                .collect()
        } else {
            vec!["device.read", "device.list", "device.exec"]
        };
        identity["supported"] = json!(supported);
        let cli = if !phone && cli_available {
            cli_capability(&v["cliAgents"])
        } else {
            None
        };
        if !phone {
            if let Some(id) = raw["tokendanceInstallationId"]
                .as_str()
                .map(str::trim)
                .filter(|s| {
                    s.strip_prefix("ins_").is_some_and(|v| {
                        (8..=128).contains(&v.len())
                            && v.bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
                    })
                })
            {
                identity["tokendanceInstallationId"] = json!(id)
            }
            if matches!(
                raw["collectorOwner"].as_str(),
                Some("tokendance" | "none" | "nexbot")
            ) {
                identity["collectorOwner"] = raw["collectorOwner"].clone()
            }
            if matches!(
                raw["collectorError"].as_str(),
                Some(
                    "lock_held"
                        | "register_conflict"
                        | "register_unauthorized"
                        | "bootstrap_failed"
                        | "crashed"
                )
            ) {
                identity["collectorError"] = raw["collectorError"].clone()
            }
            let nexbot = v.get("nexbot").unwrap_or(&raw["nexbot"]);
            if nexbot.is_object() {
                identity["nexbot"] = reported(nexbot)
            }
        }
        let computer = !phone && v["computer"] == true && supported.contains(&"device.computer");
        let exec = !phone && v["exec"] != false;
        let info = supported.contains(&"device.info");
        let mut scope = json!({"root":"shared","info":info,"read":!phone,"exec":exec,"computer":computer,"cliAgents":cli.is_some(),"identity":identity});
        if phone {
            scope["phone"] = json!(true)
        }
        let capabilities = [
            (info, "device.info"),
            (phone, "device.phone"),
            (!phone, "device.read"),
            (!phone, "device.list"),
            (exec, "device.exec"),
            (computer, "device.computer"),
            (cli.is_some(), "cli.agents"),
        ]
        .into_iter()
        .filter(|v| v.0)
        .map(|v| v.1.to_owned())
        .collect();
        let sync = cli.is_some() && v["syncProtocol"].as_u64().is_some_and(|n| n >= 2);
        let machine = v["machineId"].as_str().and_then(|s| {
            if s.len() == 64
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
            {
                Some(s.into())
            } else {
                machine_id(Some(s))
            }
        });
        Ok(Self {
            policy,
            scope,
            capabilities,
            cli,
            sync,
            preview: computer && v["computerPreview"] == true && v["computerPreviewVersion"] == 1,
            platform: if phone {
                "android"
            } else {
                platform(&v["platform"])
            },
            machine,
        })
    }
}
pub fn reported(value: &Value) -> Value {
    let mut out = json!({});
    for k in [
        "version",
        "installKind",
        "updatePlatform",
        "serviceUnit",
        "serviceScope",
        "runtimeMode",
        "cannotUpgradeReason",
    ] {
        if let Some(raw) = value[k].as_str() {
            let cleaned = raw.replace(char::is_control, " ");
            let v = cleaned.trim();
            let valid = match k {
                "installKind" => matches!(
                    v,
                    "windows-client" | "mac-app" | "linux-node" | "core-host" | "unknown"
                ),
                "updatePlatform" => matches!(v, "windows" | "mac" | "linux-x64" | "linux-arm64"),
                "serviceUnit" => {
                    v.len() <= 120
                        && v.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"@._-".contains(&b))
                }
                "serviceScope" => matches!(v, "system" | "user" | "none"),
                "runtimeMode" => matches!(v, "daemon" | "service" | "app" | "core"),
                _ => true,
            };
            if valid && !v.is_empty() {
                out[k] = json!(limited(v, if k == "version" { 40 } else { 160 }))
            }
        }
    }
    for k in ["canRemoteUpgrade", "guiAttached"] {
        if value[k].is_boolean() {
            out[k] = value[k].clone()
        }
    }
    out
}
/// Page completion and receipts may cross on the wire. Advance only when
/// both the matching signal and every individual operation are accounted for.
pub struct Round {
    pub id: Uuid,
    batch: Uuid,
    remaining: VecDeque<Outstanding>,
    pending: HashSet<String>,
    signal: bool,
    cli_done: bool,
    dcp_done: bool,
    pub synced: bool,
}
impl Round {
    pub fn new(calls: Vec<Outstanding>) -> Self {
        Self {
            id: Uuid::new_v4(),
            batch: Uuid::nil(),
            remaining: calls.into(),
            pending: Default::default(),
            signal: false,
            cli_done: false,
            dcp_done: false,
            synced: false,
        }
    }
    pub fn page(&mut self) -> Vec<Value> {
        let mut out = vec![];
        let mut calls = vec![];
        for row in self.remaining.drain(..self.remaining.len().min(100)) {
            if matches!(row.task_status.as_str(), "cancelling" | "cancelled") {
                out.push(row.cancel())
            }
            calls.push(row.frame(true, false));
            self.pending.insert(row.id);
        }
        self.signal = false;
        self.batch = Uuid::new_v4();
        out.push(json!({"type":"reconcile","syncRoundId":self.id,"batchId":self.batch,"hasMore":!self.remaining.is_empty(),"calls":calls}));
        out
    }
    pub fn observe(&mut self, frame: &Value) -> Vec<Value> {
        if self.synced {
            return vec![];
        }
        match frame["type"].as_str() {
            Some("result" | "unknown") => {
                if let Some(id) = frame["callId"].as_str() {
                    self.pending.remove(id);
                }
            }
            Some("cli.synced") if frame["syncRoundId"] == self.id.to_string() => {
                self.cli_done = true
            }
            Some("reconcile.page.done" | "dcp.sync.done")
                if frame["syncRoundId"] == self.id.to_string()
                    && frame["batchId"] == self.batch.to_string()
                    && (frame["type"] == "dcp.sync.done") == self.remaining.is_empty() =>
            {
                self.signal = true
            }
            _ => return vec![],
        }
        if self.signal && self.pending.is_empty() {
            if !self.remaining.is_empty() {
                return self.page();
            }
            self.dcp_done = true;
        }
        if self.dcp_done && self.cli_done {
            self.synced = true;
            return vec![json!({"type":"synced","syncRoundId":self.id})];
        }
        vec![]
    }
}
pub fn telemetry(input: &Value, at: i64) -> Option<Value> {
    let cores = input["cpuCores"].as_f64()?;
    let total = input["memTotalBytes"].as_f64()?;
    if cores <= 0. || total <= 0. {
        return None;
    }
    let mut v = json!({"cpuPercent":input["cpuPercent"].as_f64()?.clamp(0.,100.).round() as i64,
 "cpuCores":cores.round().clamp(1.,1024.) as i64,"memTotalBytes":total.round() as i64,
 "memUsedBytes":input["memUsedBytes"].as_f64()?.clamp(0.,total).round() as i64,
 "uptimeSec":input["uptimeSec"].as_f64()?.max(0.).round() as i64,
 "sampledAt":input["sampledAt"].as_f64().unwrap_or(at as f64).max(0.).round() as i64});
    if let Some(name) = input["cpuModel"].as_str().filter(|v| !v.trim().is_empty()) {
        v["cpuModel"] = json!(limited(name.trim(), 80))
    }
    if let Some(a) = input["loadAvg"]
        .as_array()
        .filter(|a| a.len() == 3 && a.iter().all(|v| v.as_f64().is_some_and(|n| n >= 0.)))
    {
        v["loadAvg"] = json!(
            a.iter()
                .filter_map(Value::as_f64)
                .map(|n| (n * 100.).round() / 100.)
                .collect::<Vec<_>>()
        )
    }
    if let (Some(total), Some(used)) = (
        input["diskTotalBytes"].as_f64(),
        input["diskUsedBytes"].as_f64(),
    ) && total > 0.
        && used >= 0.
    {
        v["diskTotalBytes"] = json!(total.round() as i64);
        v["diskUsedBytes"] = json!(used.min(total).round() as i64);
        if let Some(name) = input["diskMount"].as_str().filter(|s| !s.trim().is_empty()) {
            v["diskMount"] = json!(limited(name.trim(), 32))
        }
    }
    Some(v)
}

/// The legacy gateway hashes JSON.stringify(event.result) and independently
/// hashes the masked result. The wire can contain whitespace, escaped keys
/// and non-canonical number spellings.
pub fn device_result_json(raw: &str) -> crate::Result<String> {
    let value: JsValue = serde_json::from_str(raw).map_err(|_| crate::CoreError::Invalid)?;
    json_stringify(&value).ok_or(crate::CoreError::Invalid)
}

/// Preserve the gateway's numeric key ordering and binary64 number semantics
/// without printing and then parsing the entire masked result again.
pub fn masked_device_json(value: &Value) -> Result<String> {
    Ok(crate::legacy_digest::json_stringify_value(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signup_slot_device_pairing_code_normalizes_without_truncation() {
        let raw = make_code().unwrap();
        assert_eq!(raw.len(), 14);
        assert_eq!(normalize(&raw).len(), 12);

        let slotted = crate::site::account::pairing_for(raw.clone(), true, Some("0001")).unwrap();
        assert!(slotted.starts_with("NXC2-0001-"));
        assert_eq!(slotted.len(), 24);
        let normalized = normalize(&slotted);
        assert_eq!(normalized.len(), 20);
        assert!(normalized.starts_with("NXC20001"));
        assert_eq!(normalize(&slotted.to_ascii_lowercase()), normalized);
        assert_ne!(normalized, normalize(&raw));
        assert_ne!(
            normalized,
            normalize(&crate::site::account::pairing_for(raw.clone(), true, Some("0002")).unwrap())
        );
        assert_ne!(
            normalized,
            normalize(&crate::site::account::pairing_for(raw, true, None).unwrap())
        );
        assert!(
            crate::domains::todos::nex::linux_command("https://bot.nexorai.com.cn", &slotted)
                .unwrap()
                .ends_with(&format!("--code {slotted}"))
        );
    }
}
