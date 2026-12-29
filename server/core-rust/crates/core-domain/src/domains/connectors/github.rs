//! GitHub connector assistant tool validation, REST API execution, and token scrubbing.
use super::{
    GITHUB, clipped,
    monitor::{self, failed as check_failed},
    provider::{Reply, Request, Transport},
};
use crate::{CoreError, Result, domains::todos::invalid};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use regex::Regex;
use ring::digest::{SHA256, digest};
use serde_json::{Map, Value, json};
use std::{
    collections::HashSet,
    sync::{
        LazyLock,
        atomic::{AtomicBool, Ordering},
    },
};

const WEBHOOK_EVENTS: &[&str] = &[
    "pull_request",
    "pull_request_review",
    "issue_comment",
    "check_suite",
];
const LOG_TAIL: usize = 16_000;

static TOKEN_LIKE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:gh[opsur]_[A-Za-z0-9]{16,}|github_pat_[A-Za-z0-9_]{16,})\b").unwrap()
});
static UUID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9a-fA-F-]{36}$").unwrap());

pub fn is_write_tool(tool: &str) -> bool {
    matches!(
        tool,
        "monitor.create"
            | "github.webhook.create"
            | "github.webhook.ping"
            | "github.comment"
            | "github.review"
            | "github.merge"
            | "github.issue.create"
    )
}

fn spec(tool: &str) -> Option<(&'static [&'static str], &'static [&'static str])> {
    Some(match tool {
        "monitor.list" => (&["repo", "botId"], &[]),
        "monitor.create" => (&["repo", "botId", "delivery"], &["repo"]),
        "monitor.deliveries" => (&["monitorId"], &["monitorId"]),
        "github.webhook.list" => (&["repo", "page"], &["repo"]),
        "github.webhook.create" => (
            &["repo", "monitorId", "events"],
            &["repo", "monitorId", "events"],
        ),
        "github.webhook.ping" => (&["repo", "hookId"], &["repo", "hookId"]),
        "github.me" => (&[], &[]),
        "github.repos" => (&["page"], &[]),
        "github.pr.list" => (&["repo", "state", "page"], &["repo"]),
        "github.pr" => (&["repo", "number"], &["repo", "number"]),
        "github.pr.checks" => (&["repo", "number", "includeLogTail"], &["repo", "number"]),
        "github.issues.list" => (&["repo", "state", "page"], &["repo"]),
        "github.issue" => (&["repo", "number"], &["repo", "number"]),
        "github.notifications" => (&["page"], &[]),
        "github.actions.runs" => (&["repo", "branch", "page"], &["repo"]),
        "github.actions.log" => (&["repo", "jobId"], &["repo", "jobId"]),
        "github.search" => (&["query", "page"], &["query"]),
        "github.comment" => (&["repo", "number", "body"], &["repo", "number", "body"]),
        "github.review" => (
            &["repo", "number", "event", "body"],
            &["repo", "number", "event"],
        ),
        "github.merge" => (
            &["repo", "number", "mergeMethod"],
            &["repo", "number", "mergeMethod"],
        ),
        "github.issue.create" => (&["repo", "title", "body"], &["repo", "title"]),
        _ => return None,
    })
}

