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

pub(super) fn valid_effort(engine: &str, effort: &str) -> bool {
    match effort {
        "low" | "medium" | "high" | "xhigh" | "max" => true,
        "minimal" => matches!(engine, "pi" | "codex" | "zcode"),
        "ultra" => matches!(engine, "codex" | "zcode"),
        _ => false,
    }
}

pub(super) fn supports_permission(cap: &CliAgentsCapability, engine: &str, mode: &str) -> bool {
    if !cap.has("permissions") {
        return false;
    }
    match mode {
        "full" | "ask" => true,
        "readonly" => matches!(engine, "codex" | "pi") && cap.has("permissionModes"),
        "edits" => engine != "codex" && cap.has("permissionModes"),
        "plan" => matches!(engine, "claude" | "zcode") && cap.has("permissionModes"),
        _ => false,
    }
}

pub(super) fn is_agy_desktop_config_dir(config_dir: &str) -> bool {
    let trimmed = config_dir.trim_end_matches(['/', '\\']);
    let lower = trimmed.to_ascii_lowercase();
    let Some(rest) = lower
        .strip_suffix(".gemini/antigravity")
        .or_else(|| lower.strip_suffix(".gemini\\antigravity"))
    else {
        return false;
    };
    rest.is_empty() || rest.ends_with('/') || rest.ends_with('\\')
}

pub(super) fn is_agy_desktop_takeover(
    human: bool,
    meta: &CliSessionMeta,
    has_send_via: bool,
    writer_unknown: bool,
    op: &str,
) -> bool {
    if !human || has_send_via || meta.engine != "agy" {
        return false;
    }
    if meta.live_in.as_deref() == Some("desktop") {
        return true;
    }
    if op == "send" && !writer_unknown {
        return false;
    }
    meta.state == "stopped" && is_agy_desktop_config_dir(&meta.config_dir)
}

/// A session opened outside NexBot (or under another account) has no recorded mode.
/// The human user resuming it gets full access, matching every session opened here
/// (user decision, 2026-12-23); automation and already-running/managed sessions keep
/// the CLI's own settings.
pub(super) fn unrecorded_permission(
    human: bool,
    meta: &CliSessionMeta,
    cap: &CliAgentsCapability,
) -> Option<&'static str> {
    if !human
        || meta.live_in.as_deref() == Some("nexbot")
        || matches!(meta.state.as_str(), "running" | "waiting")
    {
        return None;
    }
    cap.has("permissions").then_some("full")
}

pub(super) enum Inherit {
    Continue,
    Fork,
    DesktopTakeover,
}

/// Callers supply only explicit options. A damaged record must never reach
/// either the external-session default or the desktop takeover default.
pub(super) fn inherit_settings(
    args: &mut Value,
    meta: &CliSessionMeta,
    cap: &CliAgentsCapability,
    human: bool,
    action: Inherit,
) -> Result<()> {
    let engine = meta.engine.as_str();
    if args.get("permissions").is_none() {
        let recorded = meta.permissions.inherited()?;
        let mode = match (action, recorded) {
            (_, Some(mode @ ("readonly" | "plan"))) => {
                if !supports_permission(cap, engine, mode) {
                    return Err(err(CliErrorCode::Invalid));
                }
                Some(mode)
            }
            (Inherit::DesktopTakeover, _) => Some("full"),
            (Inherit::Fork, Some("full")) if !human => None,
            (Inherit::Continue, None) => unrecorded_permission(human, meta, cap),
            (_, mode) => mode.filter(|p| supports_permission(cap, engine, p)),
        };
        if let Some(mode) = mode {
            args["permissions"] = json!(mode);
        }
    }
    if args.get("effort").is_none()
        && cap.has("launchOptions")
        && let Some(eff) = meta.effort.as_deref().filter(|e| valid_effort(engine, e))
    {
        args["effort"] = json!(eff);
    }
    Ok(())
}

pub(super) fn validate(
    ctx: &WorkspaceContext,
    cap: &CliAgentsCapability,
    op: &str,
    args: &Value,
) -> Result<()> {
    if args["team"].get("resume").is_some() {
        return Err(CoreError::Forbidden);
    }
    validate_options(ctx, cap, op, args)
}

