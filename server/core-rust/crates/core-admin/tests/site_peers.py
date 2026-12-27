"""Run in an isolated Linux/WSL fixture as root, with PostgreSQL 17 binaries.
Pipe the site_peer_rules= line from site_setup --nocapture to this script.
No server outside the new temporary socket directory is contacted.
"""
import json
import os
from pathlib import Path
import pwd
import subprocess as sp
import sys
import tempfile
import time

CORE = Path(__file__).resolve().parents[3]
SETUP = CORE / "crates/core-admin/src/site/setup"
EDGE = "20000000-0000-4000-8000-000000000002"
MAIN = "10000000-0000-4000-8000-000000000001"
CTRL = "nex_controller"
IMPORTS = {"nex_import_edge": (EDGE, MAIN), "nex_import_workspace": (MAIN, EDGE)}


def render(name):
    text = (SETUP / name).read_text()
    return (text.replace("@MAIN@", MAIN).replace("@EDGE@", EDGE)
            .replace("@CORE@", "fixture").replace("@KEY@", "a" * 64))


def check(value, label):
    if not value:
        raise RuntimeError(label)


def rehearse(root, rules, binaries):
    db = root / "pg"
    sock = root / "run"
    owner = pwd.getpwnam("nobody")
    unprivileged = dict(user=owner.pw_uid, group=owner.pw_gid, extra_groups=[])
    env = {"PATH": "/usr/bin:/bin", "LC_ALL": "C", "PGCONNECT_TIMEOUT": "5"}
    if "LD_LIBRARY_PATH" in os.environ:
        env["LD_LIBRARY_PATH"] = os.environ["LD_LIBRARY_PATH"]
    root.chmod(0o711)
    for path in (db, sock):
        path.mkdir(mode=0o700)
        os.chown(path, owner.pw_uid, owner.pw_gid)
    # Root owns the test configuration. The cluster owner cannot change it.
    for key in ("pg_ident", "pg_hba"):
        path = root / (key + ".conf")
        path.write_text("\n".join(rules[key]) + "\n")
        path.chmod(0o644)

    def server(program, *args):
        sp.run([binaries / program, "-D", db, *args], env=env, cwd=root, check=True,
               stdin=sp.DEVNULL, stdout=sp.DEVNULL, timeout=60, **unprivileged)

    def start(installed):
        options = f"-k {sock} -p 55432 -c listen_addresses= -c jit=off"
        if installed:
            options += f" -c hba_file={root}/pg_hba.conf -c ident_file={root}/pg_ident.conf"
        server("pg_ctl", "-w", "-l", db / "log", "-o", options, "start")

    def client(role, database="nex_core"):
        return [binaries / "psql", "-X", "-w", "-qAt", "-v", "ON_ERROR_STOP=1",
                "-h", sock, "-p", "55432", "-U", role, "-d", database]

    def query(role, sql, database="nex_core", *, deny=False):
        opts = unprivileged if role == "nobody" else {}
        result = sp.run(client(role, database), input=sql, text=True, capture_output=True,
                        cwd=root, env=env, timeout=60, **opts)
        if deny:
            check(result.returncode != 0 and "not permitted to log in" in result.stderr, role)
        elif result.returncode:
            raise RuntimeError(result.stderr[-1200:])
        return result.stdout.strip()

    # Bootstrap with initdb's peer rules, then restart with exactly the
    # generated source files, without any test-only login exception.
    server("initdb", "-U", "nobody", "--encoding=UTF8", "--locale=C", "--auth-local=peer",
           "--auth-host=scram-sha-256")
    start(False)
    try:
        query("nobody", "CREATE DATABASE nex_core TEMPLATE template0;", "postgres")
        migrations = sorted((CORE / "migrations").glob("*.sql"))
        sql = "".join(f"BEGIN;\n{p.read_text()}\nCOMMIT;\n" for p in migrations)
        query("nobody", sql + "SELECT control.attach_bot_scope();\n" + render("grants.sql"))
        check(query("nobody", render("verify.sql")) == "t", "verify.sql")
        print("migrations", len(migrations), "grants verified")
    finally:
        server("pg_ctl", "-w", "-m", "fast", "stop")

    start(True)
    try:
        peers = [sp.Popen(client(role), stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE,
                          text=True, env=env, cwd=root) for role in (CTRL, *IMPORTS)]
        try:
            for _ in range(50):
                count = query(CTRL, "SELECT count(DISTINCT usename) FROM pg_stat_activity "
                              "WHERE datname=current_database() AND pid<>pg_backend_pid() "
                              "AND client_addr IS NULL;")
                if count == "3":
                    break
                time.sleep(0.1)
            check(count == "3", "three concurrent local peers")
            for role, peer in zip((CTRL, *IMPORTS), peers):
                sql = (f"SELECT current_user='{role}' AND session_user=current_user "
                       "AND inet_server_addr() IS NULL AND current_database()='nex_core'")
                if role == CTRL:
                    sql += (" AND (SELECT count(*)=2 FROM control.principal p JOIN pg_roles r "
                            "ON r.oid=p.role_oid AND r.rolname=p.login WHERE p.purpose='import' "
                            "AND r.rolcanlogin) AND has_table_privilege('app.message','MAINTAIN') "
                            "AND NOT has_table_privilege('app.message','INSERT,UPDATE,DELETE')")
                else:
                    wid, other = IMPORTS[role]
                    sql += (f" AND control.allowed('{wid}',ARRAY['import']) "
                            f"AND NOT control.allowed('{other}',ARRAY['import'])")
                out, err = peer.communicate(sql + ";", timeout=10)
                check(peer.returncode == 0 and out.strip() == "t", role + " " + err)
                print("peer", role, "ok")
        finally:
            for peer in peers:
                if peer.poll() is None:
                    peer.kill()
                    peer.wait()
        query(CTRL, "UPDATE control.authority SET phase='IMPORTING',cut_epoch=1;")
        for role, (wid, _) in IMPORTS.items():
            query(role, f"BEGIN; SET LOCAL app.wid='{wid}'; SELECT control.finish_batch("
                        "control.start_batch(decode(repeat('11',32),'hex'),'fixture')); COMMIT;")
            query(role, "SELECT 1;", deny=True)
            print("seal", role, "NOLOGIN")
        check(query(CTRL, "SELECT count(*) FROM control.import_batch WHERE state='sealed';")
              == "2", "sealed rows")
    finally:
        server("pg_ctl", "-w", "-m", "fast", "stop")


if __name__ == "__main__":
    check(os.geteuid() == 0 and sys.platform == "linux", "isolated Linux fixture only")
    pg = Path(sys.argv[1]).resolve(strict=True)
    check("PostgreSQL) 17." in sp.check_output([pg / "postgres", "--version"], text=True),
          "requires PostgreSQL 17")
    rules = json.loads(sys.stdin.read().strip().removeprefix("site_peer_rules="))
    with tempfile.TemporaryDirectory(prefix="site-peers-", dir="/tmp") as directory:
        rehearse(Path(directory), rules, pg)
