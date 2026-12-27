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


# Disjoint, unprivileged substitutes for the macOS system accounts.
# Only OS labels change. Login names, SQL and HBA rules are unmodified.
USERS = {"_nex_pg":"nobody", "_nex_work":"daemon", "_nex_edge":"bin",
         "_nex_shadow":"sys", "root":"root"}


def rehearse(root, rules, binaries, drill=False):
    admin = "nex_restore_admin" if drill else "nex_bootstrap"
    target = "nex_drill" if drill else "nex_core"
    fresh = "nexbot_" + "1"*32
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
    if not drill:
        sock.chmod(0o750)
    # Root owns the test configuration. The cluster owner cannot change it.
    for key in ("pg_ident", "pg_hba"):
        path = root / (key + ".conf")
        text = "\n".join(rules[key]) + "\n"
        if key == "pg_ident":
            for os_user, user in USERS.items():
                text = text.replace(f"nex {os_user} ", f"nex {user} ")
        path.write_text(text)
        path.chmod(0o644)

    def server(program, *args):
        sp.run([binaries / program, "-D", db, *args], env=env, cwd=root, check=True,
               stdin=sp.DEVNULL, stdout=sp.DEVNULL, timeout=60, **unprivileged)

    def start():
        options = f"-k {sock} -p 55432 -c listen_addresses= -c jit=off"
        options += f" -c hba_file={root}/pg_hba.conf -c ident_file={root}/pg_ident.conf"
        server("pg_ctl", "-w", "-l", db / "log", "-o", options, "start")

    def client(role, database="nex_core"):
        return [binaries / "psql", "-X", "-w", "-qAt", "-v", "ON_ERROR_STOP=1",
                "-h", sock, "-p", "55432", "-U", role, "-d", database]

    def query(role, sql, database="nex_core", *, deny=False, user=None):
        opts = {}
        if user is not None or role == admin:
            account = pwd.getpwnam(USERS[user or "_nex_pg"])
            opts = dict(user=account.pw_uid, group=account.pw_gid, extra_groups=[owner.pw_gid])
        result = sp.run(client(role, database), input=sql, text=True, capture_output=True,
                        cwd=root, env=env, timeout=60, **opts)
        if deny:
            reason = "not permitted to log in" if deny is True else deny
            check(result.returncode != 0 and reason in result.stderr, role+" "+result.stderr)
        elif result.returncode:
            raise RuntimeError(result.stderr[-1200:])
        return result.stdout.strip()

    server("initdb", "-U", admin, "--encoding=UTF8", "--locale=C", "--auth-local=peer",
           "--auth-host=scram-sha-256")
    start()
    try:
        query(admin, f"CREATE DATABASE {target} TEMPLATE template0;", "postgres")
        if not drill:
            migrations = sorted((CORE / "migrations").glob("*.sql"))
            parts = [f"BEGIN;\n{p.read_text()}\nCOMMIT;\n" for p in migrations]
            query(admin, parts[0])
            check(query(admin, "SELECT to_regclass('control.authority') IS NOT NULL;") == "t",
                  "interrupted migration")
            ddl = "".join(parts) + "SELECT control.attach_bot_scope();\n"
            query(admin, "".join(parts[1:]) + "SELECT control.attach_bot_scope();\n")
            plan = render("grants.sql")
            query(admin, plan)
            query(admin, plan)
            check(query(admin, render("verify.sql")) == "t", "verify.sql")
            for change in ["GRANT UPDATE(content) ON app.message TO nex_backup;",
                           "GRANT DELETE ON app.message TO nex_backup;",
                           "ALTER ROLE nex_return_reader IN DATABASE nex_core SET work_mem='1MB';"]:
                check(query(admin, "BEGIN;"+change+render("verify.sql")+"ROLLBACK;") == "f",
                      "unexpected grant accepted")
            print("migrations", len(migrations), "resumed, repeated grants and negative checks ok")
        for item in rules["pg_ident"]:
            _, user, role = item.split()
            proof = (f"SELECT current_user='{role}' AND session_user=current_user "
                     f"AND inet_server_addr() IS NULL AND current_database()='{target}';")
            check(query(role, proof, target, user=user) == "t", item)
            print("login", user, role, "ok")
        if drill:
            return
        query(CTRL, "SELECT 1", user="_nex_shadow", deny="Peer authentication failed")
        print("unmapped peer refused")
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
        # The controller extends exact peer rules and rewrites the three
        # designated database references on creation of a new database.
        source = root / "pg_hba.conf"
        header = "".join(f"local {fresh} {r.split()[2]} peer map=nex\n" for r in rules["pg_ident"])
        source.write_text(header + source.read_text())
        query(admin, f"CREATE DATABASE {fresh} TEMPLATE template0;", "postgres")
        server("pg_ctl", "reload")
        for _ in range(50):
            try:
                query(admin, "SELECT 1;", fresh)
                break
            except RuntimeError:
                time.sleep(0.1)
        for prefix in ["current_database() <> 'nex_core'", "ON DATABASE nex_core FROM PUBLIC",
                       "ON DATABASE nex_core TO nex_controller"]:
            check(plan.count(prefix) == 1, prefix)
            plan = plan.replace(prefix, prefix.replace("nex_core", fresh))
        query(admin, ddl + plan, fresh)
        query(admin, plan, fresh)
        check(query(admin, render("verify.sql"), fresh) == "t", "new database")
        check(query(CTRL, "SELECT count(*) FROM control.workspace;", fresh) == "2",
              "fresh before public import")
        for role in IMPORTS:
            check(query(role, "SELECT session_user;", fresh) == role, "fresh login")
            query(role, "SELECT 1;", deny="permission denied for database")
        print("new cut grants reused")
    finally:
        server("pg_ctl", "-w", "-m", "fast", "stop")


if __name__ == "__main__":
    check(os.geteuid() == 0 and sys.platform == "linux", "isolated Linux fixture only")
    pg = Path(sys.argv[1]).resolve(strict=True)
    check("PostgreSQL) 17." in sp.check_output([pg / "postgres", "--version"], text=True),
          "requires PostgreSQL 17")
    rules = json.loads(sys.stdin.read().strip().removeprefix("site_peer_rules="))
    for cluster in ("pg17", "drill"):
        with tempfile.TemporaryDirectory(prefix="site-peers-", dir="/tmp") as directory:
            rehearse(Path(directory), rules[cluster], pg, drill=cluster=="drill")
