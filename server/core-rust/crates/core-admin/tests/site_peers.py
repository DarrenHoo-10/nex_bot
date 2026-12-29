"""Run in an isolated Linux/WSL fixture as root, with PostgreSQL 17 binaries.
Pass the PG17 bin directory and the Linux Core binary directory as arguments.
Pipe the site_peer_rules= line from site_setup --nocapture to this script.
No server outside the new temporary socket directory is contacted.
"""
import json
import os
from pathlib import Path
import pwd
import shutil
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


# Functions used only by the schema owner, including helpers called from
# SECURITY DEFINER routines. Invoker-trigger helpers must be granted too.
OWNER_ONLY = {
    "control.protect(regclass,text[])": "migration RLS policy builder",
    "control.valid_lease(uuid,uuid,bigint)": "owner-only lease predicate of definer guards",
    "control.guard(regclass)": "migration write guard builder",
    "control.provision_base(uuid,name,text)": "owner implementation of provision",
    "control.protect_shared(regclass)": "migration shared policy builder",
    "control.legacy_step(regclass,bigint)": "definer sequence assignment, never a client sequence",
    "control.check_legacy_seq(regclass,text,boolean)": "migration sequence validation",
    "control.attach_legacy_seq(regclass,text,boolean)": "migration sequence attachment",
    "control.register_bot_table(text,text,text)": "migration registry",
    "control.provision(uuid,name,text)": "deployment grants",
    "control.attach_library_sources()": "migration library triggers",
    "app.library_forget_document(uuid,text,text)": "0811 drops its only caller library_invalidate",
}


def function_access(query, admin):
    unused = query(admin, """
        SELECT p.oid::regprocedure FROM pg_proc p JOIN pg_namespace n ON p.pronamespace=n.oid
        WHERE n.nspname IN ('app','control') AND p.prorettype NOT IN ('trigger'::regtype,'event_trigger'::regtype)
          AND NOT EXISTS (SELECT FROM unnest(ARRAY['nex_workspace','nex_edge','nex_import_edge',
            'nex_import_workspace','nex_controller','nex_shadow','nex_return_reader','nex_backup']) r
            WHERE has_function_privilege(r,p.oid,'EXECUTE'))
        ORDER BY 1""").splitlines()
    check(set(unused) == OWNER_ONLY.keys(), "unclassified or unexpected grants " +
          str(set(unused) ^ OWNER_ONLY.keys()))


