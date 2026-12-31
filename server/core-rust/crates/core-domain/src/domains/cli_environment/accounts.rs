use super::*;
use std::collections::HashSet;
use url::Url;

pub fn id(v: &Value) -> Result<&str> {
    let s = text(v, 128)?;
    check(token(s, ":", 128))?;
    Ok(s)
}
fn account_engine(v: &Value) -> Result<&str> {
    let e = engine(v)?;
    check(e != "zcode")?;
    Ok(e)
}
fn api(v: &Value, input: bool) -> Result<Value> {
    let raw = text(&v["baseUrl"], 16384)?.trim();
    let forbidden = |s: &str| {
        s.chars()
            .any(|c| c.is_whitespace() || "&|<>^%!\"".contains(c))
    };
    let u = Url::parse(raw).map_err(|_| invalid())?;
    check(
        !forbidden(raw)
            && !forbidden(u.as_str())
            && matches!(u.scheme(), "https" | "http")
            && u.username().is_empty()
            && u.password().is_none()
            && u.query().is_none()
            && u.fragment().is_none(),
    )?;
    let mut result = json!({"baseUrl":u.as_str().trim_end_matches('/')});
    if input {
        if let Some(k) = v.get("key") {
            let key = text(k, 4096)?.trim();
            check(!key.is_empty() && key.bytes().all(|b| b.is_ascii_graphic()))?;
            result["key"] = json!(key)
        }
    } else {
        result["keyHint"] = json!(string(&v["keyHint"], 0, 8)?)
    }
    if let Some(m) = v.get("model") {
        let s = string(m, 0, 200)?;
        let model = if input { s.trim() } else { s };
        check(input && model.is_empty() || token(model, ":/[]", 200))?;
        result["model"] = json!(model)
    }
    Ok(result)
}
fn agy_pool(v: &Value, input: bool) -> Result<Value> {
    let gateway = text(&v["gatewayUrl"], 16384)?.trim();
    let forbidden = |s: &str| {
        s.chars()
            .any(|c| c.is_whitespace() || "&|<>^%!\"".contains(c))
    };
    let u = Url::parse(gateway).map_err(|_| invalid())?;
    let host = u.host_str().unwrap_or("").trim_matches(['[', ']']);
    let loopback = matches!(host, "localhost" | "127.0.0.1" | "::1");
    check(
        !forbidden(gateway)
            && !forbidden(u.as_str())
            && u.username().is_empty()
            && u.password().is_none()
            && u.query().is_none()
            && u.fragment().is_none()
            && (u.scheme() == "https" || u.scheme() == "http" && loopback),
    )?;
    let mut out = json!({"gatewayUrl":u.as_str().trim_end_matches('/')});
    if input {
        if let Some(code) = v.get("accessCode") {
            let code = text(code, 4096)?.trim();
            check(!code.is_empty() && code.bytes().all(|b| b.is_ascii_graphic()))?;
            out["accessCode"] = json!(code)
        }
        if let Some(imp) = v.get("importLocal") {
            check(imp.is_boolean())?;
            if imp == true {
                out["importLocal"] = json!(true)
            }
        }
    }
    Ok(out)
}
pub fn pool_import(v: &Value) -> Result<Value> {
    let available = v["available"].as_bool().ok_or_else(invalid)?;
    if !available {
        return Ok(json!({"available":false}));
    }
    let mut out = agy_pool(v, false)?;
    out["available"] = json!(true);
    if let Some(added) = v.get("added") {
        check(added.is_boolean())?;
        out["added"] = added.clone()
    }
    Ok(out)
}
pub fn upsert(v: &Value) -> Result<Value> {
    let e = account_engine(&v["engine"])?;
    let name = text(&v["name"], 80)?.trim();
    check(!name.is_empty())?;
    let mut a = json!({"engine":e,"name":name});
    if let Some(i) = v.get("id") {
        a["id"] = json!(id(i)?)
    }
    for key in ["configDir", "mainDir"] {
        if let Some(x) = v.get(key) {
            a[key] = json!(string(x, 0, 4096)?)
        }
    }
    for key in ["sharedHome", "team"] {
        if let Some(x) = v.get(key) {
            check(x.is_boolean())?;
            a[key] = x.clone()
        }
    }
    if let Some(x) = v.get("api") {
        check(matches!(e, "codex" | "claude"))?;
        a["api"] = api(x, true)?
    }
    if let Some(x) = v.get("agyPool") {
        check(e == "agy" && v.get("api").is_none())?;
        a["agyPool"] = agy_pool(x, true)?
    }
    Ok(a)
}
pub fn shell_ids(v: &Value) -> Result<Value> {
    let list = v.as_array().ok_or_else(invalid)?;
    check((1..=64).contains(&list.len()))?;
    let mut ids = Vec::new();
    for x in list {
        let i = text(x, 128)?;
        if !ids.contains(&i) {
            ids.push(i)
        }
    }
    Ok(json!({"ids":ids}))
}
pub fn imports(v: &Value) -> Result<Value> {
    let list = v.as_array().ok_or_else(invalid)?;
    check(list.len() <= 64)?;
    let mut imports = Vec::new();
    for row in list {
        check(matches!(engine(&row["engine"])?, "codex" | "claude") && row["added"].is_boolean())?;
        text(&row["id"], 128)?;
        text(&row["name"], 80)?;
        let mut item = api(row, false)?;
        for key in ["engine", "id", "name", "added"] {
            item[key] = row[key].clone()
        }
        imports.push(item);
    }
    Ok(json!({"imports":imports}))
}
fn timestamp(x: &Value) -> bool {
    x.as_u64().is_some_and(|i| i <= 9_007_199_254_740_991)
}
fn weekly(v: &Value) -> Result<Value> {
    let list = v.as_array().ok_or_else(invalid)?;
    check(list.len() <= 16)?;
    let mut windows = vec![];
    for row in list {
        if let Some(p) = row.get("provider") {
            text(p, 64)?;
        }
        check(
            timestamp(&row["observedAt"])
                && row.get("resetsAt").is_none_or(timestamp)
                && row["usedPercent"]
                    .as_f64()
                    .is_some_and(|p| (0.0..=100.0).contains(&p)),
        )?;
        windows.push(fields(
            row,
            &["observedAt", "usedPercent", "resetsAt", "provider"],
        ));
    }
    Ok(Value::Array(windows))
}
pub fn account(dev: &str, v: &Value) -> Result<Value> {
    id(&v["id"])?;
    account_engine(&v["engine"])?;
    text(&v["name"], 80)?;
    text(&v["continuationKey"], 4200)?;
    string(&v["dirLabel"], 0, 4096)?;
    check(matches!(
        v["status"].as_str(),
        Some("ok" | "unknown" | "unauth" | "missing" | "conflict")
    ))?;
    for key in ["builtIn", "isDefault", "sharedHome"] {
        check(v[key].is_boolean())?
    }
    let mut a = fields(
        v,
        &[
            "id",
            "engine",
            "name",
            "builtIn",
            "isDefault",
            "sharedHome",
            "continuationKey",
            "dirLabel",
            "status",
        ],
    );
    a["deviceId"] = json!(dev);
    if let Some(x) = v.get("team") {
        check(x.is_boolean())?;
        if x == true {
            a["team"] = json!(true)
        }
    }
    if let Some(x) = v.get("statusDetail") {
        a["statusDetail"] = json!(string(x, 0, 500)?)
    }
    if let Some(x) = v.get("weekly") {
        a["weekly"] = weekly(x)?
    }
    if let Some(x) = v.get("api") {
        a["api"] = api(x, false)?
    }
    if let Some(x) = v.get("agyPool") {
        check(a["engine"] == "agy" && a.get("api").is_none())?;
        a["agyPool"] = agy_pool(x, false)?
    }
    Ok(a)
}
pub fn cached(dev: &str, mut row: Value) -> Result<Value> {
    if let Some(v) = row.get("api")
        && api(v, false).is_err()
    {
        row.as_object_mut().ok_or_else(invalid)?.remove("api");
    }
    if let Some(v) = row.get("agyPool")
        && agy_pool(v, false).is_err()
    {
        row.as_object_mut().ok_or_else(invalid)?.remove("agyPool");
    }
    if let Some(v) = row.get_mut("weekly")
        && let Some(a) = v.as_array_mut()
    {
        a.retain(|w| weekly(&json!([w])).is_ok());
        a.truncate(16);
        if a.is_empty() {
            row.as_object_mut().ok_or_else(invalid)?.remove("weekly");
        }
    }
    account(dev, &row)
}
pub fn snapshot(dev: &str, v: &Value) -> Result<Vec<Value>> {
    let list = v.as_array().ok_or_else(invalid)?;
    check(list.len() <= 128)?;
    let mut seen = HashSet::new();
    list.iter()
        .map(|row| {
            check(seen.insert(id(&row["id"])?))?;
            account(dev, row)
        })
        .collect()
}
pub fn start(v: &Value) -> Result<Value> {
    text(&v["flowId"], 128)?;
    id(&v["accountId"])?;
    check(matches!(
        v["method"].as_str(),
        Some("device" | "browser" | "oauth" | "apikey")
    ))?;
    if let Some(t) = v.get("claudeType") {
        check(t == "sub" || t == "console")?
    }
    Ok(fields(v, &["flowId", "accountId", "method", "claudeType"]))
}

