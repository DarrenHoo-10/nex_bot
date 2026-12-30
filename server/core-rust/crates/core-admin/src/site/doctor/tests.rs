use super::*;
use core_store::postgres::fixture::{Database, isolated};
use rusqlite::Connection;

#[test]
fn shared_app_requires_three_explicit_matching_values_and_legacy_match() {
    let valid = |values: [Value; 3], legacy: Option<&str>| {
        serde_json::from_value::<[storage::SharedConfig; 3]>(json!(values))
            .is_ok_and(|configs| storage::same_shared_app(&configs, legacy))
    };
    let config = |app: Value| json!({"shared_feishu_app_id": app});
    for (app, legacy) in [(Value::Null, None), (json!("fixture"), Some("fixture"))] {
        let three = [config(app.clone()), config(app.clone()), config(app)];
        assert!(valid(three.clone(), legacy));
        // Must fail when the 3 configs agree with each other but disagree with legacy env.
        let opposite = if legacy.is_some() {
            None
        } else {
            Some("cli_from_runtime_env")
        };
        assert!(!valid(three.clone(), opposite));
        for i in 0..3 {
            for invalid in [json!({}), config(json!("changed")), config(json!(false))] {
                let mut altered = three.clone();
                altered[i] = invalid;
                assert!(!valid(altered, legacy));
            }
        }
        let mut nested = three;
        nested[1]["shared_feishu"] = json!({"app":"other"});
        assert!(!valid(nested, legacy));
    }
}