pub fn validate(tool: &str, args: &Value) -> Result<()> {
    let Some((allowed, required)) = spec(tool) else {
        return Err(invalid("GitHub 工具或参数无效"));
    };
    let obj = args
        .as_object()
        .ok_or_else(|| invalid("GitHub 工具或参数无效"))?;
    if obj.keys().any(|k| !allowed.contains(&k.as_str())) {
        return Err(invalid("GitHub 工具或参数无效"));
    }
    if required
        .iter()
        .any(|k| obj.get(*k).is_none_or(Value::is_null))
    {
        return Err(invalid("GitHub 工具缺少必填参数"));
    }
    for field in ["monitorId", "botId"] {
        if let Some(v) = obj.get(field).filter(|v| !v.is_null()) {
            let s = v.as_str().ok_or_else(|| invalid("标识无效"))?;
            if s.is_empty()
                || s.len() > 100
                || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            {
                return Err(invalid("标识无效"));
            }
        }
    }
    if let Some(v) = obj.get("delivery").filter(|v| !v.is_null())
        && !matches!(v.as_str(), Some("notify" | "task"))
    {
        return Err(invalid("投递方式无效"));
    }
    if let Some(v) = obj.get("events").filter(|v| !v.is_null()) {
        let arr = v.as_array().ok_or_else(|| invalid("Webhook 事件无效"))?;
        if arr.is_empty() || arr.len() > WEBHOOK_EVENTS.len() {
            return Err(invalid("Webhook 事件无效"));
        }
        let mut seen = HashSet::new();
        for ev in arr {
            let s = ev.as_str().ok_or_else(|| invalid("Webhook 事件无效"))?;
            if !WEBHOOK_EVENTS.contains(&s) || !seen.insert(s) {
                return Err(invalid("Webhook 事件无效"));
            }
        }
    }
    if let Some(v) = obj.get("repo").filter(|v| !v.is_null()) {
        let s = v
            .as_str()
            .ok_or_else(|| invalid("仓库格式须为 owner/name"))?;
        if !monitor::repo_name(s) {
            return Err(invalid("仓库格式须为 owner/name"));
        }
    }
    for (field, max, msg) in [
        ("number", 999_999_999_999_i64, "编号无效"),
        ("hookId", 999_999_999_999_i64, "Webhook 编号无效"),
        ("jobId", 999_999_999_999_i64, "Job 编号无效"),
        ("page", 100_i64, "页码无效"),
    ] {
        if let Some(v) = obj.get(field).filter(|v| !v.is_null()) {
            let n = v.as_i64().ok_or_else(|| invalid(msg))?;
            if !(1..=max).contains(&n) {
                return Err(invalid(msg));
            }
        }
    }
    for (field, max, label) in [
        ("body", 16_000_usize, "内容无效或过长"),
        ("title", 200_usize, "标题无效或过长"),
        ("branch", 250_usize, "分支无效或过长"),
        ("query", 256_usize, "搜索条件无效或过长"),
    ] {
        if let Some(v) = obj.get(field).filter(|v| !v.is_null()) {
            let s = v.as_str().ok_or_else(|| invalid(label))?;
            if s.encode_utf16().count() > max {
                return Err(invalid(label));
            }
        }
    }
    if let Some(v) = obj.get("state").filter(|v| !v.is_null())
        && !matches!(v.as_str(), Some("open" | "closed" | "all"))
    {
        return Err(invalid("状态无效"));
    }
    if let Some(v) = obj.get("event").filter(|v| !v.is_null())
        && !matches!(v.as_str(), Some("APPROVE" | "REQUEST_CHANGES" | "COMMENT"))
    {
        return Err(invalid("评审类型无效"));
    }
    if let Some(v) = obj.get("mergeMethod").filter(|v| !v.is_null())
        && !matches!(v.as_str(), Some("merge" | "squash" | "rebase"))
    {
        return Err(invalid("合并方式无效"));
    }
    if let Some(v) = obj.get("includeLogTail").filter(|v| !v.is_null())
        && !v.is_boolean()
    {
        return Err(invalid("includeLogTail 须为布尔值"));
    }
    Ok(())
}

pub fn scrub_text(s: &str, token: &str) -> String {
    let without = if token.is_empty() {
        s.to_owned()
    } else {
        s.replace(token, "[redacted]")
    };
    TOKEN_LIKE.replace_all(&without, "[token]").into_owned()
}

pub fn scrub_value(value: Value, token: &str) -> Value {
    match value {
        Value::String(s) => Value::String(scrub_text(&s, token)),
        Value::Array(items) => {
            Value::Array(items.into_iter().map(|v| scrub_value(v, token)).collect())
        }
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(scrub_text(&k, token), scrub_value(v, token));
            }
            Value::Object(out)
        }
        other => other,
    }
}

fn enc(s: &str) -> String {
    utf8_percent_encode(s, NON_ALPHANUMERIC).to_string()
}

fn repo_path(repo: &str) -> String {
    repo.split('/').map(enc).collect::<Vec<_>>().join("/")
}

