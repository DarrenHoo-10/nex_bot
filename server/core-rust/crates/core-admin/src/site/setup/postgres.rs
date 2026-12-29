use super::*;
use layout::Identities;

// core-site and the importer run as root. The desktop account is only
// used for Node. Each import login is bound to one control.principal.
const CONTROLLER: &str = "nex_controller";
const EDGE_IMPORT: &str = "nex_import_edge";
const WORK_IMPORT: &str = "nex_import_workspace";
const CLIENTS: &[(&str, &str)] = &[
    ("_nex_edge", "nex_edge"),
    ("_nex_work", "nex_workspace"),
    ("_nex_shadow", "nex_shadow"),
    ("root", CONTROLLER),
    ("root", EDGE_IMPORT),
    ("root", WORK_IMPORT),
    ("root", "nex_return_reader"),
    ("root", "nex_backup"),
];
fn grants(ids: &Identities) -> Result<String> {
    if !ids
        .core
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
    {
        return Err("noncanonical public Core id".into());
    }
    Ok(include_str!("grants.sql")
        .replace("\r\n", "\n")
        .replace("@MAIN@", &ids.main.to_string())
        .replace("@EDGE@", &ids.edge.to_string())
        .replace("@KEY@", &ids.primary_key)
        .replace("@CORE@", &ids.core))
}
pub(super) fn templates(h: &Host, p: &mut Plan, ids: &Identities) -> Result<(Value, Value)> {
    let mut mappings = BTreeMap::new();
    for (name, db, admin, socket, port) in [
        ("pg17", "nex_core", "nex_bootstrap", "pg", h.profile.primary),
        (
            "drill",
            "nex_drill",
            "nex_restore_admin",
            "drill",
            h.profile.restore,
        ),
    ] {
        let data = h.base.join(name);
        if data.try_exists().map_err(|_| "cluster metadata")? {
            check_node(&data, true, h.pg, 0o700)?;
            if file(&data.join("PG_VERSION"), h.pg, 0).map_err(|_| "incomplete cluster")? != b"17\n"
                || !h.base.join(format!("control/{name}.owner")).is_file()
                || check_node(&data.join("global/pg_control"), false, h.pg, 0).is_err()
            {
                return Err(format!("{name} is not a managed PG17 cluster"));
            }
        }
        p.put(
            &format!("control/{name}.owner"),
            ROOT,
            0o600,
            format!("{admin} {db} {}", ids.main).into_bytes(),
        );
        let mut ident = format!("nex _nex_pg {admin}\n");
        let mut hba = format!("local postgres,{db} {admin} peer map=nex\n");
        if name == "pg17" {
            for (user, role) in CLIENTS {
                ident.push_str(&format!("nex {user} {role}\n"));
                hba.push_str(&format!("local {db} {role} peer map=nex\n"));
            }
            hba.push_str("local postgres nex_backup peer map=nex\n");
        } else {
            ident.push_str("nex root nex_restore_admin\n");
        }
        hba.push_str(
            "local all all reject\nhost all all 0.0.0.0/0 reject\nhost all all ::0/0 reject\n",
        );
        // Use precisely the rendered files, including the additional
        // postgres database rule for the backup client.
        mappings.insert(
            name,
            json!({
                "socket":h.base.join("run").join(socket),"port":port,
                "pg_ident":ident.lines().collect::<Vec<_>>(),
                "pg_hba":hba.lines().collect::<Vec<_>>()
            }),
        );
        let dir = format!("config/{name}");
        p.dir(&dir, h.pg, 0o700);
        for (path, content) in [("pg_hba.conf", hba), ("pg_ident.conf", ident)] {
            p.put(&format!("{dir}/{path}"), h.pg, 0o600, content.into_bytes());
        }
        let mut settings = include_str!("../../../../../ops/postgresql.conf")
            .replace("\r\n", "\n")
            .replace("/run/pg", &format!("/run/{socket}"))
            .replace("/log/pg17", &format!("/log/{name}"))
            .replace("port = 55432", &format!("port = {port}"));
        if name == "drill" {
            settings = settings
                .replace(
                    "unix_socket_permissions = 0770",
                    "unix_socket_permissions = 0700",
                )
                .replace(
                    "unix_socket_group = '_nex_pg_clients'",
                    "unix_socket_group = ''",
                );
        }
        settings.push_str(&format!(
            "\nhba_file = '{BASE}/{dir}/pg_hba.conf'\nident_file = '{BASE}/{dir}/pg_ident.conf'\n"
        ));
        p.put(
            &format!("{dir}/postgresql.conf"),
            h.pg,
            0o600,
            h.profile.render(&settings).into_bytes(),
        );
    }
    p.put("control/grants.sql", ROOT, 0o600, grants(ids)?.into_bytes());
    p.put(
        "ops/pg-migrate",
        h.pg,
        0o700,
        h.profile
            .render(&include_str!("migrate.sh").replace("\r\n", "\n"))
            .into_bytes(),
    );
    Ok((
        json!({"bin":PG,
        "source":{"socket":h.base.join("run/pg"),"port":h.profile.primary,"database":"nex_core","role":CONTROLLER},
        "restore":{"socket":h.base.join("run/drill"),"port":h.profile.restore,"database":"nex_drill","role":"nex_restore_admin"},
        "backup_role":"nex_backup"}),
        json!(mappings),
    ))
}