pub fn terminal(v: &Value) -> bool {
    matches!(
        v["phase"].as_str(),
        Some("succeeded" | "failed" | "cancelled")
    )
}
/// Keep only public challenge fields. Never forward the device's free-form
/// diagnostics, submitted code, API key or the post-login callback URL.
pub fn flow(dev: &str, v: &Value) -> Result<Value> {
    let mut f = fields(&start(v)?, &["flowId", "accountId", "method"]);
    account_engine(&v["engine"])?;
    let phase = text(&v["phase"], 16)?;
    check(
        terminal(v)
            || matches!(
                phase,
                "starting" | "device_code" | "browser" | "code_input" | "submitting"
            ),
    )?;
    check(timestamp(&v["updatedAt"]))?;
    f["deviceId"] = json!(dev);
    for key in ["phase", "engine", "updatedAt"] {
        if let Some(x) = v.get(key) {
            f[key] = x.clone()
        }
    }
    if matches!(phase, "device_code" | "browser" | "code_input")
        && let Some(x) = v.get("url")
    {
        let url = Url::parse(text(x, 16384)?).map_err(|_| invalid())?;
        check(
            url.scheme() == "https"
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none()
                && url.port().is_none()
                && matches!(
                    url.host_str(),
                    Some(
                        "claude.ai"
                            | "claude.com"
                            | "console.anthropic.com"
                            | "platform.claude.com"
                            | "anthropic.com"
                            | "auth.openai.com"
                            | "chatgpt.com"
                            | "accounts.google.com"
                            | "antigravity.google"
                    )
                )
                && url
                    .query_pairs()
                    .all(|(key, value)| match key.to_ascii_lowercase().as_str() {
                        "code" => value == "true",
                        "access_token" | "refresh_token" | "id_token" | "api_key" | "token"
                        | "key" | "client_secret" | "code_verifier" => false,
                        _ => true,
                    }),
        )?;
        f["url"] = x.clone();
    }
    if phase == "device_code" && v["method"] != "device" {
        return Err(invalid());
    }
    if phase == "device_code"
        && let Some(x) = v.get("userCode")
    {
        f["userCode"] = json!(text(x, 256)?)
    }
    let error = match v["errorCode"].as_str() {
        Some("device_code_disabled") => Some(("device_code_disabled", "当前账号未开启设备码登录")),
        Some("expired") => Some(("expired", "登录已超时，请重试")),
        Some("invalid_code") => Some(("invalid_code", "授权码无效或已过期")),
        Some("invalid_key") => Some(("invalid_key", "API Key 无效")),
        Some("timeout") => Some(("timeout", "登录超时，请检查网络后重试")),
        Some("failed") => Some(("failed", "登录失败，请重试")),
        _ if phase == "failed" => Some(("failed", "登录失败，请重试")),
        _ => None,
    };
    if let Some((code, message)) = error {
        f["errorCode"] = json!(code);
        f["error"] = json!(message);
    }
    Ok(f)
}
