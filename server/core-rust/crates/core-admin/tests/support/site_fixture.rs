//! Synthetic host shared by the Windows installer and controller tests.
use super::setup::{self, Host};
use core_domain::domains::identity::hash;
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub(super) struct Temp(pub(super) PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let parent = std::env::temp_dir();
        if self.0.parent() == Some(parent.as_path())
            && self
                .0
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("setup-test-")
        {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
}
pub(super) fn put(path: &Path, body: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}
pub(super) fn account(path: &Path, name: &str) {
    fs::create_dir_all(path).unwrap();
    let db = rusqlite::Connection::open(path.join("core.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE identity_provider(connected,base_url,external_identity_id);
        CREATE TABLE external_identities(id,user_id,subject,status,revoked_at,issuer);
        CREATE TABLE workspaces(id,owner_user_id,core_id,status);
        INSERT INTO identity_provider VALUES(1,'https://user.nexorai.com.cn','i');
        CREATE TABLE attachment_objects(attachment_id,object_key,ciphertext_hash);
        INSERT INTO attachment_objects VALUES('a','version','sum');",
    )
    .unwrap();
    db.execute("INSERT INTO external_identities VALUES('i','o',?,'active',NULL,'https://user.nexorai.com.cn')",[name]).unwrap();
    db.execute(
        "INSERT INTO workspaces VALUES('personal','o',?,'active')",
        [name],
    )
    .unwrap();
    rusqlite::Connection::open(path.join("runtime.db"))
        .unwrap()
        .execute_batch("CREATE TABLE projections(id);")
        .unwrap();
}
pub(super) fn write_legacy_launch(
    home: &Path,
    runtime_env_json: Option<&[u8]>,
    plist_env: &[(&str, &str)],
) {
    let root_dir = home.join("nexbot");
    let launcher = root_dir.join("run-core.py");
    let root_posix = root_dir.to_str().unwrap().replace('\\', "/");
    let script = format!(
        "import os,json,pathlib\n\
root=pathlib.Path('{root_posix}')\n\
env=os.environ.copy()\n\
env.update(json.loads((root/'config/runtime-env.json').read_text()))\n\
env['PATH']='/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin'\n\
os.chdir(root/'releases/release-fixture')\n\
os.execve('/usr/local/bin/node',['/usr/local/bin/node',str(root/'releases/release-fixture/core/service.js'),'start','--account-workspaces'],env)\n"
    );
    put(&launcher, script.as_bytes());
    let env_xml = if plist_env.is_empty() {
        String::new()
    } else {
        let mut inner = String::new();
        for (k, v) in plist_env {
            inner.push_str(&format!("    <key>{k}</key><string>{v}</string>\n"));
        }
        format!("  <key>EnvironmentVariables</key>\n  <dict>\n{inner}  </dict>\n")
    };
    let launcher_xml = launcher
        .to_str()
        .unwrap()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>cn.nexorai.nexbot-core</string>
  <key>ProgramArguments</key>
  <array>
    <string>/usr/bin/python3</string>
    <string>{launcher_xml}</string>
  </array>
{env_xml}  <key>RunAtLoad</key><true/>
</dict>
</plist>
"#
    );
    put(
        &home.join("Library/LaunchAgents/cn.nexorai.nexbot-core.plist"),
        plist.as_bytes(),
    );
    if let Some(body) = runtime_env_json {
        put(&home.join("nexbot/config/runtime-env.json"), body);
    } else {
        put(
            &home.join("nexbot/config/runtime-env.json"),
            b"{\"NEX_CORE_PUBLIC_ORIGIN\":\"https://localhost\"}\n",
        );
    }
}
pub(super) fn site_fixture(n: usize, profile: setup::profile::Profile) -> (Temp, Host) {
    let drill = profile == setup::profile::DRILL;
    let root = Temp(std::env::temp_dir().join(format!("setup-test-{}", Uuid::new_v4())));
    let base = root.0.join(Path::new(profile.root).file_name().unwrap());
    let home = root.0.join("desktop");
    let data = if drill {
        base.join("source")
    } else {
        home.join("nexbot/data")
    };
    let node = if drill {
        base.join("node/bin/node")
    } else {
        root.0.join("node")
    };
    for name in [
        "current/bin/core-edge",
        "current/bin/core-service",
        "current/bin/probes",
        "current/bin/importer",
        "current/bin/return-cleaner.mjs",
        "current/bin/core-admin",
        "current/migrations/0001_fixture.sql",
        "node/bin/node",
        "node/core/service.js",
    ] {
        put(&base.join(name), b"{}");
    }
    put(&base.join("node/core/workspaces.js"), b"fixture-workspaces");
    for name in ["index.html", "personal.html"] {
        put(&base.join("current/ui").join(name), b"<html>fixture</html>");
    }
    put(
        &base.join("current/ui/html-preview.html"),
        b"<html>preview</html>",
    );
    put(&base.join("current/ui/assets/main.js"), b"fixture-ui");
    // Fixed release sample shared with the controller and service tests.
    // No digest here comes from the tree under inspection.
    put(
        &base.join("current/manifest.json"),
        include_bytes!("site-manifest.json"),
    );
    put(&node, b"node");
    if !drill {
        write_legacy_launch(&home, None, &[]);
        let selected = home.join("nexbot/releases/release-fixture/core");
        put(&selected.join("service.js"), b"{}");
        put(&selected.join("workspaces.js"), b"fixture-workspaces");
    }
    put(&base.join("config/edge-root.bin"), &[49; 32]);
    put(&base.join("config/workspace-root.bin"), &[49; 32]);
    put(&data.join("vault-key.bin"), &[49; 32]);
    account(&data, "owner");
    fs::create_dir_all(data.join("account-workspaces")).unwrap();
    for i in 0..n {
        let name = format!("subject-{i}");
        let key = hash(&serde_json::json!(["https://user.nexorai.com.cn", name]).to_string());
        account(&data.join("account-workspaces").join(key), &name);
    }
    (
        root,
        Host {
            profile,
            base,
            home,
            node,
            origin: if drill {
                "https://127.0.0.1:18799".into()
            } else {
                "https://localhost".into()
            },
            desktop: "operator".into(),
            edge: 71,
            work: 72,
            pg: 73,
            clients: 74,
            edge_callers: 75,
            work_callers: 76,
        },
    )
}
