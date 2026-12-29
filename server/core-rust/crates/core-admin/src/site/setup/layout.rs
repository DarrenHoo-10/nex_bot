use super::*;
use core_domain::domains::identity::hash;
pub(super) use core_domain::site::account::first_cut_id as id;
use rusqlite::{Connection, OpenFlags};
use std::collections::BTreeSet;

pub(crate) struct Identities {
    pub(super) main: Uuid,
    pub(super) edge: Uuid,
    pub(super) primary_key: String,
    pub(super) core: String,
    pub(super) accounts: BTreeMap<Uuid, String>,
}

// The live preview is a GUI-user observation. The controller will read
// a different, closed backup for the actual import.
#[cfg(target_os = "macos")]
fn query(core: &Path, sql: &str) -> Result<Vec<Vec<String>>> {
    use std::process::{Command, Stdio};
    check_node(core, false, GUI, 0)?;
    // A staged drill has not granted traversal yet. Only its first,
    // stopped synthetic input may use the immutable reader as root.
    if core.starts_with(Path::new(DRILL.root).join("source"))
        && !Path::new(DRILL.root)
            .join("control/site.json")
            .try_exists()
            .map_err(|_| "site metadata")?
    {
        return closed_query(core, sql);
    }
    let out = Command::new("/usr/bin/sudo")
        .env_clear()
        .args([
            "-n",
            "-u",
            "#501",
            "--",
            "/usr/bin/sqlite3",
            "-batch",
            "-readonly",
            "-init",
            "/dev/null",
            "-noheader",
            "-list",
        ])
        .arg(core)
        .arg(sql)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|_| "read live inventory as Node user")?;
    if !out.status.success() {
        return Err("live inventory unavailable, retry as Node user".into());
    }
    std::str::from_utf8(&out.stdout)
        .map_err(|_| "inventory encoding")?
        .lines()
        .map(|line| serde_json::from_str(line).map_err(|_| "inventory row".into()))
        .collect()
}

#[cfg(not(target_os = "macos"))]
fn query(core: &Path, sql: &str) -> Result<Vec<Vec<String>>> {
    closed_query(core, sql)
}

fn closed_query(core: &Path, sql: &str) -> Result<Vec<Vec<String>>> {
    check_node(core, false, GUI, 0)?;
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut side = core.as_os_str().to_owned();
        side.push(suffix);
        if !matches!(fs::symlink_metadata(side),Err(e) if e.kind()==std::io::ErrorKind::NotFound) {
            return Err("unclosed preview database".into());
        }
    }
    let path = core
        .to_str()
        .ok_or("non-UTF8 SQLite path")?
        .replace('%', "%25")
        .replace('?', "%3F")
        .replace('#', "%23")
        .replace('\\', "/");
    #[cfg(windows)]
    let path = format!("/{path}");
    let db = Connection::open_with_flags(
        format!("file:{path}?mode=ro&immutable=1"),
        OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| "open checkpoint")?;
    let mut q = db.prepare(sql).map_err(|_| "inventory query")?;
    q.query_map([], |r| r.get::<_, String>(0))
        .map_err(|_| "inventory read")?
        .map(|r| {
            serde_json::from_str(&r.map_err(|_| "inventory column")?)
                .map_err(|_| "inventory row".into())
        })
        .collect()
}
fn identity(dir: &Path) -> Result<(String, String)> {
    check_node(dir, true, GUI, 0o700)?;
    let core = dir.join("core.db");
    for file in [&core, &dir.join("runtime.db")] {
        check_node(file, false, GUI, 0)?;
    }
    let mut rows = query(
        &core,
        &format!(
            "SELECT json_array(e.subject,w.core_id) FROM identity_provider p
     JOIN external_identities e ON p.external_identity_id=e.id AND p.base_url=e.issuer
     JOIN workspaces w ON w.owner_user_id=e.user_id WHERE p.connected=1 AND e.status='active'
     AND e.revoked_at IS NULL AND e.issuer='{ISSUER}' AND w.status='active' AND w.id='personal'"
        ),
    )?;
    if rows.len() != 1 {
        return Err("connected owner missing".into());
    }
    let [subject, public]: [String; 2] =
        rows.remove(0).try_into().map_err(|_| "identity columns")?;
    if subject.is_empty() || public.is_empty() {
        return Err("empty identity".into());
    }
    Ok((hash(&json!([ISSUER, subject]).to_string()), public))
}

