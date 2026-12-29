"""Component-only PG and launchctl checks, independent of the full assembly."""
from pathlib import Path
import os
import subprocess as sp
import sys

from supervisor import PG
from wsl_site import owner_cluster, owner_sql, private, running, within


def check(root, hold):
    private(root)
    if (root / "control").exists() or (root / "source").exists():
        raise ValueError("use an empty component-only fixture")
    if not (root / "pg17").exists():
        owner_cluster(root)
    with running(root, only_pg=True) as manager:
        pid = manager.jobs[PG].child.pid
        if owner_sql(root, "postgres", "SHOW listen_addresses") != "":
            raise RuntimeError("unexpected TCP listener")
        if hold:
            # The Rust test drives the real owner functions via the private socket.
            print("ready", flush=True)
            if sys.stdin.buffer.read(1) != b"C":
                raise RuntimeError("owner test interrupted")
        else:
            ctl = within(root, "bin/launchctl")
            info = sp.check_output([ctl, "print", PG], text=True, timeout=5)
            if f"pid = {pid}\n" not in info:
                raise RuntimeError("supervisor lost the postmaster")
        manager.delay = .25
        ctl = within(root, "bin/launchctl")
        sp.run([ctl, "disable", PG], check=True, timeout=5)
        out = sp.run([ctl, "bootout", PG], capture_output=True, timeout=5)
        if out.returncode != 36:
            raise RuntimeError("expected asynchronous bootout")
        manager.jobs[PG].child.wait(timeout=20)
        if (root / "pg17/postmaster.pid").exists() or (root / "run/pg/.s.PGSQL.56432").exists():
            raise RuntimeError("postmaster survived")
    print("WSL PG17 peer, job PID, delayed bootout and exit verified")


if __name__ == "__main__":
    os.umask(0o077)
    check(Path(sys.argv[1]), sys.argv[2:] == ["--hold"])
