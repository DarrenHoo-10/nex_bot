//! Shared hello parser for D04 and D25. Lengths on this wire count UTF-16 units.
use serde::Serialize;
use serde_json::Value;

pub const ENGINES: [&str; 5] = ["claude", "codex", "zcode", "agy", "pi"];
pub const FEATURES: &[&str] = &[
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
    "workerHistoryV1",
    "team",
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

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CliAgentsCapability {
    pub version: u8,
    pub engines: Vec<String>,
    pub terminal: Terminal,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_ledger: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fork_engines: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub features: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agy_needs_update: Option<bool>,
}
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Terminal {
    pub name: &'static str,
    pub version: String,
    pub ready: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn names(v: &Value, features: bool) -> Option<Vec<String>> {
    let entries = v.as_array()?;
    if entries.len() > if features { 32 } else { 2 * ENGINES.len() } {
        return None;
    }
    let mut result = vec![];
    for entry in entries {
        let name = entry.as_str()?;
        if features {
            if name.encode_utf16().count() > 64 {
                return None;
            }
            if !FEATURES.contains(&name) {
                continue;
            }
        } else if !ENGINES.contains(&name) {
            return None;
        }
        if !result.iter().any(|s| s == name) {
            result.push(name.to_owned())
        }
    }
    Some(result)
}
impl CliAgentsCapability {
    pub fn parse(v: &Value) -> Option<Self> {
        if v["version"].as_f64() != Some(1.) {
            return None;
        }
        let t = &v["terminal"];
        let version = t["version"].as_str()?;
        if t["name"] != "herdr-core" || !(1..=64).contains(&version.encode_utf16().count()) {
            return None;
        }
        let error = match t.get("error") {
            Some(e) => Some(
                e.as_str()
                    .filter(|s| s.encode_utf16().count() <= 1000)?
                    .into(),
            ),
            None => None,
        };
        Some(Self {
            version: 1,
            engines: names(&v["engines"], false)?,
            terminal: Terminal {
                name: "herdr-core",
                version: version.into(),
                ready: t["ready"].as_bool()?,
                error,
            },
            turn_ledger: (v["turnLedger"].as_f64() == Some(1.)).then_some(1),
            fork_engines: match v.get("forkEngines") {
                Some(e) => Some(names(e, false)?),
                None => None,
            },
            features: match v.get("features") {
                Some(e) => Some(names(e, true)?),
                None => None,
            },
            agy_needs_update: match v.get("agyNeedsUpdate") {
                Some(b) if b.as_bool()? => Some(true),
                _ => None,
            },
        })
    }
    pub fn has(&self, feature: &str) -> bool {
        self.features.iter().flatten().any(|s| s == feature)
    }
}
pub fn parse_cli_agents_capability(v: &Value) -> Option<CliAgentsCapability> {
    CliAgentsCapability::parse(v)
}

pub fn device_id(s: &str) -> bool {
    identifier(s, 128, false)
}
fn identifier(s: &str, max: usize, native: bool) -> bool {
    s.len() <= max
        && s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c) || native && c == b'=')
}
pub fn session_ref(s: &str) -> Option<(&str, &str)> {
    let (engine, id) = s.split_once(':')?;
    (ENGINES.contains(&engine) && identifier(id, 200, true)).then_some((engine, id))
}
pub fn session_key(s: &str) -> Option<(&str, &str)> {
    let (device, r) = s.split_once(':')?;
    (device_id(device) && session_ref(r).is_some()).then_some((device, r))
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn legacy_hello() {
        let mut v = json!({"version":1,"terminal":{"name":"herdr-core","version":"1","ready":true},"engines":vec!["pi";10],"features":["files","new","files"],"forkEngines":["pi"],"agyNeedsUpdate":false});
        let parsed = CliAgentsCapability::parse(&v).unwrap();
        assert_eq!(parsed.engines, ["pi"]);
        assert_eq!(parsed.features.unwrap(), ["files"]);
        assert_eq!(parsed.agy_needs_update, None);
        v["engines"] = json!(vec!["pi"; 11]);
        assert!(CliAgentsCapability::parse(&v).is_none());
        v["engines"] = json!(["other"]);
        assert!(CliAgentsCapability::parse(&v).is_none());
        v["engines"] = json!([]);
        v["features"] = Value::Null;
        assert!(CliAgentsCapability::parse(&v).is_none());
    }
    #[test]
    fn scoped_keys() {
        assert_eq!(session_key("d:pi:x="), Some(("d", "pi:x=")));
        for s in ["d:pi:x:y", "-d:pi:x", "d:pi:../x", "d:other:x"] {
            assert!(session_key(s).is_none())
        }
    }
}
