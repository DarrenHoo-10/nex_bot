use super::*;
use layout::Identities;

const CLIENTS: &[(&str, &str)] = &[
    ("_nex_edge", "nex_edge"),
    ("_nex_work", "nex_workspace"),
    ("_nex_shadow", "nex_shadow"),
    ("root", "nex_controller"),
    ("root", "nex_import_edge"),
    ("root", "nex_import_workspace"),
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
pub(super) fn templates(h: &Host, p: &mut Plan, ids: &Identities) -> Result<Value> {
    for (name, db, admin, socket, port) in [
        ("pg17", "nex_core", "nex_bootstrap", "pg", 55432),
        ("drill", "nex_drill", "nex_restore_admin", "drill", 55433),
    ] {
        let data = h.base.join(name);
        if data.try_exists().map_err(|_| "cluster metadata")? {
            check_node(&data, true, h.pg, 0o700)?;
            if file(&data.join("PG_VERSION"), h.pg, 0).map_err(|_| "incomplete cluster")? != b"17\n"
                || !h.base.join(format!("control/{name}.owner")).is_file()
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
        settings.push_str(&format!(
            "\nhba_file = '{BASE}/{dir}/pg_hba.conf'\nident_file = '{BASE}/{dir}/pg_ident.conf'\n"
        ));
        p.put(
            &format!("{dir}/postgresql.conf"),
            h.pg,
            0o600,
            settings.into_bytes(),
        );
    }
    p.put("control/grants.sql", ROOT, 0o600, grants(ids)?.into_bytes());
    p.put(
        "ops/pg-migrate",
        ROOT,
        0o755,
        include_str!("migrate.sh")
            .replace("\r\n", "\n")
            .into_bytes(),
    );
    Ok(json!({"bin":PG,
        "source":{"socket":h.base.join("run/pg"),"port":55432,"database":"nex_core","role":"nex_controller"},
        "restore":{"socket":h.base.join("run/drill"),"port":55433,"database":"nex_drill","role":"nex_restore_admin"},
        "backup_role":"nex_backup"}))
}

pub(super) fn configure(h: &Host, ids: &Identities, apply: bool) -> Result<()> {
    if !apply {
        return Ok(());
    }
    if !cfg!(target_os = "macos") || h.base != Path::new(BASE) {
        return Err("live PG requires macOS".into());
    }
    for (name, db, admin, socket, port) in [
        ("pg17", "nex_core", "nex_bootstrap", "pg", "55432"),
        ("drill", "nex_drill", "nex_restore_admin", "drill", "55433"),
    ] {
        let data = h.base.join(name);
        let sock = format!("{BASE}/run/{socket}");
        let data_str = data.to_str().ok_or("cluster path")?;
        let options = format!("-c config_file={BASE}/config/{name}/postgresql.conf");
        if !data.try_exists().map_err(|_| "PG directory")? {
            // The PG user never gets write access to the installation root.
            let mut tree = Plan::new(&h.base);
            tree.dir(name, h.pg, 0o700);
            tree.apply()?;
            run(
                "initdb",
                &[
                    "-D",
                    data_str,
                    "-U",
                    admin,
                    "--encoding=UTF8",
                    "--locale=C",
                    "--auth-local=peer",
                    "--auth-host=scram-sha-256",
                ],
                None,
            )?;
        }
        let sql = |database: &str, statement: &str| {
            run(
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
            ensure_primary()?;
        } else if !data
            .join("postmaster.pid")
            .try_exists()
            .map_err(|_| "PG state")?
        {
            run(
                "pg_ctl",
                &[
                    "-w",
                    "-t",
                    "60",
                    "-D",
                    data_str,
                    "-l",
                    &format!("{BASE}/log/{name}/startup.log"),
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
        if sql(db, "SELECT to_regclass('control.authority') IS NULL;")?.trim() == "t" {
            run("pg-migrate", &[], None)?;
        }
        if sql(
            db,
            "SELECT to_regprocedure('control.retire_site_import()') IS NULL;",
        )?
        .trim()
            == "t"
        {
            sql(db, &grants(ids)?)?;
        }
        let check = include_str!("verify.sql")
            .replace("@MAIN@", &ids.main.to_string())
            .replace("@EDGE@", &ids.edge.to_string());
        if sql(db, &check)?.trim() != "t" {
            return Err("verify PostgreSQL grants and scope".into());
        }
    }
    Ok(())
}

// Keep the primary cluster under its normal launchd supervisor. Starting
// it with pg_ctl here would race the controller on the first kickstart.
fn ensure_primary() -> Result<()> {
    use std::process::{Command, Stdio};
    let launch = |args: &[&str]| {
        Command::new("/bin/launchctl")
            .env_clear()
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    let id = "system/cn.nexorai.core.pg17";
    if !launch(&["print", id])
        && !launch(&[
            "bootstrap",
            "system",
            "/Library/LaunchDaemons/cn.nexorai.core.pg17.plist",
        ])
    {
        return Err("PG17 launchd bootstrap".into());
    }
    if !launch(&["kickstart", id]) {
        return Err("PG17 launchd start".into());
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while run(
        "pg_isready",
        &[
            "-q",
            "-h",
            "/Users/Shared/nexbot-local/run/pg",
            "-p",
            "55432",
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
fn run(tool: &str, args: &[&str], sql: Option<&str>) -> Result<String> {
    use std::process::{Command, Stdio};
    let program = if tool == "pg-migrate" {
        format!("{BASE}/ops/pg-migrate")
    } else {
        format!("{PG}/{tool}")
    };
    let fail = || format!("PostgreSQL setup {tool}");
    let mut child = Command::new("/usr/bin/sudo")
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .args(["-n", "-u", "_nex_pg", "--", &program])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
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