const INSTALL_LOG: &str = "control/logs/install-pg.log";

fn admin_log(site: Profile) -> Result<std::fs::File> {
    let path = Path::new(site.root).join(INSTALL_LOG);
    check_node(&path, false, ROOT, 0o600)?;
    let mut opts = std::fs::OpenOptions::new();
    opts.append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    opts.open(path).map_err(|_| "installation log".into())
}

pub(super) fn configure(h: &Host, ids: &Identities, apply: bool) -> Result<()> {
    configure_inner(h, ids, apply)
        .map_err(|e| format!("{e} (log: {}/{INSTALL_LOG})", h.profile.root))
}
fn configure_inner(h: &Host, ids: &Identities, apply: bool) -> Result<()> {
    if !apply {
        return Ok(());
    }
    let site = h.profile;
    if !cfg!(target_os = "macos") || !site.root_matches(&h.base) {
        return Err("live PG requires macOS".into());
    }
    let base = site.root;
    for (name, db, admin, socket, port) in [
        (
            "pg17",
            "nex_core",
            "nex_bootstrap",
            "pg",
            site.primary.to_string(),
        ),
        (
            "drill",
            "nex_drill",
            "nex_restore_admin",
            "drill",
            site.restore.to_string(),
        ),
    ] {
        let port = port.as_str();
        let data = h.base.join(name);
        let sock = format!("{base}/run/{socket}");
        let data_str = data.to_str().ok_or("cluster path")?;
        let options = format!("-c config_file={base}/config/{name}/postgresql.conf");
        if !data.try_exists().map_err(|_| "PG directory")? {
            atomic::directory(&data, h.pg, None, 0o700, |temp| {
                run(
                    site,
                    "initdb",
                    &[
                        "-D",
                        temp.to_str().ok_or("PG temp path")?,
                        "-U",
                        admin,
                        "--encoding=UTF8",
                        "--locale=C",
                        "--auth-local=peer",
                        "--auth-host=scram-sha-256",
                    ],
                    None,
                )?;
                if file(&temp.join("PG_VERSION"), h.pg, 0)? != b"17\n"
                    || !temp.join("global/pg_control").is_file()
                {
                    return Err("initdb incomplete".into());
                }
                Ok(())
            })?;
        }
        let sql = |database: &str, statement: &str| {
            run(
                site,
                "psql",
                &[
                    "-X",
                    "-w",
                    "-qAt",
                    "-v",
                    "ON_ERROR_STOP=1",
                    "-U",
                    admin,
                    "-h",
                    &sock,
                    "-p",
                    port,
                    "-d",
                    database,
                ],
                Some(statement),
            )
        };
        if name == "pg17" {
            ensure_primary(site)?;
        } else if !data
            .join("postmaster.pid")
            .try_exists()
            .map_err(|_| "PG state")?
        {
            run(
                site,
                "pg_ctl",
                &[
                    "-w",
                    "-t",
                    "60",
                    "-D",
                    data_str,
                    "-l",
                    &format!("{base}/log/{name}/startup.log"),
                    "-o",
                    &options,
                    "start",
                ],
                None,
            )?;
        }
        let actual = sql(
            "postgres",
            "SELECT current_setting('data_directory')||':'||(current_setting('server_version_num')::int/10000);",
        )?;
        if actual.trim() != format!("{data_str}:17") {
            return Err(format!("{name} cluster mismatch"));
        }
        sql(
            "postgres",
            &format!(
                "SELECT 'CREATE DATABASE {db} TEMPLATE template0' WHERE NOT EXISTS(SELECT FROM pg_database WHERE datname='{db}')\n\\gexec\n"
            ),
        )?;
        if name == "drill" {
            login(site, "root", admin, &sock, port, db, true)?;
            if sql(
                db,
                "SELECT count(*) FROM pg_namespace WHERE nspname IN ('app','control');",
            )?
            .trim()
                != "0"
            {
                return Err("restore database in use".into());
            }
            continue;
        }
        provision(
            || run(site, "pg-migrate", &[], None).map(|_| ()),
            || {
                sql(
                    db,
                    "SELECT to_regprocedure('control.retire_site_import()') IS NULL;",
                )
                .map(|s| s.trim() == "t")
            },
            || {
                let plan = file(&h.base.join("control/grants.sql"), ROOT, 0o600)?;
                if plan != grants(ids)?.as_bytes() {
                    return Err("grant plan changed".into());
                }
                sql(db, std::str::from_utf8(&plan).map_err(|_| "grant plan")?).map(|_| ())
            },
            || {
                let check = include_str!("verify.sql")
                    .replace("@MAIN@", &ids.main.to_string())
                    .replace("@EDGE@", &ids.edge.to_string())
                    .replace("@KEY@", &ids.primary_key)
                    .replace("@CORE@", &ids.core);
                if sql(db, &check)?.trim() != "t" {
                    return Err("verify PostgreSQL grants and scope".into());
                }
                Ok(())
            },
        )?;
        verify_peers(site, &sock, port, db, ids)?;
        for (user, role) in CLIENTS {
            if ![CONTROLLER, EDGE_IMPORT, WORK_IMPORT].contains(role) {
                login(site, user, role, &sock, port, db, true)?;
            }
        }
        login(site, "root", "nex_backup", &sock, port, "postgres", true)?;
        // Inside the socket group but not mapped to the controller login.
        login(site, "_nex_shadow", CONTROLLER, &sock, port, db, false)?;
    }
    ensure_export(site)
}

