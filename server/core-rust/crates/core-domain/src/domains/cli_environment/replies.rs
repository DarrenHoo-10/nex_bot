use super::*;
use std::collections::{HashMap, HashSet};
fn array(v: &Value, limit: usize) -> Result<&Vec<Value>> {
    v.as_array()
        .filter(|a| a.len() <= limit)
        .ok_or_else(invalid)
}
fn branch(v: &Value) -> bool {
    v.as_str().is_some_and(|s| {
        token(s, "/", 120)
            && !s.contains("..")
            && !s.contains("//")
            && !s.ends_with(['.', '/'])
            && !s.ends_with(".lock")
    })
}
const LEGACY_WORKTREE_LIMIT: usize = 200;
const WORKTREE_LIMIT: usize = 1000;

pub fn aliases(mut rows: Vec<Value>, live: &Value, truncated: bool) -> Value {
    if let Some(trees) = live.as_array() {
        let incomplete =
            truncated || trees.len() == LEGACY_WORKTREE_LIMIT || trees.len() >= WORKTREE_LIMIT;
        let map = trees
            .iter()
            .filter_map(|t| Some((path_key(t["path"].as_str()?), t)))
            .collect::<HashMap<_, _>>();
        for r in &mut rows {
            if let Some(t) = map.get(&path_key(r["path"].as_str().unwrap_or(""))) {
                if t["branch"].as_str().is_some_and(|s| !s.is_empty()) {
                    r["branch"] = t["branch"].clone()
                }
            } else if !incomplete {
                r["stale"] = json!(true)
            }
        }
        rows.sort_by_key(|r| r["stale"] == true);
    }
    Value::Array(rows)
}
fn branches(v: &Value) -> Result<Value> {
    check(v["git"].is_boolean())?;
    let mut seen = HashSet::new();
    let branches = array(&v["branches"], 200)?
        .iter()
        .filter(|b| branch(b) && seen.insert(b.as_str()))
        .collect::<Vec<_>>();
    let mut out = json!({"git":v["git"],"branches":branches});
    if branch(&v["current"]) {
        out["current"] = v["current"].clone()
    }
    if v["dirty"] == true {
        out["dirty"] = json!(true)
    }
    if v["worktrees"].is_array() {
        let mut list = vec![];
        for t in array(&v["worktrees"], WORKTREE_LIMIT)? {
            if absolute(&t["path"]).is_err() {
                continue;
            }
            if let Some(b) = t.get("branch") {
                text(b, 300)?;
            }
            list.push(fields(t, &["path", "branch"]))
        }
        out["worktrees"] = Value::Array(list)
    }
    if v["worktreesTruncated"] == true {
        out["worktreesTruncated"] = json!(true)
    }
    Ok(out)
}
fn models(v: &Value) -> Result<Value> {
    let mut models = vec![];
    let mut seen = HashSet::new();
    let valid = |i: &Value| i.as_str().is_some_and(|s| token(s, "@:/[]", 200));
    for row in array(&v["models"], 200)? {
        if !valid(&row["id"]) || !seen.insert(row["id"].as_str()) {
            continue;
        }
        let mut item = json!({"id":row["id"],"label":row["id"]});
        for (key, n) in [
            ("label", 120),
            ("description", 200),
            ("provider", 120),
            ("providerLabel", 120),
            ("providerBadge", 32),
        ] {
            if let Some(s) = row[key].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                item[key] = json!(String::from_utf16_lossy(
                    &s.encode_utf16().take(n).collect::<Vec<_>>()
                ))
            }
        }
        if let Some(a) = row["efforts"].as_array() {
            let mut levels = HashSet::new();
            item["efforts"] = Value::Array(
                a.iter()
                    .filter(|x| string(x, 0, 32).is_ok_and(|s| levels.insert(s)))
                    .take(16)
                    .cloned()
                    .collect(),
            );
        }
        if matches!(row["providerKind"].as_str(), Some("plan" | "api")) {
            item["providerKind"] = row["providerKind"].clone()
        }
        models.push(item)
    }
    let mut reply = json!({"models":models});
    if valid(&v["current"]) {
        reply["current"] = v["current"].clone()
    }
    if let Ok(e) = text(&v["currentEffort"], 32) {
        reply["currentEffort"] = json!(e)
    }
    Ok(reply)
}
fn harness(v: &Value) -> Result<Value> {
    engine(&v["engine"])?;
    check(
        v["installed"].is_boolean()
            && v["canUpgrade"].is_boolean()
            && v["running"].as_u64().is_some_and(|n| n <= 1000),
    )?;
    for k in ["canInstall", "updateAvailable"] {
        check(v.get(k).is_none_or(Value::is_boolean))?
    }
    if let Some(s) = v.get("version") {
        string(s, 0, 128)?;
    }
    Ok(fields(
        v,
        &[
            "engine",
            "installed",
            "version",
            "canInstall",
            "canUpgrade",
            "updateAvailable",
            "running",
        ],
    ))
}
pub fn result(dev: &str, name: &str, expected: Option<&str>, v: &Value) -> Result<Value> {
    check(v.is_object())?;
    match name {
        "account_upsert" => {
            let a = accounts::account(dev, &v["account"])?;
            check(a["engine"].as_str() == expected)?;
            Ok(json!({"account":a}))
        }
        "account_remove" | "account_set_default" | "auth_cancel" => Ok(json!({"ok":true})),
        "account_probe" | "account_shell_import" => {
            Ok(json!({"accounts":accounts::snapshot(dev,&v["accounts"])?}))
        }
        "account_shell_scan" => accounts::imports(&v["imports"]),
        "account_pool_scan" => accounts::pool_import(v),
        "auth_start" | "auth_submit" => Ok(json!({"flow":accounts::flow(dev,&v["flow"])?})),
        "harness_status" => Ok(
            json!({"harnesses":array(&v["harnesses"],5)?.iter().map(harness).collect::<Result<Vec<_>>>()?}),
        ),
        "harness_install" => {
            let h = harness(&v["harness"])?;
            if h["engine"].as_str() != expected
                || h["installed"] != true
                || !v["capability"]["engines"]
                    .as_array()
                    .is_some_and(|a| a.contains(&h["engine"]))
            {
                return Err(cli(Code::CliMissing, "未检测到所选工具，请刷新后重试"));
            }
            Ok(h)
        }
        "harness_upgrade" => {
            check(
                engine(&v["engine"]).map(Some)? == expected
                    && v["ok"].is_boolean()
                    && v["upgraded"].is_boolean()
                    && v.get("current").is_none_or(Value::is_boolean),
            )?;
            for (k, n) in [
                ("previousVersion", 128),
                ("version", 128),
                ("error", 512),
                ("output", 8192),
            ] {
                if let Some(s) = v.get(k) {
                    string(s, 0, n)?;
                }
            }
            // An HTTP 200 may still contain a failed process and its entire stderr.
            let mut summary = fields(
                v,
                &[
                    "engine",
                    "ok",
                    "upgraded",
                    "current",
                    "previousVersion",
                    "version",
                ],
            );
            if v["ok"] == false {
                summary["error"] =
                    json!(crate::error::cli_error(Code::Unknown, "升级失败，请重试").message);
            }
            Ok(summary)
        }
        "git" => {
            check(matches!(
                v["source"].as_str(),
                Some("worktree" | "folder" | "none" | "failed")
            ))?;
            let mut r = fields(v, &["source"]);
            for (k, n) in [
                ("project", 4096),
                ("worktree", 4096),
                ("worktreeName", 60),
                ("branch", 300),
                ("head", 64),
                ("error", 1000),
            ] {
                if let Some(s) = v.get(k) {
                    r[k] = json!(text(s, n)?);
                }
            }
            if let Some(s) = v.get("fingerprint") {
                r["fingerprint"] = json!(string(s, 64, 64)?)
            }
            for key in ["fileCount", "untracked", "added", "removed"] {
                if let Some(n) = v.get(key) {
                    let max = if matches!(key, "added" | "removed") {
                        1_000_000
                    } else {
                        4_194_304
                    };
                    check(n.as_u64().is_some_and(|x| x <= max))?;
                    r[key] = n.clone()
                }
            }
            if v["incomplete"].is_boolean() {
                r["incomplete"] = v["incomplete"].clone()
            }
            if let Some(files) = v.get("files") {
                for f in array(files, 500)? {
                    text(f, 1024)?;
                }
                r["files"] = files.clone()
            }
            if let Some(statuses) = v.get("fileStatuses") {
                let mut list = vec![];
                for entry in array(statuses, 500)? {
                    let status = text(&entry["status"], 4)?;
                    let path = text(&entry["path"], 1024)?;
                    list.push(json!({"status": status, "path": path}));
                }
                r["fileStatuses"] = Value::Array(list);
            }
            if let Some(c) = v.get("committed") {
                for k in ["files", "added", "removed"] {
                    check(
                        c[k].as_u64()
                            .is_some_and(|n| n <= if k == "files" { 4_194_304 } else { 1_000_000 }),
                    )?;
                }
                r["committed"] = fields(c, &["files", "added", "removed"])
            }
            Ok(r)
        }
        "models" => models(v),
        "skills" => {
            let mut r = json!({});
            for k in ["skills", "commands"] {
                if k == "commands" && v.get(k).is_none() {
                    continue;
                }
                let mut rows = vec![];
                for item in array(&v[k], 512)? {
                    let name = text(&item["name"], 128)?;
                    check(name.chars().enumerate().all(|(i, c)| {
                        c.is_alphanumeric() || c == '_' || i > 0 && ".:-".contains(c)
                    }))?;
                    rows.push(
                        json!({"name":name,"description":string(&item["description"],0,300)?}),
                    )
                }
                r[k] = Value::Array(rows)
            }
            Ok(r)
        }
        "dirs" => {
            check(v["exists"].is_boolean())?;
            string(&v["path"], 0, 4096)?;
            let mut out = fields(v, &["path", "exists"]);
            if let Some(p) = v.get("parent") {
                out["parent"] = json!(text(p, 4096)?)
            }
            for k in ["git", "more"] {
                if v[k] == true {
                    out[k] = json!(true)
                }
            }
            let mut entries = vec![];
            for e in array(&v["entries"], 500)? {
                if let Ok(p) = absolute(&e["path"]) {
                    let mut row = json!({"path":p,"name":text(&e["name"],255)?});
                    if e["git"] == true {
                        row["git"] = json!(true)
                    }
                    entries.push(row)
                }
            }
            out["entries"] = Value::Array(entries);
            Ok(out)
        }
        "branches" => branches(v),
        _ => Err(invalid()),
    }
}
