"""Private Linux fixture. No system services, sudo, shared cluster or TCP PostgreSQL."""
from contextlib import contextmanager
import hashlib
import os
from pathlib import Path
import pwd
import re
import stat
import subprocess as sp
import sys
import time

from supervisor import EDGE, EXPORT, LEGACY, NODE, PG, WORK, Job, Supervisor


def private(root):
    if (sys.platform != "linux" or os.getuid() == 0 or not root.is_absolute()
            or not re.fullmatch(r"/(?:[a-zA-Z0-9._-]+/)*nex-drill-[a-zA-Z0-9_-]+", str(root))
            or root.resolve(strict=True) != root or root.stat().st_uid != os.getuid()
            or stat.S_IMODE(root.stat().st_mode) != 0o700 or len(os.fsencode(root)) > 42
            or (root / ".isolated").is_symlink() or (root / ".isolated").read_bytes() != b"synthetic"):
        raise ValueError("short private synthetic Linux root required")


def within(root, name):
    path = root / name
    if path.resolve(strict=True) != path or not path.is_relative_to(root):
        raise ValueError("linked or external fixture path")
    return path


def write_new(path, data, mode=0o600):
    with path.open("xb") as f:
        os.fchmod(f.fileno(), mode)
        f.write(data)
        f.flush()
        os.fsync(f.fileno())


def pg_env(root):
    return {"PATH": "/usr/bin:/bin", "HOME": str(root / "home"), "LC_ALL": "C",
            "LD_LIBRARY_PATH": str(within(root, "pg/usr/lib/x86_64-linux-gnu"))}


def pg_bin(root):
    return within(root, "pg/usr/lib/postgresql/17/bin")


def owner_cluster(root):
    """Create a new cluster only. The controller still creates the per-cut DB."""
    private(root)
    user = pwd.getpwuid(os.getuid()).pw_name
    if not re.fullmatch(r"[a-z_][a-z0-9_-]*", user):
        raise ValueError("unsupported local username")
    for name in ("run", "home", "config"):
        (root / name).mkdir(mode=0o700, exist_ok=True)
        within(root, name)
    for name in ("pg17", "config/pg17", "run/pg"):
        (root / name).mkdir(mode=0o700, exist_ok=False)
    env = pg_env(root)
    command = pg_bin(root) / "initdb"
    sp.run([command, "-D", root / "pg17", "-U", "nex_bootstrap", "--encoding=UTF8",
            "--locale=C", "--auth-local=peer", "--auth-host=reject", "--no-instructions"],
           check=True, timeout=90, env=env, stdout=sp.DEVNULL)
    ops = Path(__file__).resolve().parents[3] / "ops"
    hba = (ops / "pg_hba.conf").read_text()
    roles = [row.split()[2] for row in (ops / "pg_ident.conf").read_text().splitlines()
             if row.startswith("nex ")]
    if "nex_bootstrap" not in roles or "local all all reject" not in hba:
        raise ValueError("missing installer peer policy")
    write_new(root / "config/pg17/pg_hba.conf", hba.encode())
    ident = "".join(f"nex {user} {role}\n" for role in roles)
    write_new(root / "config/pg17/pg_ident.conf", ident.encode())


def pg_job(root):
    private(root)
    return Job([pg_bin(root) / "postgres", "-D", within(root, "pg17"), "-h", "",
                "-k", within(root, "run/pg"), "-p", "56432", "-c", "jit=off",
                "-c", f"hba_file={within(root, 'config/pg17/pg_hba.conf')}",
                "-c", f"ident_file={within(root, 'config/pg17/pg_ident.conf')}"], pg_env(root))


def owner_sql(root, database, statement):
    private(root)
    if not re.fullmatch(r"postgres|nex_core|nexbot_[0-9a-f]{32}", database):
        raise ValueError("wrong database")
    env = pg_env(root)
    env["PGOPTIONS"] = "-c default_transaction_read_only=on"
    return sp.check_output([pg_bin(root) / "psql", "-XAtw", "-v", "ON_ERROR_STOP=1",
                            "-h", within(root, "run/pg"), "-p", "56432", "-U", "nex_bootstrap",
                            "-d", database], input=statement, text=True, timeout=12, env=env).strip()