// The first SQLx migration already creates control.authority. Only the
// grant transaction has its own completion marker. Always run SQLx first.
pub(crate) fn provision(
    migrate: impl FnOnce() -> Result<()>,
    grants_needed: impl FnOnce() -> Result<bool>,
    grant: impl FnOnce() -> Result<()>,
    verify: impl FnOnce() -> Result<()>,
) -> Result<()> {
    migrate()?;
    if grants_needed()? {
        grant()?;
    }
    verify()
}

// Use the same OS identity and socket as the pinned import hook. A bootstrap
// connection as _nex_pg cannot verify the root peer mappings. Never reopen
// a sealed import login just to test it on a repeat installation.
fn verify_peers(site: Profile, socket: &str, port: &str, db: &str, ids: &Identities) -> Result<()> {
    let peer = |login: &str, statement: &str| {
        let mut cmd = std::process::Command::new(format!("{PG}/psql"));
        cmd.env_clear()
            .env("PGCONNECT_TIMEOUT", "5")
            .env(
                "PGOPTIONS",
                "-c default_transaction_read_only=on -c statement_timeout=5000",
            )
            .args([
                "-X",
                "-w",
                "-qAt",
                "-v",
                "ON_ERROR_STOP=1",
                "-U",
                login,
                "-h",
                socket,
                "-p",
                port,
                "-d",
                db,
            ]);
        execute(site, cmd, &format!("socket login {login}"), Some(statement))
    };
    let rows = peer(
        CONTROLLER,
        &format!(
            "SELECT p.login::text, r.rolcanlogin FROM control.principal p
         JOIN pg_roles r ON r.oid=p.role_oid AND r.rolname=p.login
         WHERE session_user='{CONTROLLER}' AND current_user=session_user
           AND inet_server_addr() IS NULL AND current_database()='{db}'
           AND p.purpose='import' AND p.wid IN ('{}','{}') ORDER BY p.login;",
            ids.edge, ids.main
        ),
    )?;
    let mut lines = rows.lines();
    for (role, wid, other) in [
        (EDGE_IMPORT, ids.edge, ids.main),
        (WORK_IMPORT, ids.main, ids.edge),
    ] {
        let Some((login, enabled)) = lines.next().and_then(|row| row.split_once('|')) else {
            return Err("controller import role lookup".into());
        };
        if login != role || !matches!(enabled, "t" | "f") {
            return Err(format!("unexpected import binding {role}"));
        }
        // verify.sql has already checked NOLOGIN iff a sealed batch exists.
        if enabled == "t"
            && peer(
                role,
                &format!(
                    "SELECT session_user='{role}' AND current_user=session_user
             AND inet_server_addr() IS NULL AND current_database()='{db}'
             AND control.allowed('{wid}',ARRAY['import'])
             AND NOT control.allowed('{other}',ARRAY['import']);"
                ),
            )?
            .trim()
                != "t"
        {
            return Err(format!("wrong scope for {role}"));
        }
    }
    if lines.next().is_some() {
        return Err("duplicate import login".into());
    }
    Ok(())
}

