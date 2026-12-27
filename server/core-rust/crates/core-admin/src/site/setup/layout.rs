use super::*;
use core_domain::domains::identity::{hash, sha as sha_bytes};
use rusqlite::{Connection, OpenFlags};
use std::collections::BTreeSet;

pub(crate) struct Identities {
    pub(super) main: Uuid,
    pub(super) edge: Uuid,
    pub(super) primary_key: String,
    pub(super) core: String,
    pub(super) accounts: BTreeMap<Uuid, String>,
}

fn id(tag: &str, value: &str) -> Uuid {
    let bytes = sha_bytes(format!("first-cut/{tag}/{value}").as_bytes());
    let mut v = [0; 16];
    v.copy_from_slice(&bytes[..16]);
    uuid::Builder::from_custom_bytes(v).into_uuid()
}

fn read_only(core: &Path) -> Result<Connection> {
    let path = core
        .to_str()
        .ok_or("non-UTF8 SQLite path")?
        .replace('%', "%25")
        .replace('?', "%3F")
        .replace('#', "%23")
        .replace('\\', "/");
    #[cfg(windows)]
    let path = format!("/{path}");
    Connection::open_with_flags(
        format!("file:{path}?mode=ro&immutable=1"),
        OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| "open checkpoint".into())
}
fn identity(dir: &Path) -> Result<(String, String)> {
    check_node(dir, true, GUI, 0o700)?;
    let core = dir.join("core.db");
    for file in [&core, &dir.join("runtime.db")] {
        check_node(file, false, GUI, 0)?;
    }
    // Installation reads only the last checkpoint for its rehearsal list.
    // Do not create or alter a live WAL/SHM pair, even on an empty directory.
    let db = read_only(&core)?;
    let (subject, public): (String, String) = db
        .query_row(
            "SELECT e.subject,w.core_id FROM identity_provider p
     JOIN external_identities e ON p.external_identity_id=e.id AND p.base_url=e.issuer
     JOIN workspaces w ON w.owner_user_id=e.user_id WHERE p.connected=1 AND e.status='active'
     AND e.revoked_at IS NULL AND e.issuer=? AND w.status='active' AND w.id='personal'",
            [ISSUER],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|_| "connected owner missing")?;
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
        let data = file(&path, ROOT, 0).map_err(|reason| format!("{name} {reason}"))?;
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
        let db = read_only(&dir.join("core.db"))?;
        for (table, owner) in [
            ("attachment_objects", "attachment_id"),
            ("cli_agent_images", "id"),
        ] {
            if !db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?)",
                    [table],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(|_| "object inventory")?
            {
                continue;
            }
            let sql = format!(
                "SELECT {owner},object_key,ciphertext_hash FROM {table} WHERE object_key IS NOT NULL ORDER BY 1"
            );
            let mut q = db.prepare(&sql).map_err(|_| "object inventory schema")?;
            let rows = q
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })
                .map_err(|_| "object inventory")?;
            for row in rows {
                let (id, key, sum) = row.map_err(|_| "object row")?;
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
    p.preview(preview);
    Ok(json!(files))
}

fn jobs(h: &Host, p: &mut Plan, original: &Path) -> Result<()> {
    let old = file(original, GUI, 0).map_err(|_| "original user launch agent")?;
    let content = std::str::from_utf8(&old).map_err(|_| "expected XML user plist")?;
    if !content.contains(&format!("<string>{LABEL}</string>")) {
        return Err("old Node launch label".into());
    }
    // Keep the LaunchAgent in its own GUI domain. Never install a second
    // copy into the system domain, load it or rewrite the user's job.
    p.put(
        &format!("launchd/{LABEL}.sha256"),
        ROOT,
        0o600,
        sha(&old).into_bytes(),
    );
    macro_rules! daemon{
        ($id:literal)=>{{
            let name=concat!("cn.nexorai.core.",$id,".plist");
            let bytes=include_str!(concat!("../../../../../ops/launchd/cn.nexorai.core.",$id,".plist"))
              .replace("\r\n","\n").replace("_nex_node",&h.desktop)
              .replace("<string>/Users/Shared/nexbot-local/pg17</string>","<string>/Users/Shared/nexbot-local/pg17</string>\n    <string>-c</string><string>config_file=/Users/Shared/nexbot-local/config/pg17/postgresql.conf</string>");
            p.daemon(name,bytes.into_bytes());
        }};
    }
    daemon!("legacy");
    daemon!("edge");
    daemon!("workspace");
    daemon!("export");
    daemon!("pg17");
    Ok(())
}