fn accounts(data: &Path) -> Result<Identities> {
    let (primary_key, core) = identity(data)
        .map_err(|reason| format!("primary {reason} (retry after a live checkpoint)"))?;
    let dir = data.join("account-workspaces");
    check_node(&dir, true, GUI, 0o700).map_err(|_| "account-workspaces permissions")?;
    let mut entries = BTreeMap::new();
    let mut seen = BTreeSet::from([core.clone()]);
    for entry in fs::read_dir(dir).map_err(|_| "account-workspaces scan")? {
        let entry = entry.map_err(|_| "account directory entry")?;
        let key = entry
            .file_name()
            .into_string()
            .map_err(|_| "invalid directory name")?;
        if !valid_hex(&key) || key == primary_key {
            return Err("invalid account directory".into());
        }
        let (actual, account) =
            identity(&entry.path()).map_err(|reason| format!("account {} {reason}", &key[..12]))?;
        if actual != key || !seen.insert(account) {
            return Err(format!("account {} mismatch", &key[..12]));
        }
        entries.insert(id("legacy", &key), key);
    }
    Ok(Identities {
        main: id("primary", &primary_key),
        edge: id("edge", &primary_key),
        primary_key,
        core,
        accounts: entries,
    })
}
fn valid_hex(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

fn scripts(h: &Host, p: &mut Plan) -> Result<(String, BTreeMap<&'static str, Value>)> {
    let mut programs = BTreeMap::new();
    macro_rules! script {
        ($name:literal,$mode:expr) => {
            programs.insert(
                $name,
                (
                    $mode,
                    include_str!(concat!("../../../../../ops/", $name)).replace("\r\n", "\n"),
                ),
            );
        };
    }
    script!("core-site", 0o700);
    script!("core-launch", 0o755);
    script!("core-switch", 0o700);
    script!("hooks/evidence", 0o700);
    script!("hooks/import", 0o700);
    script!("hooks/inspect", 0o700);
    script!("hooks/node-fence", 0o700);
    script!("hooks/node-return", 0o700);
    script!("hooks/offline", 0o700);
    script!("hooks/traffic", 0o700);
    let mut supervisor = String::new();
    for (name, (mode, mut script)) in programs {
        if name == "core-launch" {
            script = script
                .replace("/run/workspace.sock", "/run/workspace/workspace.sock")
                .replace("/run/edge.sock", "/run/edge/edge.sock");
            let hook = include_str!("legacy-socket.sh").replace("\r\n", "\n");
            let exec = "exec \"$base/node/bin/node\"";
            if !script.contains(exec) {
                return Err("legacy launcher mismatch".into());
            }
            script = script.replacen(exec, &format!("{hook}\n{exec}"), 1);
        }
        if name == "core-site" {
            let hook = include_str!("dispatch.sh").replace("\r\n", "\n");
            if !script.contains("export PATH\n") {
                return Err("dispatcher template".into());
            }
            script = script.replacen("export PATH\n", &format!("export PATH\n{hook}\n"), 1);
        }
        script = h.profile.render(&script);
        if name == "core-site" {
            supervisor = sha(script.as_bytes());
        }
        if name.starts_with("hooks/") {
            p.put(
                &format!("ops/{name}.sha256"),
                ROOT,
                0o600,
                sha(script.as_bytes()).into_bytes(),
            );
        }
        p.put(&format!("ops/{name}"), ROOT, mode, script.into_bytes());
    }
    let mut binaries = BTreeMap::new();
    for name in ["core-admin", "return-cleaner.mjs", "probes", "importer"] {
        let path = h.base.join("current/bin").join(name);
        let mode = if name == "core-admin" { 0o755 } else { 0 };
        let data = p
            .source(&path, ROOT, mode)
            .map_err(|reason| format!("{name} {reason}"))?;
        if data.is_empty() {
            return Err(format!("empty {name}"));
        }
        binaries.insert(
            name,
            json!({"path":h.base.join("ops").join(name),"sha256":sha(&data)}),
        );
        p.put(&format!("ops/{name}"), ROOT, 0o700, data);
    }
    Ok((supervisor, binaries))
}

fn inventories(
    h: &Host,
    p: &mut Plan,
    ids: &Identities,
    data: &Path,
    configs: Value,
) -> Result<Value> {
    let mut files = BTreeMap::new();
    let mut add = |name: &str, value: Value| -> Result<()> {
        let path = format!("control/inventory/{name}.json");
        p.config(&path, ROOT, &value)?;
        files.insert(name.to_owned(), h.base.join(path));
        Ok(())
    };
    add("configuration", configs)?;
    let intents = data.join("deleted-workspaces");
    let mut deletions = BTreeMap::new();
    if intents.try_exists().map_err(|_| "deletion directory")? {
        check_node(&intents, true, GUI, 0)?;
        for e in fs::read_dir(&intents).map_err(|_| "deletion directory")? {
            let path = e.map_err(|_| "deletion entry")?.path();
            let key = path
                .file_stem()
                .and_then(|s| s.to_str())
                .ok_or("deletion name")?;
            if !valid_hex(key) || path.extension().is_none_or(|e| e != "json") {
                return Err("invalid deletion entry".into());
            }
            let body = file(&path, GUI, 0)?;
            let value: Value =
                serde_json::from_slice(&body).map_err(|_| "invalid deletion intent")?;
            if value["key"] != key
                || !matches!(
                    value["state"].as_str(),
                    Some("confirmed" | "unknown" | "prepared")
                )
            {
                return Err("invalid deletion scope".into());
            }
            deletions.insert(key.to_string(), value);
        }
    }
    add(
        "deletion_intents",
        json!({"source":intents,"capture":"stopped"}),
    )?;
    let mut objects = BTreeMap::new();
    for dir in std::iter::once(data.to_path_buf()).chain(
        ids.accounts
            .values()
            .map(|k| data.join("account-workspaces").join(k)),
    ) {
        let db = dir.join("core.db");
        for (table, owner) in [
            ("attachment_objects", "attachment_id"),
            ("cli_agent_images", "id"),
        ] {
            if query(&db,&format!("SELECT json_array(name) FROM sqlite_master WHERE type='table' AND name='{table}'"))?.is_empty() {continue;}
            let sql = format!(
                "SELECT json_array({owner},object_key,ciphertext_hash) FROM {table} WHERE object_key IS NOT NULL ORDER BY 1"
            );
            for row in query(&db, &sql)? {
                let [id, key, sum]: [String; 3] =
                    row.try_into().map_err(|_| "object inventory columns")?;
                if let Some(old) = objects.insert(key.clone(), json!({"id":id,"sha256":sum}))
                    && old["sha256"] != sum
                {
                    return Err("conflicting object versions".into());
                }
            }
        }
    }
    add(
        "object_versions",
        json!({"source":data,"capture":"stopped"}),
    )?;
    add(
        "handoff",
        json!({"initial_epoch":1,"wid":ids.main,"edge":ids.edge}),
    )?;
    let mut protected = BTreeMap::new();
    for (name, user) in [("edge", h.edge), ("workspace", h.work)] {
        let dir = h.base.join("recovery").join(name);
        if dir.try_exists().map_err(|_| "protection directory")? {
            check_node(&dir, true, user, 0o700)?;
            for e in fs::read_dir(&dir).map_err(|_| "protection directory")? {
                let path = e.map_err(|_| "protection log")?.path();
                protected.insert(path.clone(), sha(&file(&path, user, 0o600)?));
            }
        }
    }
    add(
        "protection",
        json!({"directory":h.base.join("recovery"),"edge":ids.edge,"wid":ids.main}),
    )?;
    // Never pin a moving account or object set into the install contract.
    // Content addressing makes a fresh sample idempotent and never overwrites an older one.
    let preview = encode(
        &json!({"accounts":ids.accounts,"deletion_intents":deletions,
      "object_versions":objects,"protection":protected}),
    )?;
    if supply::has_preview(&h.base)? {
        p.checkpoint();
    }
    p.preview(preview);
    Ok(json!(files))
}

fn jobs(h: &Host, p: &mut Plan, original: &Path) -> Result<legacy_env::LegacyEnv> {
    let label = h.profile.label;
    let old = if h.profile == DRILL {
        // The old production LaunchAgent can contain credentials. Generate
        // this one entirely from the synthetic installation, without reading it.
        let script = h.profile.render(include_str!("drill-node.plist"));
        p.put(
            &format!("launchd/{label}.plist"),
            ROOT,
            0o600,
            script.as_bytes().to_vec(),
        );
        Zeroizing::new(script.into_bytes())
    } else {
        Zeroizing::new(
            p.source(original, GUI, 0)
                .map_err(|_| "original user launch agent")?,
        )
    };
    p.put(
        &format!("launchd/{label}.sha256"),
        ROOT,
        0o600,
        sha(&old).into_bytes(),
    );
    let legacy = legacy_env::resolve(
        &old,
        label,
        Some(&h.home),
        &h.base,
        h.profile == DRILL,
        |path| {
            p.source(path, GUI, 0)
                .map(Zeroizing::new)
                .map_err(|reason| format!("legacy launch input {reason}"))
        },
    )?;
    if let Some(launcher_sum) = &legacy.launcher_sha256 {
        p.put(
            &format!("launchd/{label}.launcher.sha256"),
            ROOT,
            0o600,
            launcher_sum.as_bytes().to_vec(),
        );
    } else {
        p.absent(&format!("launchd/{label}.launcher.sha256"))?;
    }
    if let Some(env_sum) = &legacy.runtime_env_sha256 {
        p.put(
            &format!("launchd/{label}.runtime-env.sha256"),
            ROOT,
            0o600,
            env_sum.as_bytes().to_vec(),
        );
    } else {
        p.absent(&format!("launchd/{label}.runtime-env.sha256"))?;
    }
    if let Some(creds) = &legacy.google_credentials {
        p.put(
            &format!("launchd/{label}.google-credentials.sha256"),
            ROOT,
            0o600,
            creds.sha256.as_bytes().to_vec(),
        );
        p.put(
            "config/workspace-google-credentials.json",
            h.work,
            0o400,
            creds.bytes.as_slice().to_vec(),
        );
        p.put(
            "legacy/google-credentials.json",
            GUI,
            0o400,
            creds.bytes.as_slice().to_vec(),
        );
    } else {
        p.absent(&format!("launchd/{label}.google-credentials.sha256"))?;
        p.absent("config/workspace-google-credentials.json")?;
        p.absent("legacy/google-credentials.json")?;
    }
    p.put(
        "config/edge.env",
        h.edge,
        0o600,
        legacy.edge_env.as_slice().to_vec(),
    );
    p.put(
        "config/workspace.env",
        h.work,
        0o600,
        legacy.workspace_env.as_slice().to_vec(),
    );
    p.put(
        "legacy/legacy.env",
        GUI,
        0o600,
        legacy.legacy_env.as_slice().to_vec(),
    );
    p.put(
        &format!("launchd/{label}.edge-env.sha256"),
        ROOT,
        0o600,
        sha(&legacy.edge_env).into_bytes(),
    );
    p.put(
        &format!("launchd/{label}.workspace-env.sha256"),
        ROOT,
        0o600,
        sha(&legacy.workspace_env).into_bytes(),
    );
    p.put(
        &format!("launchd/{label}.legacy-env.sha256"),
        ROOT,
        0o600,
        sha(&legacy.legacy_env).into_bytes(),
    );
    macro_rules! daemon{
        ($id:literal)=>{{
            let name=format!("{}.plist",h.profile.job($id));
            let bytes=include_str!(concat!("../../../../../ops/launchd/cn.nexorai.core.",$id,".plist"))
              .replace("\r\n","\n").replace("_nex_node",&h.desktop)
              .replace("<string>/Users/Shared/nexbot-local/pg17</string>","<string>/Users/Shared/nexbot-local/pg17</string>\n    <string>-c</string><string>config_file=/Users/Shared/nexbot-local/config/pg17/postgresql.conf</string>");
            p.daemon(&name,h.profile.render(&bytes).into_bytes());
        }};
    }
    daemon!("legacy");
    daemon!("edge");
    daemon!("workspace");
    daemon!("export");
    daemon!("pg17");
    Ok(legacy)
}

pub(super) struct Assembly {
    pub ids: Identities,
    pub peers: Value,
    pub template_sha256: String,
    pub site: crate::switch::host::Site,
}

pub(super) fn assemble(h: &Host, p: &mut Plan) -> Result<Assembly> {
    let base = &h.base;
    let data = h.data();
    let plist = h.node_plist();
    let mut ids = accounts(&data).map_err(|s| format!("{s} (retry if live SQLite is busy)"))?;
    h.marker(p, &mut ids)?;
    supply::check_core(&ids.core, ids.main, &ids.primary_key)?;
    let vault = data.join("vault-key.bin");
    let edge_root = base.join("config/edge-root.bin");
    for program in ["current/bin/core-edge", "current/bin/core-service"] {
        p.pin_file(&base.join(program), ROOT, 0o755)
            .map_err(|e| format!("{program} {e}"))?;
    }
    p.migrations()?;
    p.pin_file(&base.join("node/bin/node"), ROOT, 0)?;
    if h.profile != DRILL {
        p.pin_file(&h.node, ROOT, 0)
            .map_err(|_| "Node executable")?;
    }
    for (name, user, mode) in [
        ("", ROOT, 0o700),
        ("ops", ROOT, 0o755),
        ("ops/hooks", ROOT, 0o700),
        ("config", ROOT, 0o711),
        ("control", ROOT, 0o700),
        ("control/inventory", ROOT, 0o700),
        ("control/preflight", ROOT, 0o700),
        ("control/return-exports", ROOT, 0o700),
        ("control/logs", ROOT, 0o700),
        ("control/drills", ROOT, 0o700),
        ("permits", ROOT, 0o755),
        ("run", ROOT, 0o755),
        ("recovery", ROOT, 0o711),
        ("recovery/edge", h.edge, 0o700),
        ("recovery/workspace", h.work, 0o700),
        ("legacy", GUI, 0o700),
        ("legacy/keys", GUI, 0o700),
        ("legacy/cuts", GUI, 0o700),
        ("launchd", ROOT, 0o700),
        ("log", ROOT, 0o711),
        ("log/edge", h.edge, 0o700),
        ("log/workspace", h.work, 0o700),
        ("log/legacy", GUI, 0o700),
        ("log/pg17", h.pg, 0o700),
        ("log/drill", h.pg, 0o700),
    ] {
        p.dir(name, user, mode);
    }
    p.socket_dir("run/pg", h.pg, h.clients);
    p.socket_dir("run/edge", h.edge, h.edge_callers);
    p.dir("run/probes", h.edge, 0o700);
    p.socket_dir("run/workspace", h.work, h.work_callers);
    p.dir("run/drill", h.pg, 0o700);
    p.legacy_acl()?;
    p.log("control/logs/install-pg.log", ROOT);
    for name in ["pg17", "drill"] {
        p.log(&format!("log/{name}/startup.log"), h.pg);
    }
    let legacy_env = jobs(h, p, &plist)?;
    let release = if h.profile == DRILL {
        release::verify(base)?
    } else {
        let service = legacy_env
            .launcher_service
            .as_deref()
            .ok_or("production requires the pinned Node launcher")?;
        release::with_launcher(base, service)?
    };
    let origin = if h.profile == DRILL {
        h.origin.clone()
    } else {
        let from_legacy = legacy_env
            .public_origin
            .clone()
            .ok_or_else(|| "missing NEX_CORE_PUBLIC_ORIGIN in legacy environment".to_owned())?;
        if !h.origin.is_empty() && h.origin != from_legacy {
            return Err("NEX_CORE_PUBLIC_ORIGIN mismatch with legacy environment".into());
        }
        from_legacy
    };
    let shared_feishu_app_id = legacy_env.shared_feishu_app_id;
    let (supervisor, programs) = scripts(h, p)?;
    let manual = include_str!("../../../../../ops/setup/README.md").replace("\r\n", "\n");
    let installed = if h.profile == DRILL {
        let (_, drill) = manual.split_once("## 独立演练站点").ok_or("drill guide")?;
        let (guide, _) = drill
            .split_once("每个站点的恢复集群")
            .ok_or("drill guide")?;
        format!("# 独立演练站点{guide}")
    } else {
        manual
    };
    p.put("ops/README.md", ROOT, 0o600, installed.into_bytes());
    // Keep collecting independent configuration conflicts before review.
    if let Err(issue) = supply::keys(base, &data, h.edge, h.work, Some(p)) {
        p.reject(issue);
    }
    let (pg, peers) = postgres::templates(h, p, &ids)?;
    // The controller binds final cut fields only after Node has stopped.
    let directory = data.join("account-workspaces");
    let legacy_socket = base.join("legacy/legacy.sock");
    let work_socket = base.join("run/workspace/workspace.sock");
    let mut legacy_json = json!({
        "primaryWid":ids.main,"primaryKey":ids.primary_key,"publicCoreId":ids.core,"publicOrigin":origin,"issuer":ISSUER,
        "cutEpoch":1,"keyFile":base.join("legacy/signing.bin"),"directory":directory,"socket":legacy_socket,"accounts":[]
    });
    if let Some(app_id) = &shared_feishu_app_id {
        legacy_json["sharedFeishuAppId"] = json!(app_id);
    }
    let lc = p.config("legacy/config.json", GUI, &legacy_json)?;
    let routing = base.join("config/routes.bin");
    let (edge, workspace) = supply::templates(
        base,
        h.profile,
        &supply::Inputs {
            main: ids.main,
            edge: ids.edge,
            core: &ids.core,
            release: &release,
            origin: &origin,
            shared: shared_feishu_app_id.as_deref(),
        },
    );
    let ec = p.config("config/edge.json", h.edge, &edge)?;
    let wc = p.config("config/workspace.json", h.work, &workspace)?;
    let ops = json!({
        "shared_feishu_app_id":shared_feishu_app_id,
        "job_prefix":h.profile.prefix,"http_port":h.profile.http,
        "uid":GUI,"label":h.profile.label,"plist":plist,"data":data,"node":h.node,
        "legacy_socket":legacy_socket,"work_socket":work_socket,"vault":vault,"edge_root":edge_root,"routing_key":routing,
        "legacy_directory":base.join("legacy/cuts"),"export_key":base.join("control/independent-export.bin"),
        "issuer":ISSUER,"primary_account":ids.primary_key,
        "importer":programs["importer"],"cleaner":programs["core-admin"],"exporter":programs["core-admin"],
        "cleaner_js":programs["return-cleaner.mjs"],"probes":programs["probes"],
        "export_directory":base.join("control/return-exports"),"export_role":"nex_return_reader","pg_data":base.join("pg17")
    });
    let operations = p.config("control/operations.json", ROOT, &ops)?;
    let inputs = inventories(
        h,
        p,
        &ids,
        &data,
        json!({"edge":ec,"workspace":wc,"legacy":lc,"operations":operations}),
    )?;
    let mut site: Value =
        serde_json::from_str(include_str!("../../../../../ops/site.example.json"))
            .map_err(|_| "site template")?;
    site["mode"] = json!(h.profile.name);
    site["wid"] = json!(ids.main);
    site["edge"] = json!(ids.edge);
    site["release"] = json!(release);
    site["supervisor"] = json!(base.join("ops/core-site"));
    site["supervisor_sha256"] = json!(supervisor);
    site["operations_sha256"] = json!(operations);
    site["postgres"] = pg;
    for name in ["edge", "workspace"] {
        site["protection"][name]["dir"] = json!(base.join("recovery").join(name));
    }
    site["inventory"] = json!({"main":data.join("core.db"),"runtime":data.join("runtime.db"),
        "forget_journal":data.join("forget-journal.json"),"accounts":{},"databases":{},
        "files":inputs,"budget":site["inventory"]["budget"]});
    let policy = template::sha256(&site, &ops).map_err(str::to_owned)?;
    p.put(
        "control/template.sha256",
        ROOT,
        0o600,
        policy.as_bytes().to_vec(),
    );
    // A cluster can be initialized only after the whole staged plan.
    for name in ["pg17", "drill"] {
        if base
            .join(name)
            .try_exists()
            .map_err(|_| "cluster metadata")?
        {
            p.checkpoint();
        }
    }
    p.config("control/site.json", ROOT, &site)?;
    Ok(Assembly {
        ids,
        peers,
        template_sha256: policy,
        site: serde_json::from_value(site).map_err(|_| "invalid static site")?,
    })
}