fn user_ref(v: &Value) -> Value {
    if v.is_object() {
        json!({"login": clipped(&v["login"], 100), "type": clipped(&v["type"], 40)})
    } else {
        Value::Null
    }
}

fn repo_ref(v: &Value) -> Value {
    if v.is_object() {
        json!({"fullName": clipped(&v["full_name"], 250)})
    } else {
        Value::Null
    }
}

fn items(v: &Value) -> Vec<&Value> {
    v.as_array()
        .map(|a| a.iter().filter(|entry| entry.is_object()).collect())
        .unwrap_or_default()
}

fn paged<F>(entries: Vec<&Value>, limit: usize, map: F) -> Value
where
    F: Fn(&Value) -> Value,
{
    let truncated = entries.len() > limit;
    let mapped: Vec<Value> = entries.into_iter().take(limit).map(map).collect();
    json!({"items": mapped, "truncated": truncated})
}

fn build_request(method: &'static str, path: &str, token: &str, body: Value) -> Request {
    let mut headers = json!({
        "Authorization": format!("Bearer {token}"),
        "Accept": "application/vnd.github+json",
        "X-GitHub-Api-Version": "2022-11-28",
    });
    if !body.is_null() {
        headers["Content-Type"] = json!("application/json");
    }
    Request {
        method,
        url: format!("{GITHUB}{path}"),
        headers,
        body,
        limit: 2_000_000,
    }
}

fn map_reply(reply: Reply, is_write: bool) -> Result<Value> {
    match reply.status {
        200..=299 => Ok(reply.body),
        401 => Err(invalid("GitHub 授权已失效，请重新连接")),
        404 => Err(invalid("GitHub 上没有这个资源")),
        422 => Err(invalid("GitHub 拒绝了这个操作（参数或当前状态不允许）")),
        403 | 429 => Err(invalid("GitHub 拒绝了这个请求（权限不足或请求过于频繁）")),
        408 | 500..=599 if is_write => Err(CoreError::UnknownEffect),
        _ => Err(invalid("GitHub 请求失败，请稍后重试")),
    }
}

async fn send(
    t: &dyn Transport,
    method: &'static str,
    path: &str,
    token: &str,
    body: Value,
    dispatched: &AtomicBool,
) -> Result<Value> {
    let req = build_request(method, path, token, body);
    let is_write = method != "GET";
    if is_write {
        dispatched.store(true, Ordering::SeqCst);
    }
    let reply = t.request(req).await?;
    map_reply(reply, is_write)
}

fn tail_log(raw: String) -> Value {
    let mut count = 0usize;
    let total = raw.chars().count();
    if total > LOG_TAIL {
        let skip = total - LOG_TAIL;
        let tail: String = raw
            .chars()
            .filter(|_| {
                count += 1;
                count > skip
            })
            .collect();
        json!({"text": tail, "truncated": true})
    } else {
        json!({"text": raw, "truncated": false})
    }
}