pub(super) fn assemble(h: &Host, p: &mut Plan) -> Result<(Identities, Value)> {
    let base = &h.base;
    let data = h.home.join("nexbot/data");
    let plist = h
        .home
        .join("Library/LaunchAgents")
        .join(format!("{LABEL}.plist"));
    let ids =
        accounts(&data).map_err(|s| format!("{s} (live SQLite checkpoint, retry if busy)"))?;
    if base.join("control/site.json").is_file() && base.join("control/operations.json").is_file() {
        for path in [
            "control/independent-export.bin",
            "config/routes.bin",
            "config/legacy.bin",
            "legacy/signing.bin",
        ] {
            if !base.join(path).is_file() {
                return Err(format!("existing installation missing {path}"));
            }
        }
    }
    let vault = data.join("vault-key.bin");
    let edge_root = base.join("config/edge-root.bin");
    let root = private_key(&vault, GUI).map_err(|_| "vault-key.bin")?;
    if private_key(&edge_root, h.edge).map_err(|_| "edge-root.bin")? != root {
        return Err("original root key mismatch".into());
    }
    for program in [
        "current/bin/core-edge",
        "current/bin/core-service",
        "node/bin/node",
        "node/core/service.js",
    ] {
        check_node(&base.join(program), false, ROOT, 0).map_err(|e| format!("{program} {e}"))?;
    }
    check_node(&h.node, false, ROOT, 0).map_err(|_| "Node executable")?;
    let manifest =
        file(&base.join("current/manifest.json"), ROOT, 0).map_err(|_| "release manifest")?;
    let _: Value = serde_json::from_slice(&manifest).map_err(|_| "release manifest JSON")?;
    for (name, user, mode) in [
        ("", ROOT, 0o755),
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
    p.socket_dir("run/workspace", h.work, h.work_callers);
    p.dir("run/drill", h.pg, 0o700);
    p.legacy_acl()?;
    let log = "control/logs/install-pg.log";
    if base
        .join(log)
        .try_exists()
        .map_err(|_| "install log metadata")?
    {
        check_node(&base.join(log), false, ROOT, 0o600)?;
    } else {
        p.put(log, ROOT, 0o600, vec![]);
    }
    for name in ["pg17", "drill"] {
        let path = format!("log/{name}/startup.log");
        if base.join(&path).try_exists().map_err(|_| "log metadata")? {
            check_node(&base.join(&path), false, h.pg, 0o600)?;
        } else {
            p.put(&path, h.pg, 0o600, vec![]);
        }
    }
    jobs(h, p, &plist)?;
    let (supervisor, programs) = scripts(h, p)?;
    p.put(
        "ops/README.md",
        ROOT,
        0o600,
        include_str!("../../../../../ops/setup/README.md")
            .replace("\r\n", "\n")
            .into_bytes(),
    );
    p.key("control/independent-export.bin", ROOT);
    p.key("config/routes.bin", h.edge);
    p.pair("legacy", h.edge)?;
    let (pg, peers) = postgres::templates(h, p, &ids)?;
    // The controller derives keys and writes config-<cut>.json after stopping Node.
    let directory = data.join("account-workspaces");
    let legacy_socket = base.join("legacy/legacy.sock");
    let work_socket = base.join("run/workspace/workspace.sock");
    let edge_socket = base.join("run/edge/edge.sock");
    let lc=p.config("legacy/config.json",GUI,&json!({
        "primaryWid":ids.main,"primaryKey":ids.primary_key,"publicCoreId":ids.core,"publicOrigin":h.origin,"issuer":ISSUER,
        "cutEpoch":1,"keyFile":base.join("legacy/signing.bin"),"directory":directory,"socket":legacy_socket,"accounts":[]
    }))?;
    let routing = base.join("config/routes.bin");
    let ec=p.config("config/edge.json",h.edge,&json!({
        "wid":ids.edge,"primaryWid":ids.main,"issuer":ISSUER,"publicCoreId":ids.core,"publicOrigin":h.origin,
        "address":"127.0.0.1:8799","socket":edge_socket,"legacySocket":legacy_socket,"workspaceSocket":work_socket,
        "routingKey":routing,"legacyKey":base.join("config/legacy.bin"),"rootKey":edge_root,
        "postgres":{"socket":base.join("run/pg"),"port":55432,"database":"nex_core","role":"nex_edge"},
        "protection":base.join("recovery/edge")
    }))?;
    let wc=p.config("config/workspace.json",h.work,&json!({
        "wid":ids.main,"edge":ids.edge,"socket":work_socket,"edgeSocket":edge_socket,
        "postgres":{"socket":base.join("run/pg"),"port":55432,"database":"nex_core","role":"nex_workspace"},
        "protection":base.join("recovery/workspace")
    }))?;
    let ops = json!({
        "uid":GUI,"label":LABEL,"plist":plist,"data":data,"node":h.node,
        "legacy_socket":legacy_socket,"work_socket":work_socket,"vault":vault,"edge_root":edge_root,"routing_key":routing,
        "legacy_directory":base.join("legacy/legacy-directory.db"),"export_key":base.join("control/independent-export.bin"),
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
    site["wid"] = json!(ids.main);
    site["edge"] = json!(ids.edge);
    site["release"] = json!(sha(&manifest));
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
    p.config("control/site.json", ROOT, &site)?;
    Ok((ids, peers))
}