def check_feishu_grants(query, admin, database="nex_core"):
    # Each mutation starts with the same known-good installation. A grant
    # to PUBLIC or an inherited role must be as visible as a direct grant.
    verify = render("verify.sql")
    check(query(admin, verify, database) == "t", "Feishu baseline")
    cases = {
        "gateway import missing after reverse provisioning":
            "REVOKE SELECT,INSERT ON control.shared_feishu_apps,control.feishu_account_bindings,"
            "control.feishu_account_codes,control.feishu_group_claims,control.feishu_group_members,"
            "control.feishu_router_inbox FROM nex_import_edge;",
        "a single readable column is not full SELECT":
            "REVOKE SELECT ON control.feishu_account_codes FROM nex_import_edge;"
            "GRANT SELECT(app_id) ON control.feishu_account_codes TO nex_import_edge;",
        "gateway import missing INSERT":
            "REVOKE INSERT ON control.feishu_group_claims FROM nex_import_edge;",
        "workspace reads an import table":
            "GRANT SELECT ON control.feishu_account_bindings TO nex_import_workspace;",
        "workspace inserts a column":
            "GRANT INSERT(open_id) ON control.feishu_group_members TO nex_import_workspace;",
        "gateway import edits a column":
            "GRANT UPDATE(payload) ON control.feishu_router_inbox TO nex_import_edge;",
        "runtime table readable by PUBLIC":
            "GRANT SELECT ON control.feishu_sends TO PUBLIC;",
        "workspace inherits a runtime column":
            "CREATE ROLE site_acl_fixture NOLOGIN;"
            "GRANT SELECT(last_key) ON control.feishu_handoffs TO site_acl_fixture;"
            "GRANT site_acl_fixture TO nex_import_workspace;",
        "gateway import writes runtime table":
            "GRANT INSERT ON control.feishu_private_chats TO nex_import_edge;",
        "gateway import reads runtime column":
            "GRANT SELECT(payload) ON control.feishu_sends TO nex_import_edge;",
        "workspace import writes runtime table":
            "GRANT INSERT ON control.feishu_handoffs TO nex_import_workspace;",
        "runtime gateway missing DELETE":
            "REVOKE DELETE ON control.feishu_sends FROM nex_edge;",
        "runtime gateway missing UPDATE":
            "REVOKE UPDATE ON control.shared_feishu_apps FROM nex_edge;",
        "runtime gateway can truncate":
            "GRANT TRUNCATE ON control.feishu_private_chats TO nex_edge;",
        "controller missing MAINTAIN":
            "REVOKE MAINTAIN ON control.feishu_handoffs FROM nex_controller;",
        "controller column REFERENCES":
            "GRANT REFERENCES(wid) ON control.feishu_group_members TO nex_controller;",
        "importer can grant a readable column":
            "GRANT SELECT(tenant_key) ON control.feishu_router_inbox TO nex_import_edge WITH GRANT OPTION;",
    }
    for label, sql in cases.items():
        check(query(admin, "BEGIN;" + sql + verify + "ROLLBACK;", database) == "f", label)
    print("Feishu denied", len(cases), "privilege mutations")


def import_first(plan):
    # An installer retry in the normal order could repair a failed first
    # provision. Check the first result before the idempotence check.
    gateway = f"SELECT control.provision('{EDGE}','nex_edge','edge');"
    importer = f"SELECT control.provision('{EDGE}','nex_import_edge','import');"
    check(plan.count(gateway) == 1 and plan.count(importer) == 1, "gateway role plan")
    return plan.replace(gateway, "").replace(importer, importer + "\n" + gateway)


def check_sealed(query, admin, role):
    verify = render("verify.sql")
    check(query(admin, verify) == "t", "closed login or CONNECT " + role)
    for change in (f"ALTER ROLE {role} LOGIN;", f"GRANT CONNECT ON DATABASE nex_core TO {role};"):
        check(query(admin, "BEGIN;" + change + verify + "ROLLBACK;") == "f",
              "sealed role reopened " + role)


def import_session(query):
    query("nex_import_workspace", f"""
        BEGIN;
        SET LOCAL app.wid='{MAIN}';
        SELECT control.bind_batch(control.start_batch(decode(repeat('11',32),'hex'),'fixture'));
        INSERT INTO app.sync_head(wid,boot_id) VALUES ('{MAIN}',gen_random_uuid());
        INSERT INTO app.users(wid,id,status) VALUES ('{MAIN}','u','active');
        INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES ('{MAIN}','b','u','active');
        INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status)
            VALUES ('{MAIN}','c','b','u','open');
        INSERT INTO app.session_event(wid,conversation_id,seq,event_id,schema_version,kind,payload,created_ms)
            VALUES ('{MAIN}','c',1,'start',1,'session_start','{{}}',1);
        COMMIT;""")


