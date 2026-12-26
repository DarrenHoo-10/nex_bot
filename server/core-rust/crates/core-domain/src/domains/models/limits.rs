use super::{
    Manual, Result, fail,
    network::{self, Network, Purpose},
};
use serde_json::{Value, json};
use std::sync::LazyLock;

pub struct Scope {
    pub provider: String,
    pub endpoint: String,
    pub model: String,
}
impl Scope {
    pub fn parse(input: &Value) -> Result<Self> {
        let provider = network::provider(&input["provider"], false)?.to_owned();
        let endpoint = network::endpoint(&input["endpoint"], &Network::Local, Purpose::Limits)?;
        let model = super::text(&input["model"], 200)
            .map_err(|_| fail("请输入模型 ID"))?
            .to_owned();
        Ok(Self {
            provider,
            endpoint,
            model,
        })
    }
}
pub fn overrides(v: &Value, prev: Manual, include_budget: bool) -> Result<Manual> {
    let parse = |key: &str, old: Option<i64>| {
        let Some(value) = v.get(key) else {
            return Ok(old);
        };
        if value.is_null() || value == "" {
            return Ok(None);
        }
        let n = value
            .as_str()
            .map(str::trim)
            .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|s| s.parse::<i64>().ok())
            .or_else(|| value.as_f64().filter(|f| f.fract() == 0.).map(|f| f as i64));
        let min = if key == "maxOutputTokens" { 1 } else { 1024 };
        if !n.is_some_and(|n| (min..=10_000_000).contains(&n)) {
            return Err(fail(match key {
                "contextWindow" => "上下文窗口须为 1,024 至 10,000,000 的整数",
                "contextBudget" => "压缩阈值须为 1,024 至 10,000,000 的整数",
                _ => "最大输出 Token 须为 1 至 10,000,000 的整数",
            }));
        }
        Ok(n)
    };
    Ok(Manual {
        context_window: parse("contextWindow", prev.context_window)?,
        max_output_tokens: parse("maxOutputTokens", prev.max_output_tokens)?,
        context_budget: if include_budget {
            parse("contextBudget", prev.context_budget)?
        } else {
            prev.context_budget
        },
    })
}

pub fn hard_limit(context: i64, output: i64) -> i64 {
    (context - output.min(21000).min(context / 4) - 2048.min(context / 20)).max(1)
}
pub fn working(context: i64, output: i64, budget: Option<i64>) -> i64 {
    let cap = (hard_limit(context, output) - 2048)
        .max(1)
        .min(context * 4 / 5);
    budget.unwrap_or(256000).max(8000).min(cap)
}
pub fn input_budget(context: i64, output: i64) -> i64 {
    (context - output.min(21000).min(context / 4) - 2048.min((context + 19) / 20))
        .min(context * 4 / 5)
        .max(1)
}

pub static BUNDLED: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../../../model-catalog/models-dev.snapshot.json"
    ))
    .expect("bundled model catalog")
});
fn templated(v: &Value, depth: usize) -> bool {
    let bad = |s: &str| s.contains(['{', '}']);
    match v {
        Value::String(s) => bad(s),
        Value::Object(m) => depth > 8 || m.iter().any(|(k, v)| bad(k) || templated(v, depth + 1)),
        Value::Array(a) => depth > 8 || a.iter().any(|v| templated(v, depth + 1)),
        _ => false,
    }
}
fn token_count(value: &Value) -> Option<i64> {
    // JSON numbers such as 32768.0 are integers to the JS catalog reader.
    let n = value.as_f64()?;
    (n.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&n)).then_some(n as i64)
}

fn catalog_api(value: &Value) -> Option<String> {
    let raw = value.as_str()?.trim();
    if raw
        .bytes()
        .any(|b| matches!(b, 0..=32 | 127 | b'\\' | b'?' | b'#'))
        || raw
            .split_once("://")
            .is_some_and(|(_, rest)| rest.split('/').next().is_some_and(|s| s.contains('@')))
    {
        return None;
    }
    // Only a match key. Never use the catalog to select a network target.
    network::endpoint(&json!(raw), &Network::Local, Purpose::Limits).ok()
}