/// Called only after verifying the leased intent and authorizing the assignment.
pub(super) fn validate_team_start(
    ctx: &WorkspaceContext,
    cap: &CliAgentsCapability,
    args: &Value,
) -> Result<()> {
    if team_resume(args)?.is_some()
        && (!matches!(ctx.principal(), Principal::Device(_) | Principal::Job(_))
            || !cap.has("teamResumeV1")
            || !cap.engines.iter().any(|e| e == "codex"))
    {
        return Err(CoreError::Forbidden);
    }
    validate_options(ctx, cap, "start", args)
}

fn validate_options(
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
            if args.get("resume").is_some() {
                return Err(CoreError::Invalid);
            }
            let engine = if op == "start" {
                let e = string(args, "engine")?;
                if !ENGINES.contains(&e) || !http::valid_cwd(string(args, "cwd")?) {
                    return Err(CoreError::Invalid);
                }
                let modes = [
                    args.get("worktree").is_some(),
                    args["createDir"] == true,
                    args.get("branch").is_some(),
                    args.get("forkFrom").is_some(),
                ];
                if modes.into_iter().filter(|m| *m).count() > 1
                    || (args.get("branchDirty").is_some() || args["branchCreate"] == true)
                        && args.get("branch").is_none()
                {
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
                if !e
                    .as_str()
                    .is_some_and(|effort| valid_effort(engine, effort))
                {
                    return Err(CoreError::Invalid);
                }
            }
            if let Some(mode) = args.get("permissions") {
                require("permissions")?;
                match mode.as_str() {
                    Some("full" | "ask") => {}
                    Some("readonly") if matches!(engine, "codex" | "pi") => {
                        require("permissionModes")?
                    }
                    Some("edits") if engine != "codex" => require("permissionModes")?,
                    Some("plan") if matches!(engine, "claude" | "zcode") => {
                        require("permissionModes")?
                    }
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

    #[test]
    fn damaged_permissions_never_default_to_full_or_drop_an_unsupported_restriction() {
        let mut cap = CliAgentsCapability::parse(&json!({
            "version":1, "engines":ENGINES, "features":["permissions","permissionModes","launchOptions"],
            "terminal":{"name":"herdr-core","version":"1","ready":true}
        })).unwrap();
        let mut meta = CliSessionMeta {
            engine: "agy".into(),
            state: "stopped".into(),
            live_in: Some("desktop".into()),
            config_dir: String::new(),
            permissions: CliSessionPermission::Unknown,
            effort: Some("high".into()),
        };
        for action in [Inherit::Continue, Inherit::Fork, Inherit::DesktopTakeover] {
            let mut args = json!({});
            assert!(inherit_settings(&mut args, &meta, &cap, true, action).is_err());
            assert!(args.get("permissions").is_none());
        }
        let mut args = json!({"permissions":"ask"});
        inherit_settings(&mut args, &meta, &cap, true, Inherit::DesktopTakeover).unwrap();
        assert_eq!(args, json!({"permissions":"ask","effort":"high"}));

        meta.engine = "codex".into();
        meta.permissions = CliSessionPermission::Unrecorded;
        let mut args = json!({});
        inherit_settings(&mut args, &meta, &cap, true, Inherit::Continue).unwrap();
        assert_eq!(args["permissions"], "full");
        meta.permissions = CliSessionPermission::Recovered("readonly".into());
        let mut args = json!({"permissions":"full"});
        inherit_settings(&mut args, &meta, &cap, true, Inherit::Continue).unwrap();
        assert_eq!(args["permissions"], "full");
        cap.features = Some(vec!["permissions".into()]);
        for action in [Inherit::Continue, Inherit::Fork] {
            assert!(inherit_settings(&mut json!({}), &meta, &cap, true, action).is_err());
        }
    }

    #[test]
    fn agy_desktop_takeover_and_unrecorded_permission_match_node_policy() {
        assert!(is_agy_desktop_config_dir(
            r"C:\Users\Administrator\.gemini\antigravity"
        ));
        assert!(is_agy_desktop_config_dir(
            "/Users/darren/.gemini/antigravity/"
        ));
        assert!(is_agy_desktop_config_dir(".gemini/antigravity"));
        assert!(!is_agy_desktop_config_dir(
            r"C:\Users\Administrator\.gemini\antigravity-cli"
        ));
        assert!(!is_agy_desktop_config_dir("/tmp/foo.gemini/antigravity"));

        let cap_full = CliAgentsCapability::parse(&json!({
            "version": 1,
            "engines": ["agy", "claude", "codex"],
            "features": ["permissions", "permissionModes", "launchOptions"],
            "terminal": {"name": "herdr-core", "version": "1", "ready": true}
        }))
        .unwrap();
        let cap_old = CliAgentsCapability::parse(&json!({
            "version": 1,
            "engines": ["agy"],
            "features": [],
            "terminal": {"name": "herdr-core", "version": "1", "ready": true}
        }))
        .unwrap();

        let stopped_agy = CliSessionMeta {
            engine: "agy".into(),
            state: "stopped".into(),
            live_in: None,
            config_dir: r"C:\Users\Administrator\.gemini\antigravity".into(),
            permissions: CliSessionPermission::Unrecorded,
            effort: None,
        };
        assert!(is_agy_desktop_takeover(
            true,
            &stopped_agy,
            false,
            false,
            "continue"
        ));
        assert!(!is_agy_desktop_takeover(
            true,
            &stopped_agy,
            false,
            false,
            "send"
        ));
        assert!(is_agy_desktop_takeover(
            true,
            &stopped_agy,
            false,
            true,
            "send"
        ));
        assert!(!is_agy_desktop_takeover(
            false,
            &stopped_agy,
            false,
            true,
            "continue"
        ));
        assert!(!is_agy_desktop_takeover(
            true,
            &stopped_agy,
            true,
            true,
            "continue"
        ));

        let desktop_agy = CliSessionMeta {
            engine: "agy".into(),
            state: "idle".into(),
            live_in: Some("desktop".into()),
            config_dir: String::new(),
            permissions: CliSessionPermission::Unrecorded,
            effort: None,
        };
        assert!(is_agy_desktop_takeover(
            true,
            &desktop_agy,
            false,
            false,
            "send"
        ));

        let stopped_cli_agy = CliSessionMeta {
            engine: "agy".into(),
            state: "stopped".into(),
            live_in: None,
            config_dir: r"C:\Users\Administrator\.gemini\antigravity-cli".into(),
            permissions: CliSessionPermission::Unrecorded,
            effort: None,
        };
        assert_eq!(
            unrecorded_permission(true, &stopped_cli_agy, &cap_full),
            Some("full")
        );
        assert_eq!(
            unrecorded_permission(false, &stopped_cli_agy, &cap_full),
            None
        );
        assert_eq!(
            unrecorded_permission(true, &stopped_cli_agy, &cap_old),
            None
        );

        let running_nexbot = CliSessionMeta {
            engine: "agy".into(),
            state: "idle".into(),
            live_in: Some("nexbot".into()),
            config_dir: String::new(),
            permissions: CliSessionPermission::Unrecorded,
            effort: None,
        };
        assert_eq!(
            unrecorded_permission(true, &running_nexbot, &cap_full),
            None
        );

        let running_ext = CliSessionMeta {
            engine: "agy".into(),
            state: "running".into(),
            live_in: None,
            config_dir: String::new(),
            permissions: CliSessionPermission::Unrecorded,
            effort: None,
        };
        assert_eq!(unrecorded_permission(true, &running_ext, &cap_full), None);
    }
}

#[test]
fn permission_modes_and_exclusive_start_choices_follow_legacy_parser() {
    let wire: Value =
        serde_json::from_str(include_str!("../../../../../fixtures/D25/legacy-wire.json")).unwrap();
    let (ctx, _) = core_store::test_support::workspace(Uuid::new_v4(), 1);
    let cap=CliAgentsCapability::parse(&json!({"version":1,"engines":ENGINES,"features":["permissions","permissionModes","dirs","gitBranch"],"terminal":{"name":"herdr-core","version":"1","ready":true}})).unwrap();
    for e in ENGINES {
        for p in ["full", "ask", "readonly", "edits", "plan"] {
            let args = json!({"engine":e,"cwd":"/demo","permissions":p});
            assert_eq!(
                validate(&ctx, &cap, "start", &args).is_ok(),
                wire["permissions"][e]
                    .as_array()
                    .unwrap()
                    .contains(&json!(p))
            );
        }
    }
    for mut args in [
        json!({"branchDirty":"discard"}),
        json!({"createDir":true,"branch":"a"}),
        json!({"createDir":true,"worktree":{"branch":"a","requestId":"q"}}),
    ] {
        args["cwd"] = json!("/demo");
        args["engine"] = json!("pi");
        assert!(validate(&ctx, &cap, "start", &args).is_err());
    }
}
