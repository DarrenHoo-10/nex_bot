use super::*;

fn branch(name: &str) -> bool {
    name.len() <= 120
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._/-".contains(&b))
        && !name.contains("..")
        && !name.contains("//")
        && !name.ends_with(['.', '/'])
        && !name.ends_with(".lock")
}

pub(super) fn validate(
    ctx: &WorkspaceContext,
    cap: &CliAgentsCapability,
    op: &str,
    args: &Value,
) -> Result<()> {
    let require = |feature: &str| {
        if cap.has(feature) {
            Ok(())
        } else {
            Err(err(CliErrorCode::Invalid))
        }
    };
    match op {
        "attach" => require("attach")?,
        "file" => require("files")?,
        "archive" | "delete" => require("sessionManage")?,
        "probe" => require("probe")?,
        "compact" => require("compact")?,
        "start" | "continue" => {
            let engine = if op == "start" {
                let e = string(args, "engine")?;
                if !ENGINES.contains(&e) || !http::valid_cwd(string(args, "cwd")?) {
                    return Err(CoreError::Invalid);
                }
                if let Some(fork) = args.get("forkFrom") {
                    if fork
                        .as_str()
                        .and_then(session_ref)
                        .is_none_or(|(kind, _)| kind != e)
                        || !cap.fork_engines.iter().flatten().any(|s| s == e)
                    {
                        return Err(CoreError::Invalid);
                    }
                    if args["permissions"] == "full"
                        && !matches!(ctx.principal(), Principal::User(_))
                    {
                        return Err(CoreError::Forbidden);
                    }
                }
                if args.get("forkAt").is_some() {
                    require("forkAt")?;
                    if !args["forkFrom"].is_string()
                        || string(&args["forkAt"], "itemId")?.encode_utf16().count() > 200
                    {
                        return Err(CoreError::Invalid);
                    }
                }
                for k in ["branchCreate", "createDir"] {
                    if args.get(k).is_some_and(|v| !v.is_boolean()) {
                        return Err(CoreError::Invalid);
                    }
                }
                if args["createDir"] == true {
                    require("dirs")?
                }
                if let Some(tree) = args.get("worktree")
                    && (!branch(string(tree, "branch")?)
                        || string(tree, "requestId")?.len() > 128
                        || tree
                            .get("baseBranch")
                            .is_some_and(|b| b.as_str().is_none_or(|s| !branch(s))))
                {
                    return Err(CoreError::Invalid);
                }
                if args.get("branch").is_some() {
                    require("gitBranch")?;
                    if !branch(string(args, "branch")?) {
                        return Err(CoreError::Invalid);
                    }
                }
                if args
                    .get("branchDirty")
                    .is_some_and(|v| !matches!(v.as_str(), Some("discard" | "keep")))
                {
                    return Err(CoreError::Invalid);
                }
                if args.get("team").is_some() {
                    require("team")?
                }
                e
            } else {
                session_ref(string(args, "ref")?)
                    .ok_or(CoreError::Invalid)?
                    .0
            };
            if let Some(model) = args.get("model") {
                let m = model.as_str().ok_or(CoreError::Invalid)?;
                if m.len() > 200
                    || !m.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
                    || !m
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._@:/-[]".contains(&b))
                {
                    return Err(CoreError::Invalid);
                }
                require("launchOptions")?
            }
            if let Some(e) = args.get("effort") {
                require("launchOptions")?;
                if !match e.as_str() {
                    Some("low" | "medium" | "high" | "xhigh" | "max") => true,
                    Some("minimal") => matches!(engine, "pi" | "codex" | "zcode"),
                    Some("ultra") => matches!(engine, "codex" | "zcode"),
                    _ => false,
                } {
                    return Err(CoreError::Invalid);
                }
            }
            if let Some(mode) = args.get("permissions") {
                require("permissions")?;
                match mode.as_str() {
                    Some("full" | "ask") => {}
                    Some("edits" | "plan" | "auto" | "readonly") => require("permissionModes")?,
                    _ => return Err(CoreError::Invalid),
                }
            }
            if args.get("accountId").is_some() || args.get("handoffContext").is_some() {
                require("accounts")?
            }
        }
        _ => {}
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn git_branches() {
        assert!(branch("release/v1"));
        for s in ["-x", "a..b", "a.lock", "a//b", "a b"] {
            assert!(!branch(s))
        }
    }
}