// Keep the primary cluster under its normal launchd supervisor. Starting
// it with pg_ctl here would race the controller on the first kickstart.
fn ensure_primary(site: Profile) -> Result<()> {
    use std::process::{Command, Stdio};
    let launch = |args: &[&str]| -> Result<bool> {
        Ok(Command::new("/bin/launchctl")
            .env_clear()
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(admin_log(site)?))
            .status()
            .is_ok_and(|s| s.success()))
    };
    let id = &format!("system/{}.pg17", site.prefix);
    if !launch(&["print", id])?
        && !launch(&[
            "bootstrap",
            "system",
            &format!("/Library/LaunchDaemons/{}.pg17.plist", site.prefix),
        ])?
    {
        return Err("PG17 launchd bootstrap".into());
    }
    if !launch(&["kickstart", id])? {
        return Err("PG17 launchd start".into());
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while run(
        site,
        "pg_isready",
        &[
            "-q",
            "-h",
            &format!("{}/run/pg", site.root),
            "-p",
            &site.primary.to_string(),
            "-U",
            "nex_bootstrap",
            "-d",
            "postgres",
        ],
        None,
    )
    .is_err()
    {
        if std::time::Instant::now() >= deadline {
            return Err("PG17 readiness".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    Ok(())
}

// No shell interpolation or environment inheritance. Only fixed executables
// in the dedicated cluster are launched, and the admin SQL goes over stdin.
fn run(site: Profile, tool: &str, args: &[&str], sql: Option<&str>) -> Result<String> {
    use std::process::Command;
    let program = if tool == "pg-migrate" {
        format!("{}/ops/pg-migrate", site.root)
    } else {
        format!("{PG}/{tool}")
    };
    let mut cmd = Command::new("/usr/bin/sudo");
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .args(["-n", "-u", "_nex_pg", "--", &program])
        .args(args);
    execute(site, cmd, tool, sql)
}

fn execute(
    site: Profile,
    mut cmd: std::process::Command,
    tool: &str,
    sql: Option<&str>,
) -> Result<String> {
    use std::process::Stdio;
    let fail = || format!("PostgreSQL setup {tool}");
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(admin_log(site)?))
        .spawn()
        .map_err(|_| fail())?;
    if let Some(text) = sql
        && child
            .stdin
            .take()
            .ok_or_else(fail)?
            .write_all(text.as_bytes())
            .is_err()
    {
        let _ = child.kill();
        let _ = child.wait();
        return Err(fail());
    }
    let out = child.wait_with_output().map_err(|_| fail())?;
    if !out.status.success() {
        return Err(fail());
    }
    String::from_utf8(out.stdout).map_err(|_| fail())
}

// Every positive probe authenticates a fresh connection as the actual OS
// account. A broken sudo or unavailable socket is not a negative proof.
fn login(
    site: Profile,
    os: &str,
    role: &str,
    socket: &str,
    port: &str,
    db: &str,
    allow: bool,
) -> Result<()> {
    let bin = format!("{PG}/psql");
    let mut cmd = if os == "root" {
        std::process::Command::new(&bin)
    } else {
        let mut command = std::process::Command::new("/usr/bin/sudo");
        command.args(["-n", "-u", os, "--", &bin]);
        command
    };
    let query = format!(
        "SELECT current_user='{role}' AND session_user=current_user AND inet_server_addr() IS NULL AND current_database()='{db}'"
    );
    let result = cmd
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("LC_ALL", "C")
        .args([
            "-X",
            "-w",
            "-qAt",
            "-v",
            "ON_ERROR_STOP=1",
            "-h",
            socket,
            "-p",
            port,
            "-U",
            role,
            "-d",
            db,
            "-c",
            &query,
        ])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|_| "psql probe")?;
    let mut log = admin_log(site)?;
    log.write_all(&result.stderr)
        .map_err(|_| "write peer probe log")?;
    let correct = if allow {
        result.status.success() && result.stdout == b"t\n"
    } else {
        !result.status.success()
            && String::from_utf8_lossy(&result.stderr)
                .contains(&format!("Peer authentication failed for user \"{role}\""))
    };
    if correct {
        Ok(())
    } else {
        Err(format!("unexpected socket login {os} {role}"))
    }
}

pub(crate) fn load_export(
    site: Profile,
    mut launch: impl FnMut(&[&str]) -> Result<bool>,
) -> Result<()> {
    let export = &format!("system/{}.export", site.prefix);
    if !launch(&["enable", export])? {
        return Err("enable export job".into());
    }
    if !launch(&["print", export])?
        && !launch(&[
            "bootstrap",
            "system",
            &format!("/Library/LaunchDaemons/{}.export.plist", site.prefix),
        ])?
    {
        return Err("bootstrap export job".into());
    }
    if !launch(&["print", export])? {
        return Err("export not loaded".into());
    }
    Ok(())
}
fn ensure_export(site: Profile) -> Result<()> {
    load_export(site, |args| {
        let status = std::process::Command::new("/bin/launchctl")
            .env_clear()
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::from(admin_log(site)?))
            .status()
            .map_err(|_| "launchctl export")?;
        Ok(status.success())
    })
}
