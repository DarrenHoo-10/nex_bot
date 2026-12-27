//! Run the actual isolated Node return entry on an untouched fresh copy.
//! Requires the matching return program checkout, never the live Node root.
use super::*;
use std::process::Stdio;

fn invoke(node: &Path, script: &Path, request: Option<Value>) -> bool {
    let mut cmd = Command::new(node);
    cmd.arg(script)
        .env_clear()
        .current_dir(script.parent().unwrap())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for name in ["SystemRoot", "WINDIR", "PATH"] {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
    if request.is_none() {
        cmd.arg("seed");
    }
    let mut child = cmd.spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    if let Some(value) = &request {
        serde_json::to_writer(&mut input, value).unwrap();
    }
    drop(input);
    let response = child.wait_with_output().unwrap();
    response.status.success() && (request.is_none() || response.stdout.trim_ascii() == b"true")
}

#[test]
#[ignore = "requires the isolated Node 24 cleaner fixture and legacy packages"]
fn moved_retirements_use_a_pristine_copy_with_the_real_return_cleaner() {
    let source = std::env::var_os("CORE_RETURN_TEST_SOURCE")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .ancestors()
                .nth(3)
                .unwrap()
                .to_owned()
        });
    let packages = std::env::var_os("CORE_RETURN_TEST_PACKAGES")
        .map(PathBuf::from)
        .unwrap_or_else(|| source.parent().unwrap().to_owned());
    let node = PathBuf::from(std::env::var_os("CORE_RETURN_TEST_NODE").unwrap());
    let tmp = files::Temporary::dir(&std::env::temp_dir()).unwrap();
    let root = tmp.path();
    let script = root.join("return-cleaner.mjs");
    let loader = fs::read_to_string(source.join("core-rust/fixtures/return/isolated.mjs"))
        .unwrap()
        .replace(
            "__ISOLATED_PATHS__",
            &json!({"source":source,"packages":packages}).to_string(),
        );
    fs::write(root.join(".synthetic"), b"isolated").unwrap();
    fs::write(&script, loader).unwrap();
    assert!(invoke(&node, &script, None));
    let issuer = "http://127.0.0.1:48991";
    let subject = "fixture-retired";
    let key = workspace_key(issuer, subject).unwrap();
    let trash = root.join("deleted-workspaces");
    files::directory(&trash).unwrap();
    files::directory(&trash.join(&key)).unwrap();
    files::save(
        &trash.join(format!("{key}.json")),
        &json!({"state":"confirmed","key":key,"subject":subject}),
    )
    .unwrap();
    let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), digest(b"test"), 1).unwrap();
    s.pg_system_id = Some(1);
    s.switched = true;
    s.begin_return();
    s.pg_offline = true;
    s.emergency = true;
    s.attempt = Some(Uuid::new_v4());
    let dirs = ProtectionDirs {
        edge: ProtectionDir {
            dir: root.join("edge"),
            user: "_nex_edge".into(),
        },
        workspace: ProtectionDir {
            dir: root.join("work"),
            user: "_nex_work".into(),
        },
    };
    files::directory(&dirs.edge.dir).unwrap();
    files::directory(&dirs.workspace.dir).unwrap();
    protections::prepare(&dirs, &s).unwrap();
    let input = return_check::inputs(&s, &dirs, None).unwrap();
    let candidate = s.candidate_dir(root).unwrap();
    let primary = root.join("primary");
    files::directory(&primary).unwrap();
    files::directory(&candidate).unwrap();
    for name in ["core.db", "runtime.db"] {
        files::copy(&root.join(name), &primary.join(name)).unwrap();
        files::copy(&primary.join(name), &candidate.join(name)).unwrap();
    }
    let retired = retain_retirements(root, issuer).unwrap();
    assert_eq!(
        files::hash(&candidate.join("core.db")).unwrap(),
        files::hash(&primary.join("core.db")).unwrap()
    );
    let mut ctx = json!({"version":2,"root":root,"batch_root":root,"candidate":candidate,
        "report":candidate.join("report.json"),"cut_id":s.cut_id,"cut_epoch":s.cut_epoch,
        "edge":s.edge,"wid":s.wid,"epoch":s.epoch(),"rollback_id":s.rollback_id,
        "pg_system_id":"1","offline":true,"emergency":true,"issuer":issuer,
        "vault":root.join("vault-key.bin"),"legacy_directory":root.join("legacy-directory.db"),
        "accounts":{(accounts::legacy_id(&key).to_string()):key},"retired_subjects":retired,
        "required_checks":return_check::CHECKS,"input":input});
    let run = |action: &str, ctx: &Value| {
        invoke(
            &node,
            &script,
            Some(json!({
        "action":action,"ctx":ctx,"snapshot":null,"log_issues":{},"records":[]})),
        )
    };
    assert!(run("sanitize", &ctx));
    ctx["report"] = json!(candidate.join("verify.json"));
    let mut changed = ctx.clone();
    changed["retired_subjects"] = json!([]);
    assert!(!run("verify", &changed));
    assert!(run("verify", &ctx));
    return_check::verify(&candidate, &input).unwrap();
    assert!(tombstones(&candidate, issuer).unwrap().contains(&key));
}
