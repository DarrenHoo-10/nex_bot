use super::*;
use base64::engine::general_purpose::STANDARD;
use monitor::{Event, Scan};
use std::collections::HashSet;

pub struct Request {
    pub method: &'static str,
    pub url: String,
    pub headers: Value,
    pub body: Value,
    pub limit: usize,
}
pub struct Reply {
    pub status: u16,
    pub body: Value,
    pub modified: String,
}
/// A multi-request probe rechecks the live operation before each send.
pub trait McpCheck: Send + Sync {
    fn before_send(&self) -> Pending<'_, ()>;
}

/// The destination policy applies with or without a bearer token.
pub struct McpCredentials<'a> {
    origin: url::Origin,
    token: &'a str,
    check: Option<&'a dyn McpCheck>,
}
impl<'a> McpCredentials<'a> {
    pub fn new(url: &str, token: &'a str) -> Result<Self> {
        Ok(Self {
            origin: Url::parse(url).map_err(|_| CoreError::Invalid)?.origin(),
            token,
            check: None,
        })
    }
    pub fn with_check(mut self, check: &'a dyn McpCheck) -> Self {
        self.check = Some(check);
        self
    }
    fn destination(&self, destination: &Url) -> Result<()> {
        if !matches!(destination.scheme(), "http" | "https")
            || destination.origin() != self.origin
            || destination.fragment().is_some()
            || !destination.username().is_empty()
            || destination.password().is_some()
        {
            return Err(CoreError::Forbidden);
        }
        Ok(())
    }
    pub fn endpoint(&self, base: &Url, data: &str) -> Result<Url> {
        self.destination(base)?;
        if data.is_empty() || data.len() > 4096 || data.chars().any(char::is_control) {
            return Err(CoreError::Invalid);
        }
        let endpoint = base.join(data).map_err(|_| CoreError::Invalid)?;
        self.destination(&endpoint)?;
        Ok(endpoint)
    }
    pub fn token_for(&self, destination: &Url) -> Result<&'a str> {
        self.destination(destination)?;
        Ok(self.token)
    }
    pub async fn before_send(&self) -> Result<()> {
        if let Some(check) = self.check {
            check.before_send().await?;
        }
        Ok(())
    }
}
pub struct McpCall<'a> {
    pub url: &'a str,
    pub transport: &'a str,
    pub credentials: McpCredentials<'a>,
    pub pinned: Vec<std::net::IpAddr>,
    pub tool: &'a str,
    pub arguments: Value,
    pub dispatched: &'a std::sync::atomic::AtomicBool,
}
/// One bounded exchange, no redirects, implicit retries, diagnostics or response logging.
/// The workspace sender revalidates the operation immediately before each request.
pub trait Transport: Send + Sync {
    fn request<'a>(&'a self, req: Request) -> Pending<'a, Reply>;
    fn resolve<'a>(&'a self, host: &'a str) -> Pending<'a, Vec<std::net::IpAddr>>;
    /// Never follow a redirect or use a proxy. Connect only to the supplied
    /// pinned IPs, retaining the URL host for HTTP and TLS. Resolve SSE
    /// endpoints through credentials.endpoint even for anonymous connections.
    /// Reuse those pins and call before_send for every request in the session.
    fn mcp<'a>(
        &'a self,
        url: &'a str,
        transport: &'a str,
        credentials: McpCredentials<'a>,
        pinned: Vec<std::net::IpAddr>,
    ) -> Pending<'a, Value>;
    /// Execute one MCP `tools/call` over an initialized session. Sets `dispatched`
    /// immediately before the `tools/call` request leaves the process so timeouts or
    /// disconnects afterwards are recorded as `UnknownEffect` and never auto-retried.
    fn mcp_call<'a>(&'a self, _call: McpCall<'a>) -> Pending<'a, Value> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
    /// Fetch a GitHub Actions job log (follows GitHub's single signed blob redirect
    /// without forwarding Authorization and enforces public HTTPS + 4MB limit).
    fn github_log<'a>(&'a self, _path: &'a str, _token: &'a str) -> Pending<'a, Option<String>> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
}
pub struct Task {
    pub operation: String,
    pub provider: String,
    pub args: Value,
    pub now: i64,
}
#[derive(Clone, serde::Serialize)]
pub enum Completion {
    Busy,
    Value(Value),
    Scan(Scan),
    Denied,
    Failed(&'static str),
    Unknown,
}
fn secret(v: &Value) -> Result<&str> {
    v.as_str()
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 8192
                && !s.chars().any(|c| c.is_whitespace() || c.is_control())
        })
        .ok_or(CoreError::Invalid)
}
fn request(method: &'static str, url: &str, body: Value, form: bool) -> Request {
    Request {
        method,
        url: url.into(),
        headers: json!({"Accept":"application/json","Content-Type":if form{"application/x-www-form-urlencoded"}else{"application/json"}}),
        body: if form {
            let text = url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(
                    body.as_object()
                        .into_iter()
                        .flat_map(|m| m.iter())
                        .map(|(k, v)| (k, v.as_str().unwrap_or(""))),
                )
                .finish();
            json!(text)
        } else {
            body
        },
        limit: 32000,
    }
}
pub(super) fn api(url: &str, token: &str) -> Request {
    let mut headers = json!({"Authorization":format!("Bearer {token}")});
    if url.starts_with(GITHUB) {
        headers["Accept"] = json!("application/vnd.github+json");
        headers["X-GitHub-Api-Version"] = json!("2022-11-28")
    }
    Request {
        method: "GET",
        url: url.into(),
        body: Value::Null,
        limit: 2000000,
        headers,
    }
}
async fn get(t: &dyn Transport, p: &str, token: &str) -> Result<Value> {
    let response = t.request(api(&format!("{GITHUB}{p}"), token)).await?;
    checked(response)
}
pub(super) fn checked(response: Reply) -> Result<Value> {
    match response.status {
        200..=299 => Ok(response.body),
        401 => Err(CoreError::Unauthorized),
        429 => Err(CoreError::RateLimited),
        404 => Err(CoreError::NotFound),
        _ => Err(CoreError::Invalid),
    }
}
async fn account(t: &dyn Transport, p: &str, token: &str) -> Result<String> {
    if p == "gmail" {
        let r = checked(t.request(api(&format!("{GMAIL}profile"), token)).await?)?;
        let s = text(&r["emailAddress"], 401)?;
        if !s
            .split_once('@')
            .is_some_and(|(a, b)| !a.is_empty() && !b.is_empty() && !b.contains('@'))
            || s.contains(['<', '>'])
            || s.chars().any(char::is_whitespace)
        {
            return Err(CoreError::Invalid);
        }
        return Ok(s.to_lowercase());
    }
    let v = get(t, "/user", token).await?;
    let s = text(&v["login"], 100)?;
    if !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(CoreError::Invalid);
    }
    Ok(s.into())
}
fn oauth_token(gmail: bool, r: Value, old: &Value, now: i64) -> Result<Value> {
    let access = secret(&r["access_token"])?;
    let scope = if r.get("scope").is_none() {
        clipped(&old["scope"], 4000)
    } else {
        clipped(&r["scope"], 4000)
    };
    let (refresh, ttl) = if gmail {
        if !scope.split_whitespace().any(|s| s == MAIL_SCOPE) {
            return Err(invalid("未授予邮件读取权限，请重新连接并允许读取邮件"));
        }
        if !r["token_type"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case("bearer"))
        {
            return Err(CoreError::Invalid);
        }
        let ttl = r["expires_in"]
            .as_i64()
            .filter(|n| (1..=86400).contains(n))
            .ok_or(CoreError::Invalid)?;
        (
            secret(r.get("refresh_token").unwrap_or(&old["refreshToken"]))?,
            ttl,
        )
    } else {
        let refresh = r
            .get("refresh_token")
            .or_else(|| {
                old.get("refreshToken")
                    .filter(|v| v.as_str().is_some_and(|s| !s.is_empty()))
            })
            .map(secret)
            .transpose()?
            .unwrap_or("");
        (
            refresh,
            r["expires_in"]
                .as_i64()
                .filter(|n| (1..=180 * 86400).contains(n))
                .unwrap_or(180 * 86400),
        )
    };
    Ok(json!({"accessToken":access,"refreshToken":refresh,"scope":scope,"expiresAt":now+ttl*1000}))
}
async fn perform(t: &dyn Transport, c: &Config, task: &Task) -> Result<Completion> {
    let p = task.provider.as_str();
    let gmail = p == "gmail";
    let v = &task.args;
    let old = &v["credential"];
    let now = task.now;
    let client = if gmail {
        c.google.as_ref()
    } else {
        c.github.as_ref()
    };
    let client_id = client
        .map(|config| config.id.as_str())
        .unwrap_or("178c6fc778ccc68e1d6a");
    let result = match task.operation.as_str() {
        "device_begin" => {
            let r = checked(
                t.request(request(
                    "POST",
                    "https://github.com/login/device/code",
                    json!({"client_id":client_id,"scope":GH_SCOPE}),
                    false,
                ))
                .await?,
            )?;
            let code = secret(&r["device_code"])?;
            let user = clipped(&r["user_code"], 20);
            if user.is_empty() || r["verification_uri"] != "https://github.com/login/device" {
                return Err(invalid("GitHub 返回的设备码信息无效，请重试"));
            }
            json!({"deviceCode":code,"userCode":user,"verificationUri":r["verification_uri"],"expiresAt":now+r["expires_in"].as_i64().filter(|n|(1..=3600).contains(n)).unwrap_or(900).min(900)*1000,"intervalMs":r["interval"].as_i64().filter(|n|*n>0).unwrap_or(5).clamp(1,900)*1000})
        }
        "exchange" | "refresh" | "device_poll" => {
            let polling = task.operation == "device_poll";
            let mut body = json!({"client_id":client_id});
            if polling {
                body["device_code"] = v["deviceCode"].clone();
                body["grant_type"] = json!("urn:ietf:params:oauth:grant-type:device_code")
            } else {
                body["client_secret"] = json!(client.ok_or(CoreError::MissingService)?.secret);
                if task.operation == "refresh" {
                    body["refresh_token"] = old["refreshToken"].clone();
                    body["grant_type"] = json!("refresh_token")
                } else {
                    body["code"] = v["code"].clone();
                    body["redirect_uri"] = v["redirect"].clone();
                    if gmail {
                        body["code_verifier"] = v["verifier"].clone();
                        body["grant_type"] = json!("authorization_code")
                    }
                }
            }
            let resp = t
                .request(request(
                    "POST",
                    if gmail {
                        "https://oauth2.googleapis.com/token"
                    } else {
                        "https://github.com/login/oauth/access_token"
                    },
                    body,
                    gmail,
                ))
                .await?;
            if polling
                && matches!(
                    resp.body["error"].as_str(),
                    Some("authorization_pending" | "slow_down")
                )
            {
                return Ok(Completion::Value(
                    json!({"pending":true,"slow":resp.body["error"]=="slow_down"}),
                ));
            }
            if matches!(resp.status, 200 | 400 | 401)
                && (resp.body["error"] == "invalid_grant"
                    || (!gmail
                        && task.operation == "refresh"
                        && resp.body["error"] == "bad_refresh_token"))
            {
                return Ok(Completion::Denied);
            }
            if resp.body["error"] == "access_denied" {
                return Ok(Completion::Failed("GitHub 授权未完成，请重试"));
            }
            if resp.body["error"] == "expired_token" {
                return Ok(Completion::Failed("设备码已过期，请重新连接"));
            }
            // A successful token exchange with no usable credential may
            // already have consumed the code or rotated the refresh token.
            let cred =
                oauth_token(gmail, checked(resp)?, old, now).map_err(|error| match error {
                    CoreError::Invalid => CoreError::UnknownEffect,
                    other => other,
                })?;
            if task.operation == "refresh" {
                json!({"credential":cred})
            } else {
                // A failed profile lookup does not undo the preceding
                // successful exchange. Never retry the single-use code.
                let name = account(t, p, secret(&cred["accessToken"])?)
                    .await
                    .map_err(|_| CoreError::UnknownEffect)?;
                json!({"credential":cred,"account":name})
            }
        }
        "revoke" => {
            let mut req = if gmail {
                request(
                    "POST",
                    "https://oauth2.googleapis.com/revoke",
                    json!({"token":old["refreshToken"]}),
                    true,
                )
            } else {
                let Some(client) = client else {
                    return Ok(Completion::Value(warning(p)));
                };
                let mut req = request(
                    "DELETE",
                    &format!(
                        "{GITHUB}/applications/{}/token",
                        crate::domains::external_bots::path(&client.id)
                    ),
                    json!({"access_token":old["accessToken"]}),
                    false,
                );
                req.headers["Authorization"] = json!(format!(
                    "Basic {}",
                    STANDARD.encode(format!("{}:{}", client.id, client.secret))
                ));
                req
            };
            if !gmail {
                req.headers["Accept"] = json!("application/vnd.github+json")
            }
            let res = t.request(req).await?;
            if (200..300).contains(&res.status)
                || (!gmail && res.status == 422)
                || (gmail && res.status == 400 && res.body["error"] == "invalid_token")
            {
                json!({"ok":true})
            } else {
                warning(p)
            }
        }
        "mail" if gmail => super::mail::read(t, task, c).await?,
        "test" if p == "mcp" => {
            let url = connector_url(&v["url"], c.allow_private)?;
            let pinned = connector_addresses(t, &url, c.allow_private).await?;
            let token = old.as_str().unwrap_or("");
            let mut items = t
                .mcp(
                    &url,
                    text(&v["transport"], 10)?,
                    McpCredentials::new(&url, token)?,
                    pinned,
                )
                .await?;
            if !token.is_empty() {
                // Redact before clipping descriptions to avoid exposing a token prefix.
                crate::domains::vault::Masks::redact_strings(&mut items, |s| {
                    s.replace(token, "[redacted]")
                });
            }
            let mut names = HashSet::new();
            let mut valid = vec![];
            for tool in items.as_array().ok_or(CoreError::Invalid)? {
                let name = text(&tool["name"], 200)?;
                if !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
                    || tool["inputSchema"]["type"] != "object"
                    || !names.insert(name)
                {
                    return Err(CoreError::Invalid);
                }
                let mut item = json!({"name":name,"description":clipped(&tool["description"],2000),"inputSchema":tool["inputSchema"]});
                for k in ["readOnlyHint", "destructiveHint"] {
                    if let Some(hint) = tool["annotations"][k].as_bool() {
                        item["annotations"][k] = json!(hint)
                    }
                }
                valid.push(item)
            }
            let all = json!(valid).to_string();
            if valid.len() > 200 || all.encode_utf16().count() > 256000 {
                return Err(CoreError::Invalid);
            }
            json!({"tools":valid})
        }
        "identify" if p == "github" => {
            json!({"account":account(t,p,secret(&old["accessToken"])?).await?})
        }
        "test" => {
            json!({"account":account(t,p,secret(&old["accessToken"])?).await?,"tools":tools(p)?})
        }
        "scan" => {
            return Ok(Completion::Scan(
                scan(
                    t,
                    secret(&old["accessToken"])?,
                    &v["monitor"],
                    v["state"].clone(),
                )
                .await?,
            ));
        }
        _ => return Err(CoreError::Invalid),
    };
    Ok(Completion::Value(result))
}
pub async fn execute(t: &dyn Transport, c: &Config, task: &Task) -> Completion {
    match perform(t, c, task).await {
        Ok(v) => v,
        Err(CoreError::Busy | CoreError::StaleFence) => Completion::Busy,
        Err(CoreError::Unauthorized) => Completion::Denied,
        Err(CoreError::NotFound) if task.provider == "gmail" && task.operation == "mail" => {
            Completion::Failed("未找到这封邮件")
        }
        Err(CoreError::RateLimited) if task.provider == "gmail" => {
            Completion::Failed("Gmail 请求过于频繁，请稍后重试")
        }
        Err(CoreError::UnknownEffect | CoreError::Timeout) => Completion::Unknown,
        Err(CoreError::RateLimited) => Completion::Failed("GitHub 请求过于频繁，请稍后重试"),
        Err(CoreError::Legacy {
            message: std::borrow::Cow::Borrowed(s),
            ..
        }) => Completion::Failed(s),
        Err(_) => Completion::Failed(match (task.operation.as_str(), task.provider.as_str()) {
            ("test", "mcp") => "连接失败，请检查服务地址、认证信息及 MCP 工具目录。",
            ("test", "github") => "GitHub 连接失败或配置已变化，请重试",
            ("test", _) => "Gmail 连接失败或配置已变化，请重试",
            ("scan", _) => "轮询失败",
            (_, p) => failure(p),
        }),
    }
}