#[test]
fn operations_accepts_explicit_shared_feishu_app_id() {
    for value in [Value::Null, json!("cli_fixture")] {
        let mut raw: Value =
            serde_json::from_str(include_str!("../../../../../ops/operations.example.json"))
                .unwrap();
        raw["shared_feishu_app_id"] = value;
        assert!(serde_json::from_value::<Operations>(raw).is_ok());
    }
    let mut bad: Value =
        serde_json::from_str(include_str!("../../../../../ops/operations.example.json")).unwrap();
    bad["shared_feishu_app_id"] = json!(false);
    assert!(serde_json::from_value::<Operations>(bad).is_err());
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn synthetic_launch_plist(label: &str, args: &[&str], env: &[(&str, &str)]) -> Vec<u8> {
    let mut arg_xml = String::new();
    for a in args {
        arg_xml.push_str(&format!("    <string>{}</string>\n", xml_escape(a)));
    }
    let env_xml = if env.is_empty() {
        String::new()
    } else {
        let mut inner = String::new();
        for (k, v) in env {
            inner.push_str(&format!(
                "    <key>{}</key><string>{}</string>\n",
                xml_escape(k),
                xml_escape(v)
            ));
        }
        format!("  <key>EnvironmentVariables</key>\n  <dict>\n{inner}  </dict>\n")
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{label}</string>
  <key>ProgramArguments</key>
  <array>
{arg_xml}  </array>
{env_xml}  <key>RunAtLoad</key><true/>
</dict>
</plist>
"#
    )
    .into_bytes()
}

fn fixed_run_core(root: &Path, path_env: &str, release: &str) -> Vec<u8> {
    let root_posix = root.to_str().unwrap().replace('\\', "/");
    format!(
        "import os,json,pathlib\n\
root=pathlib.Path('{root_posix}')\n\
env=os.environ.copy()\n\
env.update(json.loads((root/'config/runtime-env.json').read_text()))\n\
env['PATH']='{path_env}'\n\
os.chdir(root/'releases/{release}')\n\
os.execve('/usr/local/bin/node',['/usr/local/bin/node',str(root/'releases/{release}/core/service.js'),'start','--account-workspaces'],env)\n"
    )
    .into_bytes()
}

#[test]
fn doctor_legacy_env_follows_plist_launcher_and_runtime_env_json() {
    let drill_plist = include_str!("../setup/drill-node.plist");
    let parsed = legacy_env::parse_xml_plist(drill_plist.as_bytes()).unwrap();
    assert_eq!(parsed["Label"], "cn.nexorai.nexbot-core");
    assert_eq!(parsed["Umask"], 63);
    assert_eq!(parsed["RunAtLoad"], true);
    assert!(legacy_env::parse_xml_plist(b"<plist><dict><key>Label</key>").is_err());

    let entity_plist = synthetic_launch_plist(
        "cn.nexorai.nexbot-core",
        &["/usr/bin/python3", "/tmp/a&b/run-core.py"],
        &[("NEX_CORE_STOCK_FEISHU_APP_ID", "cli_xml_entity")],
    );
    let parsed_entity = legacy_env::parse_xml_plist(&entity_plist).unwrap();
    assert_eq!(parsed_entity["ProgramArguments"][1], "/tmp/a&b/run-core.py");
    assert_eq!(
        parsed_entity["EnvironmentVariables"]["NEX_CORE_STOCK_FEISHU_APP_ID"],
        "cli_xml_entity"
    );

    let tmp = files::Temporary::dir(&std::env::temp_dir()).unwrap();
    let home = tmp.path().join("desktop");
    let root_dir = home.join("nexbot");
    let launcher = root_dir.join("run-core.py");
    let env_json = root_dir.join("config/runtime-env.json");
    let decoy = root_dir.join("config/stock-finance.env");
    fs::create_dir_all(env_json.parent().unwrap()).unwrap();
    fs::write(
        &launcher,
        fixed_run_core(&root_dir, "/opt/homebrew/bin:/usr/bin:/bin", "release-1"),
    )
    .unwrap();
    fs::write(
        &env_json,
        br#"{"NEX_CORE_STOCK_FEISHU_APP_ID":"cli_from_json","OSS_ACCESS_KEY_SECRET":"never-logged"}"#,
    )
    .unwrap();
    fs::write(&decoy, b"NEX_CORE_STOCK_FEISHU_APP_ID=cli_decoy\n").unwrap();

    let read = |p: &Path| {
        fs::read(p)
            .map(Zeroizing::new)
            .map_err(|_| Failure::Permission)
    };
    let plist_no_env = synthetic_launch_plist(
        "cn.nexorai.nexbot-core",
        &["/usr/bin/python3", launcher.to_str().unwrap()],
        &[],
    );
    let plist_with_env = synthetic_launch_plist(
        "cn.nexorai.nexbot-core",
        &["/usr/bin/python3", launcher.to_str().unwrap()],
        &[("NEX_CORE_STOCK_FEISHU_APP_ID", "cli_from_plist")],
    );

    assert_eq!(
        legacy_env::resolve_effective_app_id_with_reader(
            &plist_no_env,
            "cn.nexorai.nexbot-core",
            Some(&home),
            false,
            read,
        )
        .unwrap()
        .as_deref(),
        Some("cli_from_json")
    );
    // runtime-env.json overrides plist EnvironmentVariables.
    assert_eq!(
        legacy_env::resolve_effective_app_id_with_reader(
            &plist_with_env,
            "cn.nexorai.nexbot-core",
            Some(&home),
            false,
            read,
        )
        .unwrap()
        .as_deref(),
        Some("cli_from_json")
    );
    // Absent in runtime-env.json -> falls back to plist EnvironmentVariables,
    // or None when absent in both (ignoring decoy stock-finance.env).
    fs::write(&env_json, br#"{"TZ":"Asia/Shanghai"}"#).unwrap();
    assert_eq!(
        legacy_env::resolve_effective_app_id_with_reader(
            &plist_with_env,
            "cn.nexorai.nexbot-core",
            Some(&home),
            false,
            read,
        )
        .unwrap()
        .as_deref(),
        Some("cli_from_plist")
    );
    assert_eq!(
        legacy_env::resolve_effective_app_id_with_reader(
            &plist_no_env,
            "cn.nexorai.nexbot-core",
            Some(&home),
            false,
            read,
        )
        .unwrap(),
        None
    );

    // Malformed / missing runtime-env.json must error, never return None.
    for bad in [
        b"{bad".as_slice(),
        b"[]",
        br#"{"NEX_CORE_STOCK_FEISHU_APP_ID":null}"#,
        br#"{"NEX_CORE_STOCK_FEISHU_APP_ID":""}"#,
        br#"{"NEX_CORE_STOCK_FEISHU_APP_ID":42}"#,
    ] {
        fs::write(&env_json, bad).unwrap();
        assert!(
            legacy_env::resolve_effective_app_id_with_reader(
                &plist_no_env,
                "cn.nexorai.nexbot-core",
                Some(&home),
                false,
                read,
            )
            .is_err()
        );
    }
    fs::remove_file(&env_json).unwrap();
    assert!(
        legacy_env::resolve_effective_app_id_with_reader(
            &plist_no_env,
            "cn.nexorai.nexbot-core",
            Some(&home),
            false,
            read,
        )
        .is_err()
    );
}

#[cfg(unix)]
#[test]
fn doctor_shared_configuration_checks_three_configs_against_real_legacy_env_and_digests() {
    use std::os::unix::fs::PermissionsExt;

    let me = nix::unistd::geteuid().as_raw();
    let owners = legacy_env::Owners {
        root: Some(me),
        edge: Some(me),
        work: Some(me),
        legacy: me,
    };
    let tmp = files::Temporary::dir(&std::env::temp_dir()).unwrap();
    let base = tmp.path().join("site");
    let root = base.join("control");
    let home = tmp.path().join("desktop");
    let data = home.join("nexbot/data");
    let label = "cn.nexorai.nexbot-core";
    let plist_path = home.join(format!("Library/LaunchAgents/{label}.plist"));
    let launcher_path = home.join("nexbot/run-core.py");
    let env_path = home.join("nexbot/config/runtime-env.json");
    let decoy_path = home.join("nexbot/config/stock-finance.env");

    let write_mode = |path: &Path, bytes: &[u8], mode: u32| {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    let sha_hex = |bytes: &[u8]| -> Vec<u8> {
        ring::digest::digest(&ring::digest::SHA256, bytes)
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
            .into_bytes()
    };
    let write_configs = |app: Value| {
        let body = serde_json::to_vec(&json!({"shared_feishu_app_id": app})).unwrap();
        write_mode(&root.join("operations.json"), &body, 0o600);
        write_mode(&base.join("config/edge.json"), &body, 0o600);
        write_mode(&base.join("config/workspace.json"), &body, 0o600);
    };

    let launcher = fixed_run_core(
        &home.join("nexbot"),
        "/opt/homebrew/bin:/usr/bin:/bin",
        "release-1",
    );
    let plist = synthetic_launch_plist(
        label,
        &["/usr/bin/python3", launcher_path.to_str().unwrap()],
        &[],
    );
    let runtime_env = br#"{"NEX_CORE_STOCK_FEISHU_APP_ID":"cli_live_shared","OSS_ACCESS_KEY_SECRET":"secret-never-appear"}"#;

    fs::create_dir_all(&data).unwrap();
    write_mode(&plist_path, &plist, 0o600);
    write_mode(&launcher_path, &launcher, 0o600);
    write_mode(&env_path, runtime_env, 0o600);
    write_mode(
        &decoy_path,
        b"NEX_CORE_STOCK_FEISHU_APP_ID=cli_decoy_ignored\n",
        0o600,
    );
    write_mode(
        &base.join(format!("launchd/{label}.sha256")),
        &sha_hex(&plist),
        0o600,
    );
    write_mode(
        &base.join(format!("launchd/{label}.launcher.sha256")),
        &sha_hex(&launcher),
        0o600,
    );
    write_mode(
        &base.join(format!("launchd/{label}.runtime-env.sha256")),
        &sha_hex(runtime_env),
        0o600,
    );

    // 1. Exact production bug: all 3 configs are null while runtime-env.json sets the app ID -> MUST fail!
    write_configs(Value::Null);
    let (legacy_ok, matched) = storage::shared_configuration_with_owners(
        &root,
        &base,
        mode::Mode::Production,
        label,
        &plist_path,
        &data,
        owners,
    );
    assert_eq!(legacy_ok.unwrap().as_deref(), Some("cli_live_shared"));
    assert!(!matched.unwrap());
    let mut report = Report::default();
    report.check(
        "旧作业启动环境与摘要",
        true,
        "请核对旧 Core 的 LaunchAgent plist、启动脚本、runtime-env.json 的权限、格式及 launchd/ 下固定摘要。",
    );
    report.check(
        "共享飞书应用编号",
        false,
        "请核对 operations.json、edge.json、workspace.json 与旧 Core 实际生效环境的 NEX_CORE_STOCK_FEISHU_APP_ID 一致；旧环境确实未设置该键时三处均应显式为 null。",
    );
    let rendered = serde_json::to_string(&report).unwrap();
    assert!(!rendered.contains("cli_live_shared"));
    assert!(!rendered.contains("secret-never-appear"));

    // 2. All 3 configs match runtime-env.json + pinned digests match -> PASS.
    write_configs(json!("cli_live_shared"));
    let (legacy_ok, matched) = storage::shared_configuration_with_owners(
        &root,
        &base,
        mode::Mode::Production,
        label,
        &plist_path,
        &data,
        owners,
    );
    assert_eq!(legacy_ok.unwrap().as_deref(), Some("cli_live_shared"));
    assert!(matched.unwrap());

    // 3. Drifting runtime-env.json without updating pinned digest -> MUST fail!
    let drifted_env = br#"{"NEX_CORE_STOCK_FEISHU_APP_ID":"cli_live_shared","TZ":"UTC"}"#;
    write_mode(&env_path, drifted_env, 0o600);
    let (legacy_ok, matched) = storage::shared_configuration_with_owners(
        &root,
        &base,
        mode::Mode::Production,
        label,
        &plist_path,
        &data,
        owners,
    );
    assert!(legacy_ok.is_err());
    assert!(matched.is_err());

    // 4. Valid runtime-env.json genuinely lacking the key (with decoy stock-finance.env present)
    //    + updated digest + all 3 configs null -> PASS.
    let empty_env = br#"{"TZ":"Asia/Shanghai"}"#;
    write_mode(&env_path, empty_env, 0o600);
    write_mode(
        &base.join(format!("launchd/{label}.runtime-env.sha256")),
        &sha_hex(empty_env),
        0o600,
    );
    write_configs(Value::Null);
    let (legacy_ok, matched) = storage::shared_configuration_with_owners(
        &root,
        &base,
        mode::Mode::Production,
        label,
        &plist_path,
        &data,
        owners,
    );
    assert_eq!(legacy_ok.unwrap(), None);
    assert!(matched.unwrap());

    // 5. Drill mode: direct node plist + pinned plist digest + all 3 configs null -> PASS.
    let drill_base = tmp.path().join("drill");
    let drill_root = drill_base.join("control");
    let drill_label = "cn.nexorai.drill.node";
    let drill_plist_path = drill_base.join(format!("launchd/{drill_label}.plist"));
    let drill_plist = include_str!("../setup/drill-node.plist")
        .replace("cn.nexorai.nexbot-core", drill_label)
        .into_bytes();
    write_mode(&drill_plist_path, &drill_plist, 0o600);
    write_mode(
        &drill_base.join(format!("launchd/{drill_label}.sha256")),
        &sha_hex(&drill_plist),
        0o600,
    );
    let null_body = serde_json::to_vec(&json!({"shared_feishu_app_id": Value::Null})).unwrap();
    write_mode(&drill_root.join("operations.json"), &null_body, 0o600);
    write_mode(&drill_base.join("config/edge.json"), &null_body, 0o600);
    write_mode(&drill_base.join("config/workspace.json"), &null_body, 0o600);
    let (legacy_ok, matched) = storage::shared_configuration_with_owners(
        &drill_root,
        &drill_base,
        mode::Mode::Drill,
        drill_label,
        &drill_plist_path,
        &drill_base.join("source"),
        owners,
    );
    assert_eq!(legacy_ok.unwrap(), None);
    assert!(matched.unwrap());
}

#[cfg(unix)]
#[test]
fn doctor_verifies_role_env_files_digests_google_creds_and_origin_without_leaking_values() {
    use std::os::unix::fs::PermissionsExt;

    let me = nix::unistd::geteuid().as_raw();
    let owners = legacy_env::Owners {
        root: Some(me),
        edge: Some(me),
        work: Some(me),
        legacy: me,
    };
    let tmp = files::Temporary::dir(&std::env::temp_dir()).unwrap();
    let base = tmp.path().join("site");
    let home = tmp.path().join("desktop");
    let data = home.join("nexbot/data");
    let label = "cn.nexorai.nexbot-core";
    let plist_path = home.join(format!("Library/LaunchAgents/{label}.plist"));
    let launcher_path = home.join("nexbot/run-core.py");
    let env_path = home.join("nexbot/config/runtime-env.json");
    let creds_src = home.join("nexbot/config/google-stt.json");

    let write_mode = |path: &Path, bytes: &[u8], mode: u32| {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        fs::write(path, bytes).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    let sha_hex = |bytes: &[u8]| -> Vec<u8> {
        ring::digest::digest(&ring::digest::SHA256, bytes)
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
            .into_bytes()
    };

    let launcher = fixed_run_core(
        &home.join("nexbot"),
        "/opt/homebrew/bin:/usr/bin:/bin",
        "release-1",
    );
    let plist = synthetic_launch_plist(
        label,
        &["/usr/bin/python3", launcher_path.to_str().unwrap()],
        &[],
    );
    let creds_bytes = br#"{"type":"authorized_user","client_secret":"google-top-secret"}"#;
    let runtime_env = serde_json::to_vec(&json!({
        "GOOGLE_APPLICATION_CREDENTIALS": creds_src.to_str().unwrap(),
        "NEX_CORE_PUBLIC_ORIGIN": "https://bot.example.invalid",
        "NEX_CORE_STOCK_FEISHU_APP_ID": "cli_shared_live",
        "NEX_CORE_TRUST_PROXY": "1",
        "NODE_USE_ENV_PROXY": "1",
        "OSS_ACCESS_KEY_SECRET": "oss-top-secret-never-appear",
        "TZ": "Asia/Shanghai"
    }))
    .unwrap();

    fs::create_dir_all(&data).unwrap();
    write_mode(&plist_path, &plist, 0o600);
    write_mode(&launcher_path, &launcher, 0o600);
    write_mode(&env_path, &runtime_env, 0o600);
    write_mode(&creds_src, creds_bytes, 0o600);
    write_mode(
        &base.join(format!("launchd/{label}.sha256")),
        &sha_hex(&plist),
        0o600,
    );
    write_mode(
        &base.join(format!("launchd/{label}.launcher.sha256")),
        &sha_hex(&launcher),
        0o600,
    );
    write_mode(
        &base.join(format!("launchd/{label}.runtime-env.sha256")),
        &sha_hex(&runtime_env),
        0o600,
    );
    write_mode(
        &base.join(format!("launchd/{label}.google-credentials.sha256")),
        &sha_hex(creds_bytes),
        0o600,
    );

    let work_creds = base.join("config/workspace-google-credentials.json");
    let legacy_creds = base.join("legacy/google-credentials.json");
    write_mode(&work_creds, creds_bytes, 0o400);
    write_mode(&legacy_creds, creds_bytes, 0o400);

    let edge_env = b"NEX_CORE_TRUST_PROXY=1\nOSS_ACCESS_KEY_SECRET=oss-top-secret-never-appear\nTZ=Asia/Shanghai\n".to_vec();
    let work_env = format!(
        "GOOGLE_APPLICATION_CREDENTIALS={}\nNODE_USE_ENV_PROXY=1\nOSS_ACCESS_KEY_SECRET=oss-top-secret-never-appear\nTZ=Asia/Shanghai\n",
        work_creds.to_str().unwrap()
    )
    .into_bytes();
    let legacy_env = format!(
        "GOOGLE_APPLICATION_CREDENTIALS={}\nNODE_USE_ENV_PROXY=1\nOSS_ACCESS_KEY_SECRET=oss-top-secret-never-appear\nPATH=/opt/homebrew/bin:/usr/bin:/bin\nTZ=Asia/Shanghai\n",
        legacy_creds.to_str().unwrap()
    )
    .into_bytes();

    write_mode(&base.join("config/edge.env"), &edge_env, 0o600);
    write_mode(&base.join("config/workspace.env"), &work_env, 0o400);
    write_mode(&base.join("legacy/legacy.env"), &legacy_env, 0o600);
    write_mode(
        &base.join(format!("launchd/{label}.edge-env.sha256")),
        &sha_hex(&edge_env),
        0o600,
    );
    write_mode(
        &base.join(format!("launchd/{label}.workspace-env.sha256")),
        &sha_hex(&work_env),
        0o600,
    );
    write_mode(
        &base.join(format!("launchd/{label}.legacy-env.sha256")),
        &sha_hex(&legacy_env),
        0o600,
    );

    write_mode(
        &base.join("config/edge.json"),
        &serde_json::to_vec(&json!({"publicOrigin":"https://bot.example.invalid"})).unwrap(),
        0o600,
    );
    write_mode(
        &base.join("config/workspace.json"),
        &serde_json::to_vec(&json!({"origin":"https://bot.example.invalid"})).unwrap(),
        0o600,
    );
    write_mode(
        &base.join("legacy/config.json"),
        &serde_json::to_vec(&json!({"publicOrigin":"https://bot.example.invalid","sharedFeishuAppId":"cli_shared_live"})).unwrap(),
        0o600,
    );

    // 1. Complete, exact, properly-permissioned env files + 0400 Google creds + matching origin -> PASS.
    let (legacy_ok, env_ok, origin_ok) = storage::runtime_env_and_origin_with_owners(
        &base,
        mode::Mode::Production,
        label,
        &plist_path,
        &data,
        owners,
    );
    assert!(legacy_ok.is_ok());
    assert!(env_ok.is_ok());
    assert!(origin_ok.unwrap());
    // Shared StartPublic pre-start gate passes on the exact same verified files.
    assert!(
        legacy_env::verify_all(
            &base,
            mode::Mode::Production,
            label,
            &plist_path,
            &data,
            owners
        )
        .is_ok()
    );

    // 2. Missing key in edge.env + extra key in legacy.env + drifted value in workspace.env:
    //    fails and reports ONLY key names, NEVER secret values!
    let bad_edge = b"OSS_ACCESS_KEY_SECRET=oss-top-secret-never-appear\nTZ=Asia/Shanghai\n";
    let bad_work = format!(
        "GOOGLE_APPLICATION_CREDENTIALS={}\nNODE_USE_ENV_PROXY=1\nOSS_ACCESS_KEY_SECRET=drifted-secret-value\nTZ=Asia/Shanghai\n",
        work_creds.to_str().unwrap()
    );
    let bad_legacy = format!(
        "{}NEX_CORE_STOCK_FEISHU_APP_ID=cli_leaked_to_legacy\n",
        String::from_utf8_lossy(&legacy_env)
    );
    write_mode(&base.join("config/edge.env"), bad_edge, 0o600);
    write_mode(
        &base.join("config/workspace.env"),
        bad_work.as_bytes(),
        0o600,
    );
    write_mode(
        &base.join("legacy/legacy.env"),
        bad_legacy.as_bytes(),
        0o600,
    );
    let (_, env_err, _) = storage::runtime_env_and_origin_with_owners(
        &base,
        mode::Mode::Production,
        label,
        &plist_path,
        &data,
        owners,
    );
    let err = env_err.unwrap_err();
    assert!(
        err.keys
            .contains(&"missing:edge:NEX_CORE_TRUST_PROXY".to_owned())
    );
    // StartPublic pre-start gate rejects the drifted role env files as well.
    assert!(
        legacy_env::verify_all(
            &base,
            mode::Mode::Production,
            label,
            &plist_path,
            &data,
            owners
        )
        .is_err()
    );
    assert!(
        err.keys
            .contains(&"drift:workspace:OSS_ACCESS_KEY_SECRET".to_owned())
    );
    assert!(
        err.keys
            .contains(&"extra:legacy:NEX_CORE_STOCK_FEISHU_APP_ID".to_owned())
    );
    let mut report = Report::default();
    report.check_with_keys("运行环境文件", false, "fix", err.keys);
    let rendered = serde_json::to_string(&report).unwrap();
    assert!(rendered.contains("missing:edge:NEX_CORE_TRUST_PROXY"));
    assert!(rendered.contains("drift:workspace:OSS_ACCESS_KEY_SECRET"));
    assert!(rendered.contains("extra:legacy:NEX_CORE_STOCK_FEISHU_APP_ID"));
    assert!(!rendered.contains("oss-top-secret-never-appear"));
    assert!(!rendered.contains("drifted-secret-value"));
    assert!(!rendered.contains("cli_leaked_to_legacy"));

    // Restore valid env files, then test wrong permissions (0644 on edge.env, 0600 on Google creds).
    write_mode(&base.join("config/edge.env"), &edge_env, 0o644);
    write_mode(&base.join("config/workspace.env"), &work_env, 0o400);
    write_mode(&base.join("legacy/legacy.env"), &legacy_env, 0o600);
    let (_, env_err, _) = storage::runtime_env_and_origin_with_owners(
        &base,
        mode::Mode::Production,
        label,
        &plist_path,
        &data,
        owners,
    );
    assert!(env_err.is_err());

    write_mode(&base.join("config/edge.env"), &edge_env, 0o600);
    write_mode(&work_creds, creds_bytes, 0o600);
    let (_, env_err, _) = storage::runtime_env_and_origin_with_owners(
        &base,
        mode::Mode::Production,
        label,
        &plist_path,
        &data,
        owners,
    );
    let err = env_err.unwrap_err();
    assert!(
        err.keys
            .contains(&"GOOGLE_APPLICATION_CREDENTIALS".to_owned())
    );
    write_mode(&work_creds, creds_bytes, 0o400);

    // 3. workspace.json origin mismatch -> origin check fails!
    write_mode(
        &base.join("config/workspace.json"),
        &serde_json::to_vec(&json!({"origin":"https://wrong.example.invalid"})).unwrap(),
        0o600,
    );
    let (_, _, origin_ok) = storage::runtime_env_and_origin_with_owners(
        &base,
        mode::Mode::Production,
        label,
        &plist_path,
        &data,
        owners,
    );
    assert!(!origin_ok.unwrap());

    // 4. Unlisted key in runtime-env.json -> fails listing only key name, never value.
    let unknown_env = br#"{"NEX_CORE_PUBLIC_ORIGIN":"https://bot.example.invalid","UNLISTED_FUTURE_KEY":"secret-unlisted-value"}"#;
    write_mode(&env_path, unknown_env, 0o600);
    write_mode(
        &base.join(format!("launchd/{label}.runtime-env.sha256")),
        &sha_hex(unknown_env),
        0o600,
    );
    let (legacy_err, _, _) = storage::runtime_env_and_origin_with_owners(
        &base,
        mode::Mode::Production,
        label,
        &plist_path,
        &data,
        owners,
    );
    let err = legacy_err.unwrap_err();
    assert_eq!(err.keys, vec!["unknown:UNLISTED_FUTURE_KEY"]);
    let mut report = Report::default();
    report.check_with_keys("旧作业启动环境与摘要", false, "fix", err.keys);
    let rendered = serde_json::to_string(&report).unwrap();
    assert!(rendered.contains("unknown:UNLISTED_FUTURE_KEY"));
    assert!(!rendered.contains("secret-unlisted-value"));

    // 4b. Unsupported private-file key fails immediately with safe label and no value.
    let apns_file_env = br#"{"NEX_CORE_PUBLIC_ORIGIN":"https://bot.example.invalid","NEXBOT_APNS_KEY_FILE":"/Users/operator/secret-apns.p8"}"#;
    write_mode(&env_path, apns_file_env, 0o600);
    write_mode(
        &base.join(format!("launchd/{label}.runtime-env.sha256")),
        &sha_hex(apns_file_env),
        0o600,
    );
    let (legacy_err, _, _) = storage::runtime_env_and_origin_with_owners(
        &base,
        mode::Mode::Production,
        label,
        &plist_path,
        &data,
        owners,
    );
    let err = legacy_err.unwrap_err();
    assert_eq!(err.keys, vec!["unsupported-file-key:NEXBOT_APNS_KEY_FILE"]);
    assert!(!err.message.contains("secret-apns"));

    // 4c. Unvalidated key in plist is never echoed in message or keys.
    let bad_plist = synthetic_launch_plist(
        label,
        &["/usr/bin/python3", launcher_path.to_str().unwrap()],
        &[("BAD KEY=secret-key-leak", "secret-val-leak")],
    );
    write_mode(&plist_path, &bad_plist, 0o600);
    write_mode(
        &base.join(format!("launchd/{label}.sha256")),
        &sha_hex(&bad_plist),
        0o600,
    );
    let (legacy_err, _, _) = storage::runtime_env_and_origin_with_owners(
        &base,
        mode::Mode::Production,
        label,
        &plist_path,
        &data,
        owners,
    );
    let err = legacy_err.unwrap_err();
    assert!(!err.message.contains("BAD KEY"));
    assert!(!err.message.contains("secret-key-leak"));
    assert!(!err.message.contains("secret-val-leak"));
    assert!(err.keys.is_empty());

    // 5. Drill mode: empty env files + matching pins + absent Google creds + matching origin -> PASS.
    let drill_base = tmp.path().join("drill-env");
    let drill_label = "cn.nexorai.drill.node";
    let drill_plist_path = drill_base.join(format!("launchd/{drill_label}.plist"));
    let drill_plist = include_str!("../setup/drill-node.plist")
        .replace("cn.nexorai.nexbot-core", drill_label)
        .into_bytes();
    write_mode(&drill_plist_path, &drill_plist, 0o600);
    write_mode(
        &drill_base.join(format!("launchd/{drill_label}.sha256")),
        &sha_hex(&drill_plist),
        0o600,
    );
    for (rel, pin) in [
        ("config/edge.env", "edge-env.sha256"),
        ("config/workspace.env", "workspace-env.sha256"),
        ("legacy/legacy.env", "legacy-env.sha256"),
    ] {
        write_mode(&drill_base.join(rel), b"", 0o600);
        write_mode(
            &drill_base.join(format!("launchd/{drill_label}.{pin}")),
            &sha_hex(b""),
            0o600,
        );
    }
    write_mode(
        &drill_base.join("config/edge.json"),
        &serde_json::to_vec(&json!({"publicOrigin":"https://127.0.0.1:18799"})).unwrap(),
        0o600,
    );
    write_mode(
        &drill_base.join("config/workspace.json"),
        &serde_json::to_vec(&json!({"origin":"https://127.0.0.1:18799"})).unwrap(),
        0o600,
    );
    write_mode(
        &drill_base.join("legacy/config.json"),
        &serde_json::to_vec(&json!({"publicOrigin":"https://127.0.0.1:18799"})).unwrap(),
        0o600,
    );
    let (legacy_ok, env_ok, origin_ok) = storage::runtime_env_and_origin_with_owners(
        &drill_base,
        mode::Mode::Drill,
        drill_label,
        &drill_plist_path,
        &drill_base.join("source"),
        owners,
    );
    assert!(legacy_ok.is_ok());
    assert!(env_ok.is_ok());
    assert!(origin_ok.unwrap());
}

#[test]
fn real_samples_distinguish_legacy_files_from_private_keys() {
    for mode in [0o644, 0o600] {
        assert!(storage::legacy_mode(501, mode, 1, 501));
    }
    for (uid, mode, links) in [
        (0, 0o644, 1),
        (501, 0o664, 1),
        (501, 0o646, 1),
        (501, 0o600, 2),
        (501, 0o200, 1),
    ] {
        assert!(!storage::legacy_mode(uid, mode, links, 501));
    }
}

#[test]
fn immutable_sqlite_probe_never_creates_files_or_changes_db() {
    let parent = std::env::temp_dir().join(format!("nex doctor-{}", Uuid::new_v4()));
    fs::create_dir(&parent).unwrap();
    let path = parent.join("core #1%.db");
    assert!(!storage::sqlite_readable(&path));
    assert!(!path.exists());
    let db = Connection::open(&path).unwrap();
    db.execute_batch("PRAGMA journal_mode=WAL;CREATE TABLE items(id INTEGER PRIMARY KEY);")
        .unwrap();
    drop(db);
    let bytes = fs::read(&path).unwrap();
    assert!(storage::sqlite_readable(&path));
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(fs::read_dir(&parent).unwrap().count(), 1);
    fs::write(&path, [0u8; 4096]).unwrap();
    assert!(!storage::sqlite_readable(&path));
    fs::remove_file(&path).unwrap();
    fs::remove_dir(&parent).unwrap();
}

#[test]
fn pg_ident_requires_every_peer_and_forbids_extra_rules() {
    let sample = include_str!("../../../../../ops/pg_ident.conf");
    assert!(database::ident(&format!("# mapping\n{sample}\n")));
    for name in ["nex_import_edge", "nex_import_workspace", "nex_controller"] {
        assert!(!database::ident(&sample.replace(name, "wrong_login")));
    }
    assert!(!database::ident(&format!(
        "{sample}\nnex other nex_controller"
    )));
    assert!(!database::ident(&format!(
        "{sample}\nnex root nex_controller"
    )));
}

#[tokio::test]
async fn privilege_checks_read_live_catalog_and_verify_scope() {
    async fn run(db: Database) {
        let user: String = sqlx::query_scalar("SELECT current_user::text")
            .fetch_one(&db.import)
            .await
            .unwrap();
        assert!(database::binding(&db.admin, &user, db.wid).await);
        assert!(!database::binding(&db.admin, &user, Uuid::new_v4()).await);
        // Model the ACLs of an existing import login after upgrading. It
        // never received blanket grants on the new runtime-only tables.
        let login: String = sqlx::query_scalar("SELECT quote_ident($1)")
            .bind(&user)
            .fetch_one(&db.admin)
            .await
            .unwrap();
        sqlx::query(&format!(
            "REVOKE SELECT, INSERT ON app.capacity_revisions, app.vault_mask_checks, app.feishu_image_deletions,
                app.attachment_visibility, app.assistant_memory_refs, app.assistant_memory_refs_short,
                app.assistant_memory_refs_long FROM {login}"
        ))
        .execute(&db.admin)
        .await
        .unwrap();
        sqlx::query(&format!(
            "REVOKE INSERT ON app.vault_mask_epochs FROM {login}"
        ))
        .execute(&db.admin)
        .await
        .unwrap();
        let mut tx = db.import.begin().await.unwrap();
        sqlx::query("SET TRANSACTION READ ONLY")
            .execute(&mut *tx)
            .await
            .unwrap();
        assert!(
            sqlx::query_scalar::<_, bool>(database::IMPORT_GRANTS)
                .fetch_one(&mut *tx)
                .await
                .expect("import grants")
        );
        tx.rollback().await.unwrap();
        let mut tx = db.admin.begin().await.unwrap();
        sqlx::query("SET TRANSACTION READ ONLY")
            .execute(&mut *tx)
            .await
            .unwrap();
        assert!(
            crate::import::commands::verify_control_role(&mut tx)
                .await
                .is_err(),
            "overprivileged owner"
        );
        tx.rollback().await.unwrap();
    }
    isolated(run).await;
}

#[test]
fn failures_explain_repairs_and_do_not_hide_other_checks() {
    let mut report = Report::default();
    assert!(!report.passed());
    report.check("a", true, "not needed");
    report.check("b", false, "correct b");
    report.check("c", true, "not needed");
    assert!(!report.passed());
    let json = serde_json::to_string(&report).unwrap();
    assert!(!json.contains("not needed"));
    assert!(json.contains("correct b"));
    assert_eq!(report.checks.len(), 3);
}

#[tokio::test]
async fn open_import_requires_login_until_this_cut_is_sealed() {
    async fn run(db: Database) {
        let role: String = sqlx::query_scalar("SELECT current_user::text")
            .fetch_one(&db.import)
            .await
            .unwrap();
        assert_eq!(
            database::import_state(&db.admin, &role, db.wid)
                .await
                .unwrap(),
            (false, false)
        );
        sqlx::query(&format!("ALTER ROLE {role} LOGIN"))
            .execute(&db.admin)
            .await
            .unwrap();
        assert_eq!(
            database::import_state(&db.admin, &role, db.wid)
                .await
                .unwrap(),
            (false, true)
        );
    }
    isolated(run).await;
}

#[tokio::test]
async fn sealed_import_requires_no_login_no_connect_or_temp_and_no_members() {
    async fn run(db: Database) {
        let role: String = sqlx::query_scalar("SELECT current_user::text")
            .fetch_one(&db.import)
            .await
            .unwrap();
        db.import.close().await;
        let name: String = sqlx::query_scalar("SELECT quote_ident(current_database())")
            .fetch_one(&db.admin)
            .await
            .unwrap();
        sqlx::query("INSERT INTO control.import_batch(wid,batch_id,snapshot,mapping,cut_id,cut_epoch,state)
            SELECT wid,gen_random_uuid(),decode(repeat('01',32),'hex'),'fixture',cut_id,cut_epoch,'sealed'
            FROM control.authority WHERE wid=$1").bind(db.wid).execute(&db.admin).await.unwrap();
        for (stmt, expected) in [
            (
                format!("REVOKE CONNECT,TEMP ON DATABASE {name} FROM PUBLIC,{role}"),
                true,
            ),
            (format!("GRANT TEMP ON DATABASE {name} TO {role}"), false),
            (format!("REVOKE TEMP ON DATABASE {name} FROM {role}"), true),
            (format!("ALTER ROLE {role} LOGIN"), false),
        ] {
            sqlx::query(&stmt).execute(&db.admin).await.unwrap();
            assert_eq!(
                database::import_state(&db.admin, &role, db.wid)
                    .await
                    .unwrap(),
                (true, expected)
            );
        }
    }
    isolated(run).await;
}

#[cfg(windows)]
#[test]
fn supply_doctor_requires_pinned_templates_and_role_specific_material() {
    use crate::site::site_fixture::{put, site_fixture};
    for profile in [setup::profile::PRODUCTION, setup::profile::DRILL] {
        let (_temp, h) = site_fixture(0, profile);
        setup::install(&h, true, |host, _, _| {
            // Drill admission checks the canonical PG path. No cluster is needed.
            fs::create_dir_all(host.base.join("pg17")).map_err(|e| e.to_string())
        })
        .unwrap();
        let base = &h.base;
        let dir = base.join("control");
        let site = Site::load(&dir).unwrap();
        let mut ops = Operations::load(&dir, &site).unwrap();
        let owners = legacy_env::Owners {
            root: Some(0),
            edge: Some(h.edge),
            work: Some(h.work),
            legacy: 501,
        };
        let valid = |ops: &Operations| storage::service_inputs(base, &site, ops, owners);
        assert!(valid(&ops));
        assert!(!storage::service_inputs(
            base,
            &site,
            &ops,
            legacy_env::Owners {
                work: None,
                ..owners
            }
        ));
        let original = ops.edge_root.clone();
        ops.edge_root = base.join("config/workspace-root.bin");
        assert!(!valid(&ops));
        ops.edge_root = original;
        let inventory = dir.join("inventory/configuration.json");
        let pinned = fs::read(&inventory).unwrap();
        let name = base.join("config/workspace.json");
        let original = fs::read(&name).unwrap();
        for (field, value) in [
            ("workspaceCoreId", json!("personal")),
            ("publicCoreId", json!(site.wid)),
            ("rootKey", json!(ops.edge_root)),
            ("bridgeKey", json!(base.join("config/edge-bridge.bin"))),
            ("release", json!("0".repeat(64))),
            ("cutId", json!(Uuid::new_v4())),
        ] {
            let mut w: Value = serde_json::from_slice(&original).unwrap();
            w[field] = value;
            let changed = serde_json::to_vec_pretty(&w).unwrap();
            put(&name, &changed);
            assert!(!valid(&ops));
            let mut pins: Value = serde_json::from_slice(&pinned).unwrap();
            pins["workspace"] = json!(legacy_env::sha(&changed));
            put(&inventory, &serde_json::to_vec_pretty(&pins).unwrap());
            assert!(!valid(&ops), "{field}");
            put(&inventory, &pinned);
        }
        put(&name, &original);
        assert!(valid(&ops));
        put(&base.join("config/edge-bridge.bin"), &[71; 32]);
        put(&base.join("config/workspace-bridge.bin"), &[71; 32]);
        assert!(!valid(&ops));
    }
}

#[cfg(windows)]
#[test]
fn supply_doctor_rechecks_ui_files_and_the_pinned_release() {
    use crate::site::site_fixture::{put, site_fixture};
    for profile in [setup::profile::PRODUCTION, setup::profile::DRILL] {
        let (_temp, h) = site_fixture(0, profile);
        setup::install(&h, true, |host, _, _| {
            fs::create_dir_all(host.base.join("pg17")).map_err(|e| e.to_string())
        })
        .unwrap();
        let control = h.base.join("control");
        let site = Site::load(&control).unwrap();
        let ops = Operations::load(&control, &site).unwrap();
        let verify = || storage::release_matches(&h.base, &site, &ops);
        assert!(verify());
        let empty = h.base.join("current/ui/optional");
        fs::create_dir(&empty).unwrap();
        assert!(verify());
        let extra = empty.join("unlisted.js");
        put(&extra, b"");
        assert!(!verify());
        fs::remove_file(&extra).unwrap();
        assert!(verify());
        if profile == setup::profile::PRODUCTION {
            for name in ["service.js", "workspaces.js"] {
                let path = h
                    .home
                    .join("nexbot/releases/release-fixture/core")
                    .join(name);
                let bytes = fs::read(&path).unwrap();
                put(&path, b"stale");
                assert!(!verify());
                put(&path, &bytes);
                assert!(verify());
            }
        }
        let entry = h.base.join("current/ui/personal.html");
        let bytes = fs::read(&entry).unwrap();
        put(&entry, b"different");
        assert!(!verify());
        put(&entry, &bytes);
        let path = h.base.join("current/manifest.json");
        let mut other = fs::read(&path).unwrap();
        other.push(b' ');
        put(&path, &other);
        assert!(setup::release::verify(&h.base).is_ok());
        assert!(!verify());
    }
}