async fn pr_checks(
    t: &dyn Transport,
    repo: &str,
    number: i64,
    include_log_tail: bool,
    token: &str,
    dispatched: &AtomicBool,
) -> Result<Value> {
    let rp = repo_path(repo);
    let pr = send(
        t,
        "GET",
        &format!("/repos/{rp}/pulls/{number}"),
        token,
        Value::Null,
        dispatched,
    )
    .await?;
    let head = clipped(&pr["head"]["sha"], 100);
    if head.len() != 40 || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid("GitHub 返回的 PR 数据无效"));
    }
    let mut identities: Vec<String> = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    let mut checks: Vec<Value> = Vec::new();
    let mut pending = false;
    let mut count = 0usize;
    let mut log_job_id = 0i64;
    let mut log_name = String::new();
    let mut check_total: Option<usize> = None;
    let mut seen_runs = HashSet::new();
    for page in 1..=10 {
        let resp = send(
            t,
            "GET",
            &format!("/repos/{rp}/commits/{head}/check-runs?per_page=100&page={page}"),
            token,
            Value::Null,
            dispatched,
        )
        .await?;
        let total = resp["total_count"]
            .as_u64()
            .filter(|n| *n <= 1000)
            .ok_or_else(|| invalid("GitHub 返回的检查结果不完整"))? as usize;
        if check_total.replace(total).is_some_and(|prev| prev != total) {
            return Err(invalid("GitHub 返回的检查结果不完整"));
        }
        let runs = items(&resp["check_runs"]);
        for run in &runs {
            let id = run["id"]
                .as_i64()
                .filter(|n| *n > 0)
                .ok_or_else(|| invalid("GitHub 返回的检查结果不完整"))?;
            if !seen_runs.insert(id) {
                return Err(invalid("GitHub 返回的检查结果不完整"));
            }
            let name = clipped(&run["name"], 200);
            let status = clipped(&run["status"], 40);
            let conclusion = clipped(&run["conclusion"], 40);
            identities.push(format!("run:{id}:\"{name}\":\"{status}\":\"{conclusion}\""));
            count += 1;
            if name.is_empty() || status != "completed" || conclusion.is_empty() {
                pending = true;
                continue;
            }
            checks.push(json!({"name": name, "state": conclusion}));
            if check_failed(&conclusion) {
                failures.push(name.clone());
                if log_job_id == 0 {
                    log_job_id = id;
                    log_name = name;
                }
            }
        }
        if count > total {
            return Err(invalid("GitHub 返回的检查结果不完整"));
        }
        if count == total {
            break;
        }
        if runs.is_empty() || page == 10 {
            return Err(invalid("GitHub 返回的检查结果不完整"));
        }
    }

    let status_resp = send(
        t,
        "GET",
        &format!("/repos/{rp}/commits/{head}/status?per_page=100"),
        token,
        Value::Null,
        dispatched,
    )
    .await?;
    let status_total = status_resp["total_count"]
        .as_u64()
        .filter(|n| *n <= 1000)
        .ok_or_else(|| invalid("GitHub 返回的状态检查不完整"))? as usize;
    let mut statuses: Vec<Value> = Vec::new();
    let mut seen_statuses = HashSet::new();
    for entry in items(&status_resp["statuses"]) {
        let context = clipped(&entry["context"], 200);
        let state = clipped(&entry["state"], 40);
        if context.is_empty() || !seen_statuses.insert(context.clone()) {
            return Err(invalid("GitHub 返回的状态检查不完整"));
        }
        identities.push(format!("status:\"{context}\":\"{state}\""));
        statuses.push(json!({"context": context, "state": state}));
        match state.as_str() {
            "failure" | "error" => failures.push(context),
            "success" => {}
            _ => pending = true,
        }
    }
    if statuses.len() > status_total {
        return Err(invalid("GitHub 返回的状态检查不完整"));
    }
    identities.sort();
    failures.sort();
    let mut fp_input = head.clone();
    fp_input.push('\0');
    fp_input.push_str(&identities.join("\0"));
    let fp_bytes = digest(&SHA256, fp_input.as_bytes());
    let fingerprint: String = fp_bytes
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let mut result = json!({
        "head": head,
        "pending": pending,
        "count": count + statuses.len(),
        "failures": failures,
        "checks": checks.into_iter().take(100).collect::<Vec<_>>(),
        "statuses": statuses.into_iter().take(100).collect::<Vec<_>>(),
        "fingerprint": fingerprint,
    });
    if include_log_tail
        && log_job_id > 0
        && let Ok(Some(raw)) = t
            .github_log(
                &format!("/repos/{rp}/actions/jobs/{log_job_id}/logs"),
                token,
            )
            .await
    {
        let mut tail = tail_log(raw);
        tail["job"] = json!(log_name);
        result["logTail"] = tail;
    }
    Ok(result)
}