@contextmanager
def restoration(root):
    """The second cluster never accepts connections from the active database."""
    private(root)
    user = pwd.getpwuid(os.getuid()).pw_name
    if not re.fullmatch(r"[a-z_][a-z0-9_-]*", user):
        raise ValueError("unsupported local username")
    run = within(root, "run") / "drill"
    run.mkdir(exist_ok=True, mode=0o700)
    within(root, "run/drill")
    data = root / "drill"
    data.mkdir(mode=0o700, exist_ok=False)
    env = pg_env(root)
    pg = pg_bin(root)
    sp.run([pg / "initdb", "-D", data, "-U", "nex_restore_admin", "--encoding=UTF8",
            "--locale=C", "--auth-local=peer", "--auth-host=reject", "--no-instructions"],
           check=True, timeout=90, env=env, stdout=sp.DEVNULL)
    write_new(data / "local.ident", f"nex {user} nex_restore_admin\n".encode())
    write_new(data / "local.hba", b"local postgres,nex_drill nex_restore_admin peer map=nex\nlocal all all reject\n")
    with (root / "children.log").open("ab") as log:
        proc = sp.Popen([pg / "postgres", "-D", data, "-h", "", "-k", run, "-p", "56433",
                         "-c", f"hba_file={data / 'local.hba'}", "-c", f"ident_file={data / 'local.ident'}"],
                        env=env, stdin=sp.DEVNULL, stdout=log, stderr=log)
        try:
            for _ in range(200):
                if proc.poll() is not None:
                    raise RuntimeError("restore cluster exited")
                if (run / ".s.PGSQL.56433").is_socket() and sp.run(
                        [pg / "pg_isready", "-q", "-h", run, "-p", "56433", "-U", "nex_restore_admin",
                         "-d", "postgres"], env=env, timeout=5).returncode == 0:
                    break
                time.sleep(.1)
            else:
                raise TimeoutError("restore cluster")
            args = ["-h", run, "-p", "56433", "-U", "nex_restore_admin", "-w"]
            sp.run([pg / "createdb", *args, "nex_drill"], check=True, timeout=20, env=env)
            value = sp.check_output([pg / "psql", *args, "-XAt", "-d", "nex_drill", "-c",
                                     "SELECT current_setting('data_directory'),inet_server_addr() IS NULL"],
                                    text=True, timeout=5, env=env)
            if value.strip() != f"{data}|t":
                raise RuntimeError("unverified restore cluster")
            yield
        finally:
            if proc.poll() is None:
                proc.terminate()
                proc.wait(timeout=20)


def render(root):
    """Render before installation hashes are computed, never rewrite pinned files."""
    private(root)
    ops = Path(__file__).resolve().parents[3] / "ops"
    uid = os.getuid()
    (root / "run").mkdir(mode=0o755, exist_ok=True)
    within(root, "run")
    (root / "run/probes").mkdir(mode=0o700)
    (root / "ops").mkdir(mode=0o700, exist_ok=True)
    within(root, "ops")
    (root / "ops/hooks").mkdir(mode=0o700)
    for script in [ops / s for s in ("core-switch", "core-site", "core-launch")] + sorted((ops / "hooks").iterdir()):
        text = script.read_text().replace("/Users/Shared/nexbot-local", str(root))
        text = text.replace("stat -f '%u:%Lp'", "stat -c '%u:%a'").replace("stat -f '%Lp'", "stat -c '%a'")
        text = text.replace(" = 0:700 ", f" = {uid}:700 ").replace(" = 0:600 ", f" = {uid}:600 ")
        text = text.replace(" = 0:644 ", f" = {uid}:444 ").replace("sysctl -n kern.bootsessionuuid", "cat /proc/sys/kernel/random/boot_id")
        text = text.replace("http_port=8799", "http_port=18799").replace("/run/edge.sock", "/run/edge/edge.sock")
        text = text.replace("/run/workspace.sock", "/run/workspace/workspace.sock")
        target = root / "ops" / script.relative_to(ops)
        write_new(target, text.encode(), 0o700)
        if script.parent.name == "hooks":
            write_new(target.with_suffix(".sha256"), hashlib.sha256(text.encode()).hexdigest().encode())


def start(manager, name):
    domain, label = name.rsplit("/", 1)
    for args in (["enable", name], ["bootstrap", domain, str(manager.root / "launchd" / (label + ".plist"))]):
        if manager.dispatch(args)[0]:
            raise RuntimeError("cannot start " + label)


@contextmanager
def running(root, *, only_pg=False):
    private(root)
    jobs = {PG: pg_job(root)}
    if not only_pg:
        launcher = within(root, "ops/core-launch")
        jobs.update({
            NODE: Job([within(root, "node/bin/node"), within(root, "node/core/service.js"),
                       "start", "--data-dir=" + str(within(root, "source")), "--host=127.0.0.1",
                       "--port=18799", "--headless", "--account-workspaces"], {}),
            EDGE: Job([launcher, "edge"], {}),
            WORK: Job([launcher, "workspace"], {}),
            LEGACY: Job([launcher, "legacy"], {}),
            EXPORT: Job([within(root, "ops/core-admin"), "site", "export", "--root", root / "control"], {}),
        })
    with Supervisor(root, jobs).running() as manager:
        start(manager, PG)
        for _ in range(200):
            if not jobs[PG].live():
                raise RuntimeError("fixture PostgreSQL exited")
            if (root / "run/pg/.s.PGSQL.56432").is_socket():
                try:
                    identity = owner_sql(root, "postgres",
                        "SELECT current_setting('data_directory'),current_user,"
                        "current_setting('server_version_num')::int/10000,inet_server_addr() IS NULL")
                except sp.CalledProcessError:
                    pass
                else:
                    if identity != f"{root}/pg17|nex_bootstrap|17|t":
                        raise RuntimeError("wrong PG owner or cluster")
                    break
            time.sleep(.1)
        else:
            raise TimeoutError("fixture PG17")
        if not only_pg:
            start(manager, NODE)
        yield manager