/// Keep only fields used for exact-ID resolution. Packed snapshots already
/// omit tool_call and id. A bad download must never displace a good cache.
pub fn trim(raw: Value) -> Option<Value> {
    let mut providers = serde_json::Map::new();
    let mut entries: Vec<_> = raw.as_object()?.iter().collect();
    entries.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
    for (id, p) in entries.into_iter().take(2000) {
        if id.is_empty()
            || id.len() > 64
            || !id.as_bytes()[0].is_ascii_alphanumeric()
            || !id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
            || p.get("id").is_some_and(|s| s != id)
            || p["env"].as_array().is_some_and(|a| {
                a.iter().any(|v| {
                    !v.as_str().is_some_and(|s| {
                        (1..=128).contains(&s.len())
                            && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    })
                })
            })
        {
            continue;
        }
        let Some(obj) = p.as_object() else { continue };
        if obj
            .iter()
            .any(|(k, v)| k != "models" && (k.contains(['{', '}']) || templated(v, 1)))
        {
            continue;
        }
        let mut rows: Vec<_> = p["models"].as_object().into_iter().flatten().collect();
        rows.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
        let mut models = serde_json::Map::new();
        for (key, m) in rows {
            if models.len() == 5000 {
                break;
            }
            if key.is_empty()
                || key == "__proto__"
                || key.encode_utf16().count() > 256
                || key.contains(['{', '}'])
                || key
                    .chars()
                    .any(|ch| ch.is_whitespace() || ch.is_ascii_control())
                || m.get("id").is_some_and(|s| s != key)
                || m["tool_call"] != true
                || m["status"] == "deprecated"
                || templated(m, 0)
            {
                continue;
            }
            let Some(input) = m["modalities"]["input"].as_array() else {
                continue;
            };
            let input: Vec<_> = input
                .iter()
                .filter_map(Value::as_str)
                .filter(|s| s.len() <= 32)
                .take(8)
                .collect();
            if !input.contains(&"text") {
                continue;
            }
            let mut model = json!({"reasoning":m["reasoning"]==true,"modalities":{"input":input}});
            if let Some(context) = token_count(&m["limit"]["context"]) {
                let mut limit = json!({"context":context});
                if let Some(output) = token_count(&m["limit"]["output"]) {
                    limit["output"] = json!(output);
                }
                model["limit"] = limit;
            }
            models.insert(key.clone(), model);
        }
        let mut provider = json!({"models":models});
        if let Some(api) = catalog_api(&p["api"]) {
            provider["api"] = json!(api);
        }
        providers.insert(id.clone(), provider);
    }
    providers.sort_keys();
    (!providers.is_empty()).then_some(Value::Object(providers))
}

pub fn resolve(doc: &Value, scope: &Scope, manual: Manual) -> Value {
    let providers = &doc["providers"];
    let model = scope.model.as_str();
    let ns = model
        .split_once('/')
        .filter(|(ns, _)| !ns.is_empty() && providers.get(*ns).is_some());
    let vendor = ns.map(|(ns, _)| ns).unwrap_or_else(|| {
        if model.starts_with("claude-") {
            "anthropic"
        } else if model.starts_with("grok-") {
            "xai"
        } else if model.starts_with("gemini-") {
            "google"
        } else if model.starts_with("gpt-")
            || ["o1", "o3", "o4"].iter().any(|s| {
                model
                    .strip_prefix(s)
                    .is_some_and(|r| r.is_empty() || r.starts_with('-'))
            })
        {
            "openai"
        } else {
            ""
        }
    });
    let mut best = 0;
    let mut selected = &Value::Null;
    let mut matched = None;
    let mut ambiguous = false;
    for (id, p) in providers.as_object().into_iter().flatten() {
        let models = &p["models"];
        let key = if models.get(model).is_some() {
            model
        } else if let Some((_, local)) = ns.filter(|(n, _)| *n == id) {
            local
        } else {
            continue;
        };
        let m = &models[key];
        if !m["limit"]["context"]
            .as_i64()
            .is_some_and(|n| (1024..=10000000).contains(&n))
        {
            continue;
        }
        let rank = if p["api"]
            .as_str()
            .is_some_and(|s| s.trim_end_matches('/') == scope.endpoint)
        {
            3
        } else if id == vendor {
            2
        } else {
            1
        };
        if rank > best {
            best = rank;
            ambiguous = false;
            selected = m;
            matched = Some(format!("{id}/{key}"))
        } else if rank == best && selected["limit"] != m["limit"] {
            ambiguous = true
        }
    }
    if ambiguous {
        selected = &Value::Null;
        matched = None;
    }
    let limit = &selected["limit"];
    let detected = limit["context"].as_i64();
    let out = limit["output"]
        .as_i64()
        .filter(|n| *n > 0 && Some(*n) <= detected);
    let context = manual.context_window.or(detected).unwrap_or(256000);
    let output = manual.max_output_tokens.or(out).unwrap_or(32000);
    let source = |v: Option<i64>, found: bool| {
        if v.is_some() {
            "manual"
        } else if found {
            "models.dev"
        } else {
            "default"
        }
    };
    let capabilities=matched.as_ref().map(|_|json!({"reasoning":selected["reasoning"]==true,"imageInput":selected["modalities"]["input"].as_array().is_some_and(|a|a.iter().any(|x|x=="image"))}));
    json!({"manual":manual,"contextWindow":context,"maxOutputTokens":output,"contextBudget":working(context,output,manual.context_budget),
    "capabilities":capabilities,"matched":matched,"status":if ambiguous{"ambiguous"}else if detected.is_some(){"matched"}else{"unknown"},
    "source":{"contextWindow":source(manual.context_window,detected.is_some()),"maxOutputTokens":source(manual.max_output_tokens,out.is_some()),"contextBudget":source(manual.context_budget,false)},"updatedAt":doc["updatedAt"]})
}