async fn checks(
    t: &dyn Transport,
    token: &str,
    repo: &str,
    n: i64,
) -> Result<(String, bool, Vec<String>)> {
    let pr = get(t, &format!("/repos/{repo}/pulls/{n}"), token).await?;
    let sha = text(&pr["head"]["sha"], 100)?.to_owned();
    if !sha.bytes().all(|b| b.is_ascii_hexdigit()) || sha.len() < 7 {
        return Err(CoreError::Invalid);
    }
    let mut pending = false;
    let mut errors = vec![];
    let mut seen = HashSet::new();
    let mut expected = None;
    for page in 1..=10 {
        let v = get(
            t,
            &format!("/repos/{repo}/commits/{sha}/check-runs?per_page=100&page={page}"),
            token,
        )
        .await?;
        let total = v["total_count"]
            .as_u64()
            .filter(|n| *n <= 1000)
            .ok_or(CoreError::Invalid)? as usize;
        if expected.replace(total).is_some_and(|x| x != total) {
            return Err(CoreError::Invalid);
        }
        let list = v["check_runs"].as_array().ok_or(CoreError::Invalid)?;
        for run in list {
            let id = run["id"]
                .as_i64()
                .filter(|n| *n > 0)
                .ok_or(CoreError::Invalid)?;
            if !seen.insert(id) {
                return Err(CoreError::Invalid);
            }
            let name = clipped(&run["name"], 200);
            let end = run["conclusion"].as_str().unwrap_or("");
            if name.is_empty() || run["status"] != "completed" || end.is_empty() {
                pending = true
            } else if monitor::failed(end) {
                errors.push(name)
            }
        }
        if total == seen.len() {
            break;
        }
        if seen.len() > total || page == 10 || list.is_empty() {
            return Err(CoreError::Invalid);
        }
    }
    let status = get(
        t,
        &format!("/repos/{repo}/commits/{sha}/status?per_page=100"),
        token,
    )
    .await?;
    let total = status["total_count"]
        .as_u64()
        .filter(|n| *n <= 1000)
        .ok_or(CoreError::Invalid)?;
    let mut names = HashSet::new();
    for entry in status["statuses"].as_array().into_iter().flatten() {
        let name = clipped(&entry["context"], 200);
        if name.is_empty() || !names.insert(name.clone()) {
            return Err(CoreError::Invalid);
        }
        match entry["state"].as_str() {
            Some("failure" | "error") => errors.push(name),
            Some("success") => {}
            _ => pending = true,
        }
    }
    if names.len() as u64 > total {
        return Err(CoreError::Invalid);
    }
    errors.sort();
    Ok((sha, pending, errors))
}
async fn scan(t: &dyn Transport, token: &str, m: &Value, mut state: Value) -> Result<Scan> {
    if !state.is_object() {
        state = json!({})
    }
    for k in ["seenPrs", "ciFingerprints", "defaults"] {
        if !state[k].is_object() {
            state[k] = json!({})
        }
    }
    let login = account(t, "github", token).await?;
    let mut req = api("https://api.github.com/notifications?per_page=50", token);
    if let Some(s) = state["notificationsModified"]
        .as_str()
        .filter(|s| !s.is_empty() && !s.contains(['\r', '\n']))
    {
        req.headers["If-Modified-Since"] = json!(s)
    }
    let mut events = vec![];
    let mut clear = vec![];
    let reply = t.request(req).await?;
    if reply.status != 304 {
        state["notificationsModified"] = json!(prefix(&reply.modified, 200));
        for notice in checked(reply)?.as_array().into_iter().flatten().take(50) {
            let repo = clipped(&notice["repository"]["full_name"], 250);
            if !monitor::watched(m, &repo) {
                continue;
            }
            let title = clipped(&notice["subject"]["title"], 300);
            let url = clipped(&notice["subject"]["url"], 300);
            let kind = match notice["reason"].as_str() {
                Some("review_requested") => "review_requested",
                Some("mention" | "team_mention") => "mention",
                Some("author") => "author",
                Some("ci_activity") => {
                    let Ok(u) = Url::parse(&url) else { continue };
                    if u.origin().ascii_serialization() != GITHUB
                        || !u.path().starts_with("/repos/")
                    {
                        continue;
                    }
                    let detail = match get(t, u.path(), token).await {
                        Ok(v) => v,
                        Err(
                            e @ (CoreError::Busy | CoreError::StaleFence | CoreError::Unauthorized),
                        ) => return Err(e),
                        Err(_) => continue,
                    };
                    if !detail["conclusion"].as_str().is_some_and(monitor::failed)
                        && !detail["conclusions"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .any(monitor::failed)
                    {
                        continue;
                    }
                    "ci_failed"
                }
                _ => continue,
            };
            let shared = monitor::notification_id(kind, &repo, &url);
            events.push(
                Event::new(
                    kind,
                    &repo,
                    if url.is_empty() { &title } else { &url },
                    format!("{repo}：{title}"),
                )
                .alias(&repo, &shared),
            );
        }
    }
    let ci = m["ciMode"].as_str().unwrap_or("mine");
    for repo in monitor::repos(&m["repos"]) {
        if !monitor::watched(m, &repo) {
            continue;
        }
        let all = get(
            t,
            &format!("/repos/{repo}/pulls?state=open&per_page=50"),
            token,
        )
        .await?;
        let pulls = all.as_array().ok_or(CoreError::Invalid)?;
        let mut ids = vec![];
        if ci == "default_branch" && state["defaults"][&repo].is_null() {
            let meta = get(t, &format!("/repos/{repo}"), token).await?;
            state["defaults"][&repo] = json!(meta["default_branch"].as_str().unwrap_or("main"))
        }
        for pr in pulls.iter().take(50) {
            let Some(n) = pr["number"].as_i64().filter(|n| *n > 0) else {
                continue;
            };
            ids.push(n);
            let head = clipped(&pr["head"]["ref"], 250);
            let base = clipped(&pr["base"]["ref"], 250);
            let author = clipped(&pr["user"]["login"], 100);
            let title = clipped(&pr["title"], 300);
            if !monitor::ignored(&head, &m["ignoreBranches"])
                && !state["seenPrs"][&repo]
                    .as_array()
                    .is_some_and(|a| a.contains(&json!(n)))
            {
                events.push(
                    Event::new(
                        "pr_opened",
                        &repo,
                        &n.to_string(),
                        format!("{repo}：新 PR #{n} {title}（{author} → {base}）"),
                    )
                    .with_pr(n)
                    .alias(&repo, &n.to_string()),
                )
            }
            if ci == "off"
                || (ci == "default_branch" && state["defaults"][&repo] != base)
                || (ci == "mine"
                    && author != login
                    && !pr["requested_reviewers"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .take(20)
                        .any(|r| r["login"] == login))
            {
                continue;
            }
            let (_, pending, failures) = checks(t, token, &repo, n).await?;
            if pending {
                continue;
            }
            let key = format!("{repo}|{base}");
            if failures.is_empty() {
                if let Some(prev) = state["ciFingerprints"]
                    .as_object_mut()
                    .and_then(|m| m.remove(&key))
                    .and_then(|v| v.as_str().map(String::from))
                {
                    clear.push(prev)
                }
            } else {
                let event = Event::new(
                    "ci_failed",
                    &repo,
                    &format!("{base}|{}", failures.join(",")),
                    format!(
                        "{repo}（{base}）CI 失败：#{n} {title} —— {}",
                        failures.join("、")
                    ),
                );
                if state["ciFingerprints"][&key] != event.fingerprint {
                    state["ciFingerprints"][&key] = json!(event.fingerprint);
                    events.push(event)
                }
            }
        }
        state["seenPrs"][&repo] = json!(ids)
    }
    Ok(Scan {
        state,
        events,
        clear,
        login,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Mock(u16);
    impl Transport for Mock {
        fn request<'a>(&'a self, _: Request) -> Pending<'a, Reply> {
            Box::pin(async move {
                if self.0 == 0 {
                    return Err(CoreError::Busy);
                }
                Ok(Reply {
                    status: self.0,
                    body: if self.0 == 400 {
                        json!({"error":"bad_refresh_token"})
                    } else {
                        json!({"id":"id1","snippet":"id access-\"key\\string","payload":{"mimeType":"text/plain"}})
                    },
                    modified: String::new(),
                })
            })
        }
        fn resolve<'a>(&'a self, host: &'a str) -> Pending<'a, Vec<std::net::IpAddr>> {
            Box::pin(async move {
                Ok(vec![
                    "1.1.1.1".parse().expect("ip"),
                    match host {
                        "link.invalid" => "64:ff9b::a9fe:1234",
                        "local.invalid" => "::ffff:0.0.1.2",
                        "localhost" => "127.0.0.1",
                        _ => "8.8.8.8",
                    }
                    .parse()
                    .expect("ip"),
                ])
            })
        }
        fn mcp<'a>(
            &'a self,
            url: &'a str,
            _: &'a str,
            credentials: McpCredentials<'a>,
            _: Vec<std::net::IpAddr>,
        ) -> Pending<'a, Value> {
            Box::pin(async move {
                let origin = Url::parse(url).expect("base");
                assert!(
                    credentials
                        .token_for(
                            &origin
                                .join("https://other.example/endpoint")
                                .expect("other")
                        )
                        .is_err()
                );
                let token = credentials.token_for(&origin.join("/endpoint").expect("path"))?;
                Ok(
                    json!([{"name":"tool","description":token,"inputSchema":{"type":"object","properties":{"type":{"enum":[token,true,42]}}}}]),
                )
            })
        }
    }
    fn config() -> Config {
        Config {
            origin: "https://example.invalid".into(),
            google: None,
            github: None,
            allow_private: false,
        }
    }
    #[tokio::test]
    async fn github_rejection_is_definitive_and_omitted_refresh_keeps_the_last_value() {
        let prior = json!({"accessToken":"access-1","refreshToken":"rotate-1","scope":"repo"});
        let fresh = oauth_token(
            false,
            json!({"access_token":"access-2","expires_in":28800}),
            &prior,
            1,
        )
        .expect("refresh");
        assert_eq!(fresh["refreshToken"], "rotate-1");
        assert_eq!(fresh["expiresAt"], 28800001);
        let mut config = config();
        config.github = Some(Client {
            id: "test".into(),
            secret: "fixture".into(),
            redirect: None,
        });
        let task = Task {
            operation: "refresh".into(),
            provider: "github".into(),
            now: 1,
            args: json!({"credential":prior}),
        };
        assert!(matches!(
            execute(&Mock(400), &config, &task).await,
            Completion::Denied
        ));
        // Well-formed JSON without an access token on a successful POST.
        assert!(matches!(
            execute(&Mock(200), &config, &task).await,
            Completion::Unknown
        ));
    }
    fn mail() -> Task {
        Task {
            provider: "gmail".into(),
            operation: "mail".into(),
            now: 1,
            args: json!({"credential":{"accessToken":"access-\"key\\string","refreshToken":"id"},"tool":"gmail.read","parameters":{"messageId":"id1"}}),
        }
    }
    #[tokio::test]
    async fn provider_errors_distinguish_busy_denial_and_rate_limits() {
        for (status, message) in [
            (429, "Gmail 请求过于频繁，请稍后重试"),
            (404, "未找到这封邮件"),
        ] {
            assert!(
                matches!(execute(&Mock(status),&config(),&mail()).await,Completion::Failed(s) if s==message)
            )
        }
        assert!(matches!(
            execute(&Mock(0), &config(), &mail()).await,
            Completion::Busy
        ));
        assert!(matches!(
            execute(&Mock(401), &config(), &mail()).await,
            Completion::Denied
        ));
    }
    #[tokio::test]
    async fn redact_escaped_secrets_in_values_only() {
        let Completion::Value(mail) = execute(&Mock(200), &config(), &mail()).await else {
            panic!("read")
        };
        assert_eq!(mail["snippet"], "[redacted] [redacted]");
        assert!(mail.get("id").is_some());
        for token in ["escaped-\"key\\string", "type"] {
            let task = Task {
                provider: "mcp".into(),
                operation: "test".into(),
                now: 1,
                args: json!({"credential":token,"transport":"sse","url":"https://public.example/path"}),
            };
            let Completion::Value(v) = execute(&Mock(200), &config(), &task).await else {
                panic!("tools")
            };
            assert_eq!(v["tools"][0]["description"], "[redacted]");
            let schema = &v["tools"][0]["inputSchema"];
            assert_eq!(schema["type"], "object");
            assert_eq!(
                schema["properties"]["type"]["enum"],
                json!(["[redacted]", true, 42])
            );
        }
    }
    #[tokio::test]
    async fn private_addresses_and_dns_keep_local_hosts_but_reject_unsafe_ranges() {
        for host in [
            "0.1.2.3",
            "169.254.1.1",
            "[::]",
            "[febf::2]",
            "[::ffff:0.1.2.3]",
            "[64:ff9b::1:2]",
            "[64:ff9b::a9fe:102]",
        ] {
            assert!(
                connector_url(&json!(format!("https://{host}/")), true).is_err(),
                "{host}"
            );
        }
        for host in ["link.invalid", "local.invalid"] {
            assert!(
                connector_addresses(&Mock(200), &format!("https://{host}/"), true)
                    .await
                    .is_err()
            );
        }
        for host in ["localhost", "127.0.0.1", "192.168.1.1", "10.0.0.1", "[::1]"] {
            let url = connector_url(&json!(format!("http://{host}/")), true).expect("local URL");
            assert!(
                !connector_addresses(&Mock(200), &url, true)
                    .await
                    .expect("local DNS")
                    .is_empty()
            );
        }
    }
    #[test]
    fn anonymous_endpoints_require_the_same_protocol_host_and_port() {
        let origin = Url::parse("https://check.example/sse").expect("base");
        for token in ["", "fixture-key"] {
            let auth = McpCredentials::new(origin.as_str(), token).expect("guard");
            for bad in [
                "//other.example/messages",
                "http://check.example/messages",
                "https://check.example:444/messages",
                "https://name@check.example/messages",
                "/messages#fragment",
                "",
            ] {
                assert!(auth.endpoint(&origin, bad).is_err(), "{bad}");
            }
            let good = auth
                .endpoint(&origin, "/messages?session=abc")
                .expect("same origin");
            assert_eq!(good.as_str(), "https://check.example/messages?session=abc");
            assert_eq!(auth.token_for(&good).expect("guard"), token);
        }
    }
    #[test]
    fn private_mode_still_rejects_mapped_link_local_and_unspecified() {
        for ip in ["::ffff:169.254.10.11", "::ffff:0.0.0.0", "fe80::1", "::"] {
            assert!(connector_url(&json!(format!("https://[{ip}]/")), true).is_err());
        }
    }
}