def runtime_session_and_deletion(query, admin):
    # Same minimal D27 source shape as core-store's D26 tests until the
    # memory migrations land. Use the installed D26 deletion trigger.
    if query(admin, "SELECT to_regclass('app.memory_documents') IS NULL") == "t":
        query(admin, """
            CREATE TABLE app.memory_documents(wid uuid,id text,scope text,status text,version bigint,
                source_json text,summary text,PRIMARY KEY(wid,id));
            CREATE TABLE app.memory_document_versions(wid uuid,document_id text,version bigint,
                PRIMARY KEY(wid,document_id,version));
            SELECT control.protect('app.memory_documents'),control.guard('app.memory_documents');
            SELECT control.protect('app.memory_document_versions'),control.guard('app.memory_document_versions');
            SELECT control.attach_library_sources();
            GRANT SELECT,INSERT,DELETE ON app.memory_documents TO nex_workspace;
            GRANT SELECT ON app.memory_document_versions TO nex_workspace;""")
    cut = query(CTRL, f"UPDATE control.authority SET phase='RUST_ACTIVE' WHERE wid='{MAIN}' RETURNING cut_id;")
    boot = "30000000-0000-4000-8000-000000000001"
    got = query("nex_workspace", f"""
        BEGIN;
        SET LOCAL app.wid='{MAIN}';
        SELECT control.bind_writer('{cut}',1,'{boot}',control.claim('{cut}',1,'{boot}'));
        INSERT INTO app.session_event(wid,conversation_id,seq,event_id,schema_version,kind,payload,created_ms)
            VALUES ('{MAIN}','c',2,'next',1,'input','{{}}',2);
        INSERT INTO app.memory_documents(wid,id,scope,status,version,source_json,summary)
            VALUES ('{MAIN}','d','workspace','active',1,'{{}}','');
        INSERT INTO app.matter_pages(wid,document_id,project_key,aliases_json,open,ongoing,concluded_at,
            turns_json,absorbed_json,auto_version,edits_json,updated_at)
            VALUES ('{MAIN}','d','p','[]','',false,1,'[]','[]',1,'{{}}',1);
        SELECT app.library_automatic_content('{MAIN}','d');
        DELETE FROM app.memory_documents WHERE id='d';
        SELECT count(*)=2 AND bool_and(metadata IS NOT NULL) AND NOT EXISTS(
            SELECT FROM app.matter_pages WHERE document_id='d') FROM app.session_event WHERE conversation_id='c';
        COMMIT;""", user="_nex_work")
    check(got.splitlines() == ["f","t"], "generated metadata or document retirement " + got)
    print("import/runtime session events and document retirement ok")


def staged_release(root, programs, port, env):
    ops = root / "ops"
    current = root / "current"
    for path in (ops, current, current / "bin", current / "migrations"):
        path.mkdir()
        path.chmod(0o755)
    for name in ("core-admin", "core-edge", "core-service"):
        program = current / "bin" / name
        shutil.copyfile(programs / name, program)
        program.chmod(0o755)
    private = ops / "core-admin"
    shutil.copyfile(programs / "core-admin", private)
    private.chmod(0o700)
    for service, name, variable in (("_nex_edge", "core-edge", "CORE_EDGE_INTERNAL_SOCKET"),
                                    ("_nex_work", "core-service", "CORE_SERVICE_SOCKET")):
        account = pwd.getpwnam(USERS[service])
        directory = root / name
        directory.mkdir(mode=0o700)
        os.chown(directory, account.pw_uid, account.pw_gid)
        path = directory / "internal.sock"
        with sp.Popen([current / "bin" / name], cwd=root, user=account.pw_uid,
                      group=account.pw_gid, extra_groups=[], stderr=sp.PIPE,
                      env={**env, variable: str(path), "CORE_EDGE_ADDR": "127.0.0.1:0"}) as proc:
            try:
                for _ in range(200):
                    if path.is_socket() or proc.poll() is not None:
                        break
                    time.sleep(0.05)
                # The launcher's permission boundary ends at exec and bind.
                # The uncomposed binary can then refuse job authorization and
                # unlink its socket. The service-owned lock survives that exit.
                lock = path.with_suffix(".sock.lock")
                check(lock.is_file() and lock.stat().st_uid == account.pw_uid,
                      "no service-owned socket lock for " + name)
                if proc.poll() is None:
                    check(path.is_socket() and path.stat().st_uid == account.pw_uid,
                          "service socket " + name)
                    print(service, name, "started")
                else:
                    error = proc.stderr.read()
                    check(proc.returncode == 1 and b"missing job authorization" in error,
                          "unexpected startup failure " + name)
                    print(service, name, "exec and bind only, missing job authorization")
            finally:
                if proc.poll() is None:
                    proc.terminate()
    migrate = ops / "pg-migrate"
    migrate.write_text(render("migrate.sh").replace("/Users/Shared/nexbot-local", str(root))
                       .replace("55432", str(port)))
    pg = pwd.getpwnam(USERS["_nex_pg"])
    os.chown(migrate, pg.pw_uid, pg.pw_gid)
    migrate.chmod(0o700)
    return migrate


