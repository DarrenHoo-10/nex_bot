//! Cross-platform tests for resolving the legacy Core's real effective environment
//! (LaunchAgent plist -> strict 7-line run-core.py -> config/runtime-env.json),
//! splitting allowlisted role env files, rejecting unsupported private-file keys
//! and unvalidated key names, copying Google credentials, and pinning digests.
use core_admin::switch;
#[allow(dead_code)]
#[path = "../src/site/legacy_env.rs"]
mod legacy_env;

use core_domain::domains::identity::hash;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;
use zeroize::Zeroizing;

const LABEL: &str = "cn.nexorai.nexbot-core";
const DRILL_LABEL: &str = "cn.nexorai.drill.node";
const FIXTURE_PATH: &str = "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin";

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn mktemp() -> TempDir {
    let dir = std::env::temp_dir().join(format!("legacy-env-test-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    TempDir(dir)
}

fn write_file(path: &Path, body: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn launch_plist(label: &str, args: &[&str], env: &[(&str, &str)]) -> Vec<u8> {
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

fn synthetic_reader(path: &Path) -> Result<Zeroizing<Vec<u8>>, String> {
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("invalid path".into());
    }
    for ancestor in path.ancestors() {
        if let Ok(m) = fs::symlink_metadata(ancestor)
            && m.is_symlink()
        {
            return Err("symlink rejected".into());
        }
    }
    let m = fs::symlink_metadata(path).map_err(|_| "missing file".to_owned())?;
    if !m.is_file() {
        return Err("not a regular file".into());
    }
    fs::read(path)
        .map(Zeroizing::new)
        .map_err(|_| "read error".to_owned())
}

fn parse_env_map(bytes: &[u8]) -> BTreeMap<String, String> {
    let text = std::str::from_utf8(bytes).unwrap();
    let mut map = BTreeMap::new();
    for line in text.lines() {
        let (k, v) = line.split_once('=').unwrap();
        assert!(map.insert(k.to_owned(), v.to_owned()).is_none());
    }
    map
}

#[test]
fn splits_allowlisted_keys_per_role_copies_google_creds_and_pins_digests() {
    let tmp = mktemp();
    let home = tmp.0.join("desktop");
    let site_base = tmp.0.join("nexbot-local");
    let root_dir = home.join("nexbot");
    let launcher = root_dir.join("run-core.py");
    let env_json = root_dir.join("config/runtime-env.json");
    let creds_src = root_dir.join("config/google-adc.json");
    let decoy_env = root_dir.join("config/stock-finance.env");

    let script = fixed_run_core(&root_dir, FIXTURE_PATH, "release-20261227");
    let creds_body = br#"{"type":"authorized_user","client_id":"synthetic-adc"}"#;
    let mut json_map = serde_json::Map::new();
    for (k, v) in [
        (
            "GOOGLE_APPLICATION_CREDENTIALS",
            creds_src.to_str().unwrap().to_owned(),
        ),
        ("GOOGLE_CLOUD_PROJECT", "gcp-proj".to_owned()),
        ("HTTP_PROXY", "http://127.0.0.1:12001".to_owned()),
        ("HTTPS_PROXY", "http://127.0.0.1:12001".to_owned()),
        ("NO_PROXY", "localhost,127.0.0.1,::1".to_owned()),
        ("http_proxy", "http://127.0.0.1:12001".to_owned()),
        ("https_proxy", "http://127.0.0.1:12001".to_owned()),
        ("no_proxy", "localhost,127.0.0.1,::1".to_owned()),
        ("grpc_proxy", "http://127.0.0.1:12001".to_owned()),
        ("GRPC_PROXY", "http://127.0.0.1:12001".to_owned()),
        ("no_grpc_proxy", "localhost".to_owned()),
        ("NO_GRPC_PROXY", "localhost".to_owned()),
        ("NODE_USE_ENV_PROXY", "1".to_owned()),
        ("TZ", "Asia/Shanghai".to_owned()),
        ("NEXBOT_APNS_TOPIC", "cn.nexorai.ios".to_owned()),
        ("NEXBOT_APNS_KEY_ID", "KID123".to_owned()),
        ("NEXBOT_APNS_TEAM_ID", "TEAM123".to_owned()),
        ("NEXBOT_DICTATION_PROVIDER", "google".to_owned()),
        ("NEXBOT_DICTATION_HOTWORDS", "中文热词,NexBot".to_owned()),
        ("NEXBOT_DOUBAO_ASR_API_KEY", "doubao-key".to_owned()),
        ("NEXBOT_DOUBAO_ASR_RESOURCE_ID", "doubao-res".to_owned()),
        ("NEXBOT_ENABLE_PHONE_LOGIN", "1".to_owned()),
        ("NEXBOT_GOOGLE_STT_PROJECT_ID", "synth-proj".to_owned()),
        ("NEXBOT_GOOGLE_STT_LOCATION", "us".to_owned()),
        ("NEXBOT_GOOGLE_STT_MODEL", "chirp_3".to_owned()),
        ("NEXBOT_GOOGLE_STT_LANGUAGE", "cmn-Hans-CN".to_owned()),
        (
            "NEX_ALLOWED_PRIVATE_MODEL_HOSTS",
            "models.example.invalid".to_owned(),
        ),
        ("NEX_ATTACHMENT_STORAGE", "oss".to_owned()),
        ("NEX_CLI_AUTO_TRANSLATION", "1".to_owned()),
        (
            "NEX_CORE_DATA_DIR",
            "/Users/operator/nexbot/data".to_owned(),
        ),
        ("NEX_CORE_HOST", "127.0.0.1".to_owned()),
        (
            "NEX_CORE_PUBLIC_ORIGIN",
            "https://bot.example.invalid".to_owned(),
        ),
        ("NEX_CORE_TRUST_PROXY", "1".to_owned()),
        ("NEX_CORE_TRUST_PROXY_HEADER", "cf-connecting-ip".to_owned()),
        ("NEX_CORE_USER_SERVICE_SECRET", "a".repeat(64)),
        (
            "NEX_CORE_STOCK_URL",
            "https://stock.example.invalid".to_owned(),
        ),
        ("NEX_CORE_STOCK_TOKEN", "b".repeat(32)),
        ("NEX_CORE_STOCK_INSTANCE", "inst-1".to_owned()),
        ("NEX_CORE_STOCK_CORE_ID", "core-1".to_owned()),
        (
            "NEX_CORE_STOCK_FEISHU_APP_ID",
            " cli_fixture_shared ".to_owned(),
        ),
        (
            "NEX_EMBEDDINGS_BASE_URL",
            "http://127.0.0.1:8082/v1".to_owned(),
        ),
        ("NEX_EMBEDDINGS_MODEL", "embed-model".to_owned()),
        ("NEX_EMBEDDINGS_API_KEY", "embed-key".to_owned()),
        ("NEX_RERANK_BASE_URL", "http://127.0.0.1:8081".to_owned()),
        ("NEX_RERANK_FORMAT", "cohere".to_owned()),
        ("NEX_RERANK_MODEL", "rerank-model".to_owned()),
        ("NEX_RERANK_API_KEY", "rerank-key".to_owned()),
        ("NEX_GITHUB_CLIENT_ID", "ghid".to_owned()),
        ("NEX_GITHUB_CLIENT_SECRET", "ghsec".to_owned()),
        ("NEX_GOOGLE_CLIENT_ID", "gid".to_owned()),
        ("NEX_GOOGLE_CLIENT_SECRET", "gsec".to_owned()),
        (
            "NEX_GOOGLE_REDIRECT_URI",
            "https://bot.example.invalid/cb".to_owned(),
        ),
        ("NEX_JEV_ALLOWED_CORE_IDS", "core-1".to_owned()),
        (
            "NEX_TOKENDANCE_API_BASE_URL",
            "https://td.example.invalid".to_owned(),
        ),
        (
            "TOKENDANCE_API_BASE_URL",
            "https://td2.example.invalid".to_owned(),
        ),
        ("NEX_TOKENDANCE_CONNECT_HOST", "10.0.0.1".to_owned()),
        ("TOKENDANCE_CONNECT_HOST", "10.0.0.2".to_owned()),
        (
            "NEX_TOKENDANCE_PUBLIC_BASE_URL",
            "https://td-pub.example.invalid".to_owned(),
        ),
        (
            "TOKENDANCE_PUBLIC_BASE_URL",
            "https://td-pub2.example.invalid".to_owned(),
        ),
        ("NEX_TOKENDANCE_INTERNAL_SECRET", "td-sec".to_owned()),
        ("TOKENDANCE_NEX_INTERNAL_SECRET", "td-sec2".to_owned()),
        ("NEX_TRANSLATION_JEV_CORE_ID", "core-1".to_owned()),
        ("NEX_GROUP_WORK_JEV_CORE_ID", "core-1".to_owned()),
        (
            "NEX_TRANSLATION_JEV_PROXY",
            "http://127.0.0.1:12001".to_owned(),
        ),
        ("OMB_DISABLE_MODEL_CATALOG_FETCH", "1".to_owned()),
        ("OMB_JEV_API_KEY", "omb-jev".to_owned()),
        ("OSS_ACCESS_KEY_ID", "oss-id".to_owned()),
        ("OSS_ACCESS_KEY_SECRET", "oss-sec".to_owned()),
        ("OSS_BUCKET", "oss-bucket".to_owned()),
        ("OSS_ENDPOINT", "oss-cn-shanghai.aliyuncs.com".to_owned()),
        ("PATH", "/ignored/by/line5".to_owned()),
        ("TYPESAFE_API_KEY", "jev-key".to_owned()),
        (
            "TYPESAFE_JEV_BASE_URL",
            "https://jev.example.invalid".to_owned(),
        ),
        ("TYPESAFE_JEV_PROXY", "http://127.0.0.1:12001".to_owned()),
    ] {
        json_map.insert(k.to_owned(), serde_json::Value::String(v));
    }
    json_map.insert("NEX_CORE_PORT".to_owned(), serde_json::json!(8799));
    json_map.insert(
        "NEX_EMBEDDINGS_DIMENSIONS".to_owned(),
        serde_json::json!(1024),
    );
    let json_body = serde_json::Value::Object(json_map);
    let json_bytes = serde_json::to_vec_pretty(&json_body).unwrap();
    write_file(&launcher, &script);
    write_file(&creds_src, creds_body);
    write_file(&env_json, &json_bytes);
    write_file(
        &decoy_env,
        b"NEX_CORE_STOCK_FEISHU_APP_ID=cli_decoy_ignored\n",
    );

    let plist = launch_plist(
        LABEL,
        &["/usr/bin/python3", launcher.to_str().unwrap()],
        &[],
    );
    let resolved = legacy_env::resolve(
        &plist,
        LABEL,
        Some(&home),
        &site_base,
        false,
        synthetic_reader,
    )
    .unwrap();
    assert_eq!(
        resolved.shared_feishu_app_id.as_deref(),
        Some("cli_fixture_shared")
    );
    assert_eq!(
        resolved.public_origin.as_deref(),
        Some("https://bot.example.invalid")
    );
    assert_eq!(
        resolved.launcher_sha256.as_deref(),
        Some(hash(std::str::from_utf8(&script).unwrap()).as_str())
    );
    assert_eq!(
        resolved.runtime_env_sha256.as_deref(),
        Some(hash(std::str::from_utf8(&json_bytes).unwrap()).as_str())
    );
    let creds = resolved.google_credentials.as_ref().unwrap();
    assert_eq!(creds.bytes.as_slice(), creds_body);
    assert_eq!(creds.sha256, hash(std::str::from_utf8(creds_body).unwrap()));

    let edge = parse_env_map(&resolved.edge_env);
    let work = parse_env_map(&resolved.workspace_env);
    let legacy = parse_env_map(&resolved.legacy_env);

    // Edge gets G keys including new phone login, trust proxy header, and lowercase proxies.
    assert_eq!(edge["NEX_CORE_TRUST_PROXY"], "1");
    assert_eq!(edge["NEX_CORE_TRUST_PROXY_HEADER"], "cf-connecting-ip");
    assert_eq!(edge["NEXBOT_ENABLE_PHONE_LOGIN"], "1");
    assert_eq!(edge["NEX_CORE_USER_SERVICE_SECRET"], "a".repeat(64));
    assert_eq!(edge["NEX_CORE_STOCK_FEISHU_APP_ID"], "cli_fixture_shared");
    assert_eq!(edge["OSS_BUCKET"], "oss-bucket");
    assert_eq!(edge["HTTP_PROXY"], "http://127.0.0.1:12001");
    assert_eq!(edge["http_proxy"], "http://127.0.0.1:12001");
    assert_eq!(edge["https_proxy"], "http://127.0.0.1:12001");
    assert_eq!(edge["no_proxy"], "localhost,127.0.0.1,::1");
    for excluded in [
        "GOOGLE_APPLICATION_CREDENTIALS",
        "NEXBOT_APNS_TOPIC",
        "NEXBOT_DICTATION_PROVIDER",
        "NEX_GITHUB_CLIENT_SECRET",
        "NEX_GOOGLE_CLIENT_SECRET",
        "TYPESAFE_API_KEY",
        "NODE_USE_ENV_PROXY",
        "PATH",
        "NEX_CORE_DATA_DIR",
        "NEX_CORE_HOST",
        "NEX_CORE_PORT",
        "NEX_CORE_PUBLIC_ORIGIN",
    ] {
        assert!(!edge.contains_key(excluded), "edge must not get {excluded}");
    }

    // Workspace gets W keys including NODE_USE_ENV_PROXY, rewritten Google creds, APNs non-file,
    // GitHub OAuth, dictation/gRPC, TokenDance, JEV, retrieval API keys, and lowercase proxies.
    assert_eq!(
        work["GOOGLE_APPLICATION_CREDENTIALS"],
        site_base
            .join("config/workspace-google-credentials.json")
            .to_str()
            .unwrap()
    );
    assert_eq!(work["NODE_USE_ENV_PROXY"], "1");
    assert_eq!(work["NEXBOT_APNS_TOPIC"], "cn.nexorai.ios");
    assert_eq!(work["NEXBOT_DICTATION_HOTWORDS"], "中文热词,NexBot");
    assert_eq!(work["NEX_GITHUB_CLIENT_ID"], "ghid");
    assert_eq!(work["NEX_EMBEDDINGS_API_KEY"], "embed-key");
    assert_eq!(work["NEX_RERANK_API_KEY"], "rerank-key");
    assert_eq!(work["GRPC_PROXY"], "http://127.0.0.1:12001");
    assert_eq!(work["NO_GRPC_PROXY"], "localhost");
    assert_eq!(work["NEX_TOKENDANCE_CONNECT_HOST"], "10.0.0.1");
    assert_eq!(
        work["TOKENDANCE_PUBLIC_BASE_URL"],
        "https://td-pub2.example.invalid"
    );
    assert_eq!(work["NEX_JEV_ALLOWED_CORE_IDS"], "core-1");
    assert_eq!(work["NEX_GROUP_WORK_JEV_CORE_ID"], "core-1");
    assert_eq!(work["OMB_DISABLE_MODEL_CATALOG_FETCH"], "1");
    assert_eq!(work["NEX_CLI_AUTO_TRANSLATION"], "1");
    assert_eq!(work["http_proxy"], "http://127.0.0.1:12001");
    for excluded in [
        "NEX_CORE_TRUST_PROXY",
        "NEX_CORE_TRUST_PROXY_HEADER",
        "NEX_CORE_USER_SERVICE_SECRET",
        "NEXBOT_ENABLE_PHONE_LOGIN",
        "PATH",
        "NEX_CORE_DATA_DIR",
        "NEX_CORE_HOST",
        "NEX_CORE_PORT",
        "NEX_CORE_PUBLIC_ORIGIN",
    ] {
        assert!(
            !work.contains_key(excluded),
            "workspace must not get {excluded}"
        );
    }

    // Legacy gets all runtime keys + line-5 PATH overriding runtime-env.json PATH.
    assert_eq!(
        legacy["GOOGLE_APPLICATION_CREDENTIALS"],
        site_base
            .join("legacy/google-credentials.json")
            .to_str()
            .unwrap()
    );
    assert_eq!(legacy["NODE_USE_ENV_PROXY"], "1");
    assert_eq!(legacy["PATH"], FIXTURE_PATH);
    assert_eq!(legacy["NEXBOT_APNS_KEY_ID"], "KID123");
    assert_eq!(legacy["NEX_GITHUB_CLIENT_SECRET"], "ghsec");
    for excluded in [
        "NEX_CORE_STOCK_FEISHU_APP_ID",
        "NEX_CORE_TRUST_PROXY",
        "NEX_CORE_TRUST_PROXY_HEADER",
        "NEX_CORE_USER_SERVICE_SECRET",
        "NEXBOT_ENABLE_PHONE_LOGIN",
        "NEX_CORE_DATA_DIR",
        "NEX_CORE_HOST",
        "NEX_CORE_PORT",
        "NEX_CORE_PUBLIC_ORIGIN",
    ] {
        assert!(
            !legacy.contains_key(excluded),
            "legacy must not get {excluded}"
        );
    }

    // runtime-env.json overrides plist EnvironmentVariables; falls back when absent.
    let plist_with_env = launch_plist(
        LABEL,
        &[launcher.to_str().unwrap()],
        &[("NEX_CORE_STOCK_FEISHU_APP_ID", "cli_from_plist")],
    );
    let overridden = legacy_env::resolve(
        &plist_with_env,
        LABEL,
        Some(&home),
        &site_base,
        false,
        synthetic_reader,
    )
    .unwrap();
    assert_eq!(
        overridden.shared_feishu_app_id.as_deref(),
        Some("cli_fixture_shared")
    );

    write_file(&env_json, br#"{"TZ":"Asia/Shanghai"}"#);
    let from_plist = legacy_env::resolve(
        &plist_with_env,
        LABEL,
        Some(&home),
        &site_base,
        false,
        synthetic_reader,
    )
    .unwrap();
    assert_eq!(
        from_plist.shared_feishu_app_id.as_deref(),
        Some("cli_from_plist")
    );
    let absent = legacy_env::resolve(
        &plist,
        LABEL,
        Some(&home),
        &site_base,
        false,
        synthetic_reader,
    )
    .unwrap();
    assert_eq!(absent.shared_feishu_app_id, None);
}

#[test]
fn rejects_unsupported_private_file_keys_immediately() {
    let tmp = mktemp();
    let home = tmp.0.join("desktop");
    let site_base = tmp.0.join("nexbot-local");
    let root_dir = home.join("nexbot");
    let launcher = root_dir.join("run-core.py");
    let env_json = root_dir.join("config/runtime-env.json");
    write_file(
        &launcher,
        &fixed_run_core(&root_dir, FIXTURE_PATH, "release-1"),
    );
    let plist = launch_plist(
        LABEL,
        &["/usr/bin/python3", launcher.to_str().unwrap()],
        &[],
    );

    for key in [
        "NEXBOT_APNS_KEY_FILE",
        "NEX_TOKENDANCE_INTERNAL_SECRET_FILE",
        "TOKENDANCE_NEX_INTERNAL_SECRET_FILE",
    ] {
        let body = serde_json::json!({
            "TZ": "Asia/Shanghai",
            key: "/Users/operator/private/top-secret-path.p8"
        });
        write_file(&env_json, &serde_json::to_vec(&body).unwrap());
        let err = legacy_env::resolve(
            &plist,
            LABEL,
            Some(&home),
            &site_base,
            false,
            synthetic_reader,
        )
        .err()
        .unwrap();
        assert!(err.contains(key), "{err}");
        assert!(!err.contains("top-secret-path"), "{err}");
    }
}

#[test]
fn rejects_unknown_and_unvalidated_keys_without_echoing_invalid_keys_or_values() {
    let tmp = mktemp();
    let home = tmp.0.join("desktop");
    let site_base = tmp.0.join("nexbot-local");
    let root_dir = home.join("nexbot");
    let launcher = root_dir.join("run-core.py");
    let env_json = root_dir.join("config/runtime-env.json");
    write_file(
        &launcher,
        &fixed_run_core(&root_dir, FIXTURE_PATH, "release-1"),
    );

    // Validated unknown key names are listed without values.
    write_file(
        &env_json,
        br#"{"TZ":"Asia/Shanghai","BRAND_NEW_SECRET_KEY":"top-secret-value-never-log","ANOTHER_NEW_KEY":"secret-2"}"#,
    );
    let plist = launch_plist(
        LABEL,
        &["/usr/bin/python3", launcher.to_str().unwrap()],
        &[],
    );
    let err = legacy_env::resolve(
        &plist,
        LABEL,
        Some(&home),
        &site_base,
        false,
        synthetic_reader,
    )
    .err()
    .unwrap();
    assert!(err.contains("ANOTHER_NEW_KEY"), "{err}");
    assert!(err.contains("BRAND_NEW_SECRET_KEY"), "{err}");
    assert!(!err.contains("top-secret-value-never-log"), "{err}");
    assert!(!err.contains("secret-2"), "{err}");

    // Unvalidated key names in plist or runtime-env.json are NEVER echoed.
    let overlong_key = "K".repeat(129);
    for bad_key in ["BAD KEY=secret", "1INVALID_SECRET", overlong_key.as_str()] {
        let bad_plist = launch_plist(
            LABEL,
            &["/usr/bin/python3", launcher.to_str().unwrap()],
            &[(bad_key, "plist-secret-val")],
        );
        let err = legacy_env::resolve(
            &bad_plist,
            LABEL,
            Some(&home),
            &site_base,
            false,
            synthetic_reader,
        )
        .err()
        .unwrap();
        assert!(!err.contains(bad_key), "leaked unvalidated key: {err}");
        assert!(!err.contains("plist-secret-val"), "{err}");

        let bad_json = serde_json::json!({ bad_key: "json-secret-val" });
        write_file(&env_json, &serde_json::to_vec(&bad_json).unwrap());
        let err = legacy_env::resolve(
            &plist,
            LABEL,
            Some(&home),
            &site_base,
            false,
            synthetic_reader,
        )
        .err()
        .unwrap();
        assert!(!err.contains(bad_key), "leaked unvalidated key: {err}");
        assert!(!err.contains("json-secret-val"), "{err}");
    }
}

#[test]
fn strict_seven_line_launcher_reports_exact_line_without_echoing_content() {
    let tmp = mktemp();
    let home = tmp.0.join("desktop");
    let site_base = tmp.0.join("nexbot-local");
    let root_dir = home.join("nexbot");
    let launcher = root_dir.join("run-core.py");
    let env_json = root_dir.join("config/runtime-env.json");
    write_file(&env_json, br#"{"TZ":"Asia/Shanghai"}"#);
    let plist = launch_plist(
        LABEL,
        &["/usr/bin/python3", launcher.to_str().unwrap()],
        &[],
    );

    let root_posix = root_dir.to_str().unwrap().replace('\\', "/");
    let base_lines = [
        "import os,json,pathlib".to_owned(),
        format!("root=pathlib.Path('{root_posix}')"),
        "env=os.environ.copy()".to_owned(),
        "env.update(json.loads((root/'config/runtime-env.json').read_text()))".to_owned(),
        format!("env['PATH']='{FIXTURE_PATH}'"),
        "os.chdir(root/'releases/release-a')".to_owned(),
        "os.execve('/usr/local/bin/node',['/usr/local/bin/node',str(root/'releases/release-a/core/service.js'),'start','--account-workspaces'],env)".to_owned(),
    ];

    let bad_cases: &[(&str, usize, Vec<String>)] = &[
        (
            "shebang on line 1",
            1,
            std::iter::once("#!/usr/bin/env python3 # SECRET_LINE_1".to_owned())
                .chain(base_lines.iter().cloned())
                .collect(),
        ),
        ("wrong root on line 2", 2, {
            let mut v = base_lines.to_vec();
            v[1] = "root=pathlib.Path('/tmp/secret-other-root')".to_owned();
            v
        }),
        ("modified copy on line 3", 3, {
            let mut v = base_lines.to_vec();
            v[2] = "env=dict(os.environ) # SECRET_LINE_3".to_owned();
            v
        }),
        ("modified json load on line 4", 4, {
            let mut v = base_lines.to_vec();
            v[3] =
                "env.update(json.loads((root/'config/other-secret.json').read_text()))".to_owned();
            v
        }),
        ("dynamic PATH concat on line 5", 5, {
            let mut v = base_lines.to_vec();
            v[4] = "env['PATH']='/opt/homebrew/bin:' + env.get('PATH','')".to_owned();
            v
        }),
        ("unsafe relative PATH on line 5", 5, {
            let mut v = base_lines.to_vec();
            v[4] = "env['PATH']='relative/secret/bin:/usr/bin'".to_owned();
            v
        }),
        ("bad release name on line 6", 6, {
            let mut v = base_lines.to_vec();
            v[5] = "os.chdir(root/'releases/../secret-escape')".to_owned();
            v
        }),
        ("mismatched release on line 7", 7, {
            let mut v = base_lines.to_vec();
            v[6] = "os.execve('/usr/local/bin/node',['/usr/local/bin/node',str(root/'releases/release-b/core/service.js'),'start','--account-workspaces'],env)".to_owned();
            v
        }),
        (
            "extra trailing line 8",
            8,
            base_lines
                .iter()
                .cloned()
                .chain(std::iter::once("print('SECRET_LINE_8')".to_owned()))
                .collect(),
        ),
        ("missing line 7", 7, base_lines[..6].to_vec()),
    ];

    for (name, expected_line, lines) in bad_cases {
        let content = format!("{}\n", lines.join("\n"));
        write_file(&launcher, content.as_bytes());
        let err = legacy_env::resolve(
            &plist,
            LABEL,
            Some(&home),
            &site_base,
            false,
            synthetic_reader,
        )
        .err()
        .unwrap_or_else(|| panic!("expected error for {name}"));
        assert!(
            err.contains(&format!("line {expected_line}")),
            "{name}: expected line {expected_line}, got: {err}"
        );
        assert!(!err.contains("SECRET_"), "{name}: leaked content: {err}");
        assert!(!err.contains("secret-"), "{name}: leaked content: {err}");
    }

    // Exact 7 lines with XML plist parser smoke check succeeds.
    write_file(&launcher, format!("{}\n", base_lines.join("\n")).as_bytes());
    assert!(legacy_env::parse_xml_plist(&plist).is_ok());
    assert!(
        legacy_env::resolve(
            &plist,
            LABEL,
            Some(&home),
            &site_base,
            false,
            synthetic_reader
        )
        .is_ok()
    );
}

#[test]
fn missing_or_malformed_runtime_env_or_google_creds_fails_closed() {
    let tmp = mktemp();
    let home = tmp.0.join("desktop");
    let site_base = tmp.0.join("nexbot-local");
    let root_dir = home.join("nexbot");
    let launcher = root_dir.join("run-core.py");
    let env_json = root_dir.join("config/runtime-env.json");
    let plist = launch_plist(
        LABEL,
        &["/usr/bin/python3", launcher.to_str().unwrap()],
        &[],
    );

    // Missing launcher script -> Err.
    assert!(
        legacy_env::resolve(
            &plist,
            LABEL,
            Some(&home),
            &site_base,
            false,
            synthetic_reader
        )
        .is_err()
    );

    // Valid launcher, missing runtime-env.json -> Err.
    write_file(
        &launcher,
        &fixed_run_core(&root_dir, FIXTURE_PATH, "release-1"),
    );
    assert!(
        legacy_env::resolve(
            &plist,
            LABEL,
            Some(&home),
            &site_base,
            false,
            synthetic_reader
        )
        .is_err()
    );

    // Malformed JSON / nested / invalid types / newlines / missing Google creds -> Err.
    let missing_creds = serde_json::json!({
        "GOOGLE_APPLICATION_CREDENTIALS": root_dir.join("config/missing.json").to_str().unwrap()
    });
    let missing_creds_bytes = serde_json::to_vec(&missing_creds).unwrap();
    for bad in [
        b"{not json".as_slice(),
        b"[]",
        b"null",
        br#"{"env":{"NEX_CORE_STOCK_FEISHU_APP_ID":"cli_nested"}}"#,
        br#"{"NEX_CORE_STOCK_FEISHU_APP_ID":null}"#,
        br#"{"NEX_CORE_STOCK_FEISHU_APP_ID":123}"#,
        br#"{"NEX_CORE_STOCK_FEISHU_APP_ID":true}"#,
        br#"{"NEX_CORE_STOCK_FEISHU_APP_ID":""}"#,
        br#"{"NEX_CORE_STOCK_FEISHU_APP_ID":"   "}"#,
        br#"{"NEX_CORE_STOCK_FEISHU_APP_ID":"cli_\nctrl"}"#,
        br#"{"TZ":"Asia/Shanghai\nINJECTED=1"}"#,
        missing_creds_bytes.as_slice(),
    ] {
        write_file(&env_json, bad);
        assert!(
            legacy_env::resolve(
                &plist,
                LABEL,
                Some(&home),
                &site_base,
                false,
                synthetic_reader
            )
            .is_err(),
            "expected error for {}",
            String::from_utf8_lossy(bad)
        );
    }

    // Unsupported shell wrapper -> Err.
    let shell_plist = launch_plist(LABEL, &["/bin/sh", "-c", "exec node service.js"], &[]);
    assert!(
        legacy_env::resolve(
            &shell_plist,
            LABEL,
            Some(&home),
            &site_base,
            false,
            synthetic_reader
        )
        .is_err()
    );
}

#[test]
fn drill_plist_runs_node_directly_without_reading_runtime_env() {
    let tmp = mktemp();
    let drill = include_str!("../src/site/setup/drill-node.plist").replace(LABEL, DRILL_LABEL);
    let res = legacy_env::resolve(drill.as_bytes(), DRILL_LABEL, None, &tmp.0, true, |_| {
        panic!("drill must not read external launcher or runtime-env")
    })
    .unwrap();
    assert_eq!(res.shared_feishu_app_id, None);
    assert_eq!(res.public_origin, None);
    assert_eq!(res.launcher_sha256, None);
    assert_eq!(res.runtime_env_sha256, None);
    assert!(res.edge_env.is_empty());
    assert!(res.workspace_env.is_empty());
    assert!(res.legacy_env.is_empty());
}