/// Execute any of the 18 GitHub REST API assistant tools via the pinned transport.
/// Tokens are never logged and are scrubbed from the returned value.
pub async fn call(
    t: &dyn Transport,
    tool: &str,
    args: &Value,
    token: &str,
    origin: Option<&str>,
    webhook: Option<(&str, &str)>,
    dispatched: &AtomicBool,
) -> Result<Value> {
    validate(tool, args)?;
    let repo = args["repo"].as_str().unwrap_or("");
    let number = args["number"].as_i64().unwrap_or(0);
    let page = args["page"].as_i64().unwrap_or(1);
    let rp = if repo.is_empty() {
        String::new()
    } else {
        repo_path(repo)
    };
    let result = match tool {
        "github.webhook.list" => {
            let hooks = send(
                t,
                "GET",
                &format!("/repos/{rp}/hooks?per_page=50&page={page}"),
                token,
                Value::Null,
                dispatched,
            )
            .await?;
            let prefix = origin.and_then(|base| super::webhook_url(base, "").ok());
            let list = items(&hooks);
            let next_page = if list.len() == 50 {
                json!(page + 1)
            } else {
                Value::Null
            };
            let out: Vec<Value> = list
                .into_iter()
                .map(|hook| {
                    let url_str = hook["config"]["url"].as_str().unwrap_or("");
                    let monitor_id = prefix
                        .as_deref()
                        .and_then(|p| url_str.strip_prefix(p))
                        .filter(|id| UUID_RE.is_match(id));
                    let mut entry = json!({
                        "hookId": hook["id"],
                        "active": hook["active"] == true,
                        "events": hook["events"],
                    });
                    if let Some(mid) = monitor_id {
                        entry["monitorId"] = json!(mid);
                    }
                    entry
                })
                .collect();
            json!({"items": out, "nextPage": next_page})
        }
        "github.webhook.create" => {
            let (url, secret) =
                webhook.ok_or_else(|| invalid("监视未启用 Webhook 或未绑定该连接器及仓库"))?;
            let hook = send(
                t,
                "POST",
                &format!("/repos/{rp}/hooks"),
                token,
                json!({
                    "name": "web",
                    "active": true,
                    "events": args["events"],
                    "config": {"url": url, "content_type": "json", "secret": secret},
                }),
                dispatched,
            )
            .await?;
            let hook_id = hook["id"].as_i64().ok_or(CoreError::UnknownEffect)?;
            json!({"hookId": hook_id})
        }
        "github.webhook.ping" => {
            let hook_id = args["hookId"]
                .as_i64()
                .ok_or_else(|| invalid("Webhook 编号无效"))?;
            send(
                t,
                "POST",
                &format!("/repos/{rp}/hooks/{hook_id}/pings"),
                token,
                Value::Null,
                dispatched,
            )
            .await?;
            json!({"requested": true, "hookId": hook_id})
        }
        "github.me" => {
            let user = send(t, "GET", "/user", token, Value::Null, dispatched).await?;
            json!({
                "login": clipped(&user["login"], 100),
                "name": clipped(&user["name"], 200),
                "htmlUrl": clipped(&user["html_url"], 300),
            })
        }
        "github.repos" => {
            let resp = send(
                t,
                "GET",
                &format!("/user/repos?per_page=50&sort=pushed&page={page}"),
                token,
                Value::Null,
                dispatched,
            )
            .await?;
            paged(items(&resp), 50, |e| {
                json!({
                    "fullName": clipped(&e["full_name"], 250),
                    "private": e["private"] == true,
                    "defaultBranch": clipped(&e["default_branch"], 200),
                    "pushedAt": clipped(&e["pushed_at"], 40),
                    "htmlUrl": clipped(&e["html_url"], 300),
                })
            })
        }
        "github.pr.list" => {
            let state = args["state"].as_str().unwrap_or("open");
            let resp = send(
                t,
                "GET",
                &format!(
                    "/repos/{rp}/pulls?state={}&per_page=20&page={page}",
                    enc(state)
                ),
                token,
                Value::Null,
                dispatched,
            )
            .await?;
            paged(items(&resp), 20, |e| {
                json!({
                    "number": e["number"],
                    "title": clipped(&e["title"], 300),
                    "state": clipped(&e["state"], 20),
                    "draft": e["draft"] == true,
                    "user": user_ref(&e["user"]),
                    "head": if e["head"].is_object() {
                        json!({"ref": clipped(&e["head"]["ref"], 250), "sha": clipped(&e["head"]["sha"], 100)})
                    } else {
                        Value::Null
                    },
                    "base": if e["base"].is_object() {
                        json!(clipped(&e["base"]["ref"], 250))
                    } else {
                        Value::Null
                    },
                    "updatedAt": clipped(&e["updated_at"], 40),
                    "htmlUrl": clipped(&e["html_url"], 300),
                })
            })
        }
        "github.pr" => {
            let e = send(
                t,
                "GET",
                &format!("/repos/{rp}/pulls/{number}"),
                token,
                Value::Null,
                dispatched,
            )
            .await?;
            let reviewers: Vec<String> = items(&e["requested_reviewers"])
                .into_iter()
                .take(20)
                .map(|r| clipped(&r["login"], 100))
                .collect();
            json!({
                "number": e["number"],
                "title": clipped(&e["title"], 300),
                "state": clipped(&e["state"], 20),
                "draft": e["draft"] == true,
                "body": clipped(&e["body"], 2000),
                "user": user_ref(&e["user"]),
                "head": if e["head"].is_object() {
                    json!({"ref": clipped(&e["head"]["ref"], 250), "sha": clipped(&e["head"]["sha"], 100)})
                } else {
                    Value::Null
                },
                "base": if e["base"].is_object() {
                    json!(clipped(&e["base"]["ref"], 250))
                } else {
                    Value::Null
                },
                "mergeableState": clipped(&e["mergeable_state"], 40),
                "reviewers": reviewers,
                "additions": e["additions"],
                "deletions": e["deletions"],
                "changedFiles": e["changed_files"],
                "htmlUrl": clipped(&e["html_url"], 300),
                "createdAt": clipped(&e["created_at"], 40),
                "updatedAt": clipped(&e["updated_at"], 40),
            })
        }
        "github.pr.checks" => {
            pr_checks(
                t,
                repo,
                number,
                args["includeLogTail"] == true,
                token,
                dispatched,
            )
            .await?
        }
        "github.issues.list" => {
            let state = args["state"].as_str().unwrap_or("open");
            let resp = send(
                t,
                "GET",
                &format!(
                    "/repos/{rp}/issues?state={}&per_page=20&page={page}",
                    enc(state)
                ),
                token,
                Value::Null,
                dispatched,
            )
            .await?;
            let issues: Vec<&Value> = items(&resp)
                .into_iter()
                .filter(|e| e.get("pull_request").is_none_or(Value::is_null))
                .collect();
            paged(issues, 20, |e| {
                json!({
                    "number": e["number"],
                    "title": clipped(&e["title"], 300),
                    "state": clipped(&e["state"], 20),
                    "user": user_ref(&e["user"]),
                    "comments": e["comments"],
                    "updatedAt": clipped(&e["updated_at"], 40),
                    "htmlUrl": clipped(&e["html_url"], 300),
                })
            })
        }
        "github.issue" => {
            let e = send(
                t,
                "GET",
                &format!("/repos/{rp}/issues/{number}"),
                token,
                Value::Null,
                dispatched,
            )
            .await?;
            let labels: Vec<String> = items(&e["labels"])
                .into_iter()
                .take(20)
                .map(|l| clipped(&l["name"], 100))
                .collect();
            json!({
                "number": e["number"],
                "title": clipped(&e["title"], 300),
                "state": clipped(&e["state"], 20),
                "body": clipped(&e["body"], 8000),
                "user": user_ref(&e["user"]),
                "labels": labels,
                "comments": e["comments"],
                "htmlUrl": clipped(&e["html_url"], 300),
                "createdAt": clipped(&e["created_at"], 40),
                "updatedAt": clipped(&e["updated_at"], 40),
            })
        }
        "github.notifications" => {
            let resp = send(
                t,
                "GET",
                &format!("/notifications?per_page=50&page={page}"),
                token,
                Value::Null,
                dispatched,
            )
            .await?;
            let list: Vec<Value> = items(&resp)
                .into_iter()
                .take(50)
                .map(|e| {
                    json!({
                        "id": clipped(&e["id"], 100),
                        "reason": clipped(&e["reason"], 40),
                        "subject": if e["subject"].is_object() {
                            json!({"title": clipped(&e["subject"]["title"], 300), "type": clipped(&e["subject"]["type"], 60)})
                        } else {
                            Value::Null
                        },
                        "repo": repo_ref(&e["repository"]),
                        "updatedAt": clipped(&e["updated_at"], 40),
                    })
                })
                .collect();
            json!({"items": list})
        }
        "github.actions.runs" => {
            let branch = args["branch"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(|b| format!("&branch={}", enc(b)))
                .unwrap_or_default();
            let resp = send(
                t,
                "GET",
                &format!("/repos/{rp}/actions/runs?per_page=20&page={page}{branch}"),
                token,
                Value::Null,
                dispatched,
            )
            .await?;
            let runs: Vec<Value> = items(&resp["workflow_runs"])
                .into_iter()
                .take(20)
                .map(|e| {
                    json!({
                        "id": e["id"],
                        "name": clipped(&e["name"], 200),
                        "status": clipped(&e["status"], 40),
                        "conclusion": clipped(&e["conclusion"], 40),
                        "headBranch": clipped(&e["head_branch"], 250),
                        "headSha": clipped(&e["head_sha"], 100),
                        "event": clipped(&e["event"], 60),
                        "htmlUrl": clipped(&e["html_url"], 300),
                        "createdAt": clipped(&e["created_at"], 40),
                        "updatedAt": clipped(&e["updated_at"], 40),
                    })
                })
                .collect();
            let mut out = json!({"items": runs});
            if resp["total_count"].is_number() {
                out["totalCount"] = resp["total_count"].clone();
            }
            out
        }
        "github.actions.log" => {
            let job_id = args["jobId"]
                .as_i64()
                .ok_or_else(|| invalid("Job 编号无效"))?;
            match t
                .github_log(&format!("/repos/{rp}/actions/jobs/{job_id}/logs"), token)
                .await?
            {
                Some(raw) => tail_log(raw),
                None => {
                    json!({"error": "没有这个 job 的日志（它可能不是 Actions 运行，或日志已过期）"})
                }
            }
        }
        "github.search" => {
            let q = args["query"].as_str().unwrap_or("");
            let resp = send(
                t,
                "GET",
                &format!("/search/issues?q={}&per_page=20&page={page}", enc(q)),
                token,
                Value::Null,
                dispatched,
            )
            .await?;
            let list: Vec<Value> = items(&resp["items"])
                .into_iter()
                .take(20)
                .map(|e| {
                    let repo_name = e["repository_url"]
                        .as_str()
                        .and_then(|u| u.rsplit_once("/repos/").map(|(_, r)| r))
                        .map(|r| clipped(&json!(r), 250));
                    json!({
                        "number": e["number"],
                        "title": clipped(&e["title"], 300),
                        "state": clipped(&e["state"], 20),
                        "repo": repo_name,
                        "isPr": !e["pull_request"].is_null(),
                        "htmlUrl": clipped(&e["html_url"], 300),
                    })
                })
                .collect();
            let mut out = json!({"items": list});
            if resp["total_count"].is_number() {
                out["totalCount"] = resp["total_count"].clone();
            }
            out
        }
        "github.comment" => {
            let created = send(
                t,
                "POST",
                &format!("/repos/{rp}/issues/{number}/comments"),
                token,
                json!({"body": args["body"].as_str().unwrap_or("")}),
                dispatched,
            )
            .await?;
            if !created.is_object() {
                return Err(CoreError::UnknownEffect);
            }
            json!({"id": created["id"], "htmlUrl": clipped(&created["html_url"], 300)})
        }
        "github.review" => {
            let mut body = json!({"event": args["event"].as_str().unwrap_or("")});
            if let Some(text) = args["body"].as_str().filter(|s| !s.is_empty()) {
                body["body"] = json!(text);
            }
            let review = send(
                t,
                "POST",
                &format!("/repos/{rp}/pulls/{number}/reviews"),
                token,
                body,
                dispatched,
            )
            .await?;
            if !review.is_object() {
                return Err(CoreError::UnknownEffect);
            }
            json!({
                "id": review["id"],
                "state": clipped(&review["state"], 40),
                "htmlUrl": clipped(&review["html_url"], 300),
            })
        }
        "github.merge" => {
            let merged = send(
                t,
                "PUT",
                &format!("/repos/{rp}/pulls/{number}/merge"),
                token,
                json!({"merge_method": args["mergeMethod"].as_str().unwrap_or("merge")}),
                dispatched,
            )
            .await?;
            if !merged.is_object() {
                return Err(CoreError::UnknownEffect);
            }
            json!({
                "merged": merged["merged"] == true,
                "sha": clipped(&merged["sha"], 100),
                "message": clipped(&merged["message"], 300),
            })
        }
        "github.issue.create" => {
            let mut body = json!({"title": args["title"].as_str().unwrap_or("")});
            if let Some(text) = args["body"].as_str().filter(|s| !s.is_empty()) {
                body["body"] = json!(text);
            }
            let created = send(
                t,
                "POST",
                &format!("/repos/{rp}/issues"),
                token,
                body,
                dispatched,
            )
            .await?;
            if !created.is_object() {
                return Err(CoreError::UnknownEffect);
            }
            json!({"number": created["number"], "htmlUrl": clipped(&created["html_url"], 300)})
        }
        _ => return Err(invalid("该工具需要 NexBot 监视上下文")),
    };
    Ok(scrub_value(result, token))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_arguments_and_scrubs_tokens() {
        assert!(validate("github.me", &json!({})).is_ok());
        assert!(validate("github.me", &json!({"extra": 1})).is_err());
        assert!(
            validate(
                "github.comment",
                &json!({"repo": "org/repo", "number": 1, "body": "ok"})
            )
            .is_ok()
        );
        assert!(
            validate(
                "github.comment",
                &json!({"repo": "../bad", "number": 1, "body": "ok"})
            )
            .is_err()
        );
        assert!(
            validate(
                "github.merge",
                &json!({"repo": "org/repo", "number": 2, "mergeMethod": "squash"})
            )
            .is_ok()
        );
        assert!(
            validate(
                "github.merge",
                &json!({"repo": "org/repo", "number": 2, "mergeMethod": "force"})
            )
            .is_err()
        );

        let token = "gho_fixturetoken0123456789abcd";
        let scrubbed = scrub_value(
            json!({"text": format!("bearer {token} and github_pat_0123456789abcdef0123")}),
            token,
        );
        let s = scrubbed["text"].as_str().unwrap();
        assert!(!s.contains(token));
        assert!(!s.contains("github_pat_"));
        assert!(s.contains("[redacted]"));
        assert!(s.contains("[token]"));
    }

    #[test]
    fn write_5xx_maps_to_unknown_effect_while_read_5xx_keeps_legacy_error() {
        let mk = |status| Reply {
            status,
            body: Value::Null,
            modified: String::new(),
        };
        for status in [408, 500, 502, 503, 504] {
            assert_eq!(map_reply(mk(status), true), Err(CoreError::UnknownEffect));
            assert!(matches!(
                map_reply(mk(status), false),
                Err(CoreError::Legacy { status: 400, .. })
            ));
        }
        for status in [401, 403, 404, 422, 429] {
            assert!(matches!(
                map_reply(mk(status), true),
                Err(CoreError::Legacy { status: 400, .. })
            ));
        }
    }

    #[test]
    fn signup_slot_monitor_uuid_is_accepted_by_github_tool_validators() {
        let base = uuid::Uuid::parse_str("12345678-9abc-4def-9123-456789abcdef").unwrap();
        let mid = crate::site::account::monitor_id_from_uuid(base, true, Some("0001")).unwrap();
        assert!(UUID_RE.is_match(&mid));
        assert!(
            validate(
                "github.webhook.create",
                &json!({"repo": "org/repo", "monitorId": mid, "events": ["pull_request"]})
            )
            .is_ok()
        );
        assert!(validate("monitor.deliveries", &json!({"monitorId": mid})).is_ok());
    }
}