def rehearse(root, rules, binaries, programs, drill=False):
    admin = "nex_restore_admin" if drill else "nex_bootstrap"
    target = "nex_drill" if drill else "nex_core"
    port = rules["port"]
    check(port in ((55433, 56433) if drill else (55432, 56432)), "wrong cluster port")
    fresh = "nexbot_" + "1"*32
    db = root / "pg"
    run = root / "run"
    run.mkdir()
    run.chmod(0o755)
    sock = run / ("drill" if drill else "pg")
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
        options = f"-k {sock} -p {port} -c listen_addresses= -c jit=off"
        options += f" -c hba_file={root}/pg_hba.conf -c ident_file={root}/pg_ident.conf"
        server("pg_ctl", "-w", "-l", db / "log", "-o", options, "start")

    def client(role, database="nex_core"):
        return [binaries / "psql", "-X", "-w", "-qAt", "-v", "ON_ERROR_STOP=1",
                "-h", sock, "-p", str(port), "-U", role, "-d", database]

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
            migrate = staged_release(root, programs, port, env)
            def run_migrate():
                return sp.run([migrate], cwd=root, env=env, capture_output=True,
                              timeout=120, **unprivileged).returncode

            # Interrupt after the first SQLx migration, before the final attach
            # function exists. Resume via the same low-privilege launcher.
            for index, migration in enumerate(migrations):
                staged = root / "current/migrations" / migration.name
                shutil.copyfile(migration, staged)
                staged.chmod(0o644)
                if index == 0:
                    check(run_migrate() != 0 and query(admin,
                          "SELECT to_regclass('control.authority') IS NOT NULL;") == "t",
                          "partial migration did not reach PG")
            check(run_migrate() == 0 and run_migrate() == 0, "pg-migrate as _nex_pg")
            check(query(admin, "SELECT count(*) FROM _sqlx_migrations WHERE success;")
                  == str(len(migrations)), "SQLx migration count")
            ddl = "".join(parts) + "SELECT control.attach_bot_scope();\n"
            plan = render("grants.sql")
            query(admin, plan)
            check_feishu_grants(query, admin)
            query(admin, plan)
            check(query(admin, render("verify.sql")) == "t", "verify.sql")
            allowed = query(CTRL, """
                SELECT p.oid='control.freeze(uuid,uuid,bigint)'::regprocedure
                  FROM pg_proc p JOIN pg_namespace n ON n.oid=p.pronamespace
                 WHERE n.nspname IN ('app','control')
                   AND has_function_privilege(current_user,p.oid,'EXECUTE');""")
            check(allowed == "t", "controller may only execute control.freeze in app/control")
            for change in ["REVOKE EXECUTE ON FUNCTION app.session_metadata(text,jsonb) FROM nex_import_workspace;",
                           "REVOKE EXECUTE ON FUNCTION app.library_retire_matters(uuid,text[],boolean) FROM nex_workspace;",
                           "REVOKE EXECUTE ON FUNCTION app.library_automatic_content(uuid,text) FROM nex_workspace;",
                           "GRANT EXECUTE ON FUNCTION app.session_metadata(text,jsonb) TO nex_shadow;",
                           "GRANT EXECUTE ON FUNCTION control.require_protection_seal() TO PUBLIC;",
                           "GRANT EXECUTE ON FUNCTION control.grant_push_binding() TO nex_controller;",
                           "REVOKE EXECUTE ON FUNCTION control.freeze(uuid,uuid,bigint) FROM nex_controller;",
                           "GRANT UPDATE(content) ON app.message TO nex_backup;",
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
        import_session(query)
        function_access(query, admin)
        for role, (wid, _) in IMPORTS.items():
            query(role, f"BEGIN; SET LOCAL app.wid='{wid}'; SELECT control.finish_batch("
                        "control.start_batch(decode(repeat('11',32),'hex'),'fixture')); COMMIT;")
            query(role, "SELECT 1;", deny=True)
            check_sealed(query, admin, role)
            print("seal", role, "NOLOGIN, no CONNECT")
        check(query(CTRL, "SELECT count(*) FROM control.import_batch WHERE state='sealed';")
              == "2", "sealed rows")
        runtime_session_and_deletion(query, admin)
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
        query(admin, ddl + import_first(plan), fresh)
        check(query(admin, render("verify.sql"), fresh) == "t", "gateway importer before gateway")
        query(admin, plan, fresh)
        check(query(admin, render("verify.sql"), fresh) == "t", "new database")
        check(query(CTRL, "SELECT count(*) FROM control.workspace;", fresh) == "2",
              "fresh before public import")
        for role in IMPORTS:
            check(query(role, "SELECT session_user;", fresh) == role, "fresh login")
            query(role, "SELECT 1;", deny="permission denied for database")
        print("new cut grants reused")

        # Abandon this cut with only the edge sealed. Exercise both direct
        # workspace access and a default PUBLIC privilege on a previous DB.
        query(CTRL, "UPDATE control.authority SET phase='IMPORTING',cut_epoch=1;", fresh)
        query("nex_import_edge", f"BEGIN; SET LOCAL app.wid='{EDGE}'; SELECT control.finish_batch("
              "control.start_batch(decode(repeat('22',32),'hex'),'fixture')); COMMIT;", fresh)
        query("nex_import_edge", "SELECT 1;", fresh, deny=True)
        query("nex_import_workspace", "SELECT 1;", fresh)
        query(admin, f"GRANT CONNECT ON DATABASE {fresh} TO PUBLIC;", fresh)
        retry = "nexbot_" + "2"*32
        source.write_text(header.replace(fresh, retry) + source.read_text())
        query(admin, f"CREATE DATABASE {retry} TEMPLATE template0;", "postgres")
        server("pg_ctl", "reload")
        for _ in range(50):
            try:
                query(admin, "SELECT 1;", retry)
                break
            except RuntimeError:
                time.sleep(0.1)
        query(admin, ddl + plan.replace(fresh, retry), retry)
        for role in IMPORTS:
            check(query(role, "SELECT session_user;", retry) == role, "retry login")
            for stale in ("nex_core", fresh):
                query(role, "SELECT 1;", stale, deny="permission denied for database")
        query("nex_backup", "SELECT 1;", "postgres")
        print("partial seal, PUBLIC and prior database isolation ok")
    finally:
        server("pg_ctl", "-w", "-m", "fast", "stop")


if __name__ == "__main__":
    check(os.geteuid() == 0 and sys.platform == "linux", "isolated Linux fixture only")
    pg = Path(sys.argv[1]).resolve(strict=True)
    check("PostgreSQL) 17." in sp.check_output([pg / "postgres", "--version"], text=True),
          "requires PostgreSQL 17")
    programs = Path(sys.argv[2]).resolve(strict=True)
    rules = json.loads(sys.stdin.read().strip().removeprefix("site_peer_rules="))
    check((rules["pg17"]["port"], rules["drill"]["port"]) in ((55432, 55433), (56432, 56433)),
          "production and rehearsal cannot share ports")
    for cluster in ("pg17", "drill"):
        with tempfile.TemporaryDirectory(prefix="site-peers-", dir="/tmp") as directory:
            rehearse(Path(directory), rules[cluster], pg, programs, drill=cluster=="drill")
