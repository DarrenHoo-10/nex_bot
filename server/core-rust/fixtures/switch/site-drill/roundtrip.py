"""Exercise an assembled, isolated Linux site. Never publishes admission evidence."""
import http.client
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import time
from uuid import UUID, uuid4

from init_replay import initialize
from matrix import Trace, command, state
from routes import assert_installation, exact_end
from supervisor import NODE
from wsl_site import owner_sql, private, restoration, running, write_new


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def listener(root, program):
    # Require the actual public listener, not just a 200 from another process.
    lines = subprocess.check_output(
        ["lsof", "-w", "-nP", "-a", "-iTCP:18799", "-sTCP:LISTEN", "-Fpn"],
        timeout=5, text=True).splitlines()
    names = [s for s in lines if s.startswith("n")]
    pids = {int(s[1:]) for s in lines if s.startswith("p")}
    require(names == ["n127.0.0.1:18799"] and len(pids) == 1, "unexpected listener")
    proc = Path("/proc") / str(pids.pop())
    require((proc / "exe").samefile(root / program), "wrong listener executable")
    if program.endswith("/node"):
        args = (proc / "cmdline").read_bytes().split(b"\0")
        require(os.fsencode(root / "node/core/service.js") in args, "wrong legacy service")
    else:
        service = root / "current/bin/core-service"
        ops = json.loads((root / "control/operations.json").read_bytes())
        sock = Path(ops["work_socket"])
        require(sock.is_socket() and sock.resolve().is_relative_to(root), "wrong workspace socket")
        with open("/proc/net/unix") as table:
            rows = (line.strip().split(maxsplit=7) for line in table)
            inodes = [r[6] for r in rows if len(r) == 8 and r[7] == str(sock) and r[3] == "00010000"]
        require(len(inodes) == 1, "missing or duplicate workspace listener")
        for process in Path("/proc").glob("[0-9]*"):
            try:
                if (process / "exe").samefile(service) and any(
                    os.readlink(fd) == f"socket:[{inodes[0]}]" for fd in (process / "fd").iterdir()
                ):
                    return
            except (FileNotFoundError, PermissionError, ProcessLookupError):
                continue
        raise RuntimeError("workspace listener is not core-service")


def todos(token, create=None):
    # No proxies, redirects, external endpoints or credentials in argv/logs.
    client = http.client.HTTPConnection("127.0.0.1", 18799, timeout=8)
    headers = {"Authorization": "Bearer " + token, "Content-Type": "application/json"}
    try:
        if create:
            data = {"id": create, "title": create, "owner": "me", "priority": "普通", "date": None}
            client.request("POST", "/api/todos/save", json.dumps(data), headers)
        else:
            client.request("GET", "/api/todos", headers=headers)
        response = client.getresponse()
        require(response.status == 200, f"todo request returned {response.status}")
        body = json.load(response)
        if not create:
            return {item["id"] for item in body["items"] if item["title"] == item["id"]}
    finally:
        client.close()


def interrupt_and_resume(root, action, checkpoint, cut):
    args = [action, "--scope", "first-cut"]
    trace = Trace()
    hit = False

    transitions = []

    def observe(point, snapshot):
        nonlocal hit
        require(snapshot and snapshot["cut_id"] == cut, "cut identity changed")
        if action == "cut":
            require(not snapshot["rollback_id"], "unexpected automatic rollback")
            if point.boundary == "journal" and point.side == "after" and not snapshot["pending"]:
                step = snapshot["next"]
                if not transitions or transitions[-1] != step:
                    transitions.append(step)
                if step == "stop_node":
                    check_order(root, admitted=True)
        if (not hit and point.boundary == "journal" and point.side == "after"
                and snapshot["next"] == checkpoint and not snapshot["pending"]):
            hit = True
            return True
        return False

    code = command(root, args, trace, observe, 3600)
    require(code == 86 and hit, f"{action} missed {checkpoint}, exit {code}")
    saved = state(root)
    require(saved["next"] == checkpoint and saved["database_oid"], "lost checkpoint")
    print(f"{action} interrupted at {checkpoint}, resuming", flush=True)
    code = command(root, args, trace, observe, 3600)
    require(code == 0 and not trace.stack, f"{action} retry failed, exit {code}")
    exact_end(root, "cut" if action == "cut" else "online")
    result = state(root)
    if action == "cut":
        expected = ["preflight", "stop_node", "snapshot", "import_public", "analyze_public",
                    "activate_public", "start_public", "import_primary", "analyze_primary",
                    "activate_primary", "start_primary", "observe", "archive", "complete"]
        require(transitions[transitions.index("preflight"):] == expected, "unexpected import or activation order")
        check_order(root, admitted=False)
    for key in ("cut_id", "database_oid", "rollback_id"):
        require(saved[key] == result[key], "retry replaced the attempt")
    return result


def check_order(root, *, admitted):
    # The importer owns check_receipts in linked preflight and prepare_receipts
    # on the primary copy. Never invoke either from the driver.
    expected = ["preflight", "publish", "admission"]
    if not admitted:
        expected += ["public", "primary"]
    calls = (root / "run/import-order").read_text().splitlines()
    require(calls == expected, "missing, repeated or reordered import/admission calls")


def sealed_inputs(root, database, snapshot):
    for scope, key in [("public", "edge"), ("primary", "wid")]:
        proof = snapshot[scope + "_import"]
        stats = snapshot[scope + "_analysis"]
        require(proof["sealed"] and proof["wid"] == snapshot[key]
                and proof["batch"] == stats["batch"] and stats["wid"] == proof["wid"],
                "statistics or scope does not match import")
        require(("prepared_hash" in proof) == (scope == "primary"), "wrong preprocessing scope")
        digest = proof["prepared_hash"] if scope == "primary" else proof["source_hash"]
        require(re.fullmatch(r"[0-9a-f]{64}", digest), "invalid import digest")
        sql = f"""SELECT count(*)=1 FROM control.import_batch WHERE state='sealed'
                  AND batch_id='{UUID(proof["batch"])}' AND wid='{UUID(proof["wid"])}'
                  AND cut_id='{UUID(snapshot["cut_id"])}' AND snapshot=decode('{digest}', 'hex')"""
        require(owner_sql(root, database, sql) == "t", "sealed snapshot does not match controller")


def main(root):
    private(root)
    for path in ("source", "control", "run", "run/pg", "run/synthetic-session",
                 "node/bin/node", "node/core/service.js", "current/bin/core-edge",
                 "current/bin/core-service", "ops/core-admin", "ops/core-switch", "ops/core-site"):
        target = root / path
        require(target.resolve(strict=True) == target, "linked fixture path")
    site = assert_installation(root)
    session = root / "run/synthetic-session"
    info = session.stat()
    require(stat.S_ISREG(info.st_mode) and stat.S_IMODE(info.st_mode) == 0o600
            and info.st_nlink == 1 and info.st_uid == os.getuid(), "private synthetic session required")
    token = session.read_text("ascii").strip()
    require(re.fullmatch(r"[!-~]{16,512}", token), "invalid synthetic session")
    write_new(root / "run/import-order", b"")
    with restoration(root), running(root) as manager:
        for _ in range(250):
            require(manager.jobs[NODE].live(), "fixture Node exited")
            try:
                listener(root, "node/bin/node")
                break
            except (RuntimeError, subprocess.CalledProcessError):
                time.sleep(.1)
        else:
            raise TimeoutError("legacy listener")
        exercise(root, site, token)


def exercise(root, site, token):
    initialize(root, None)
    cut = state(root)["cut_id"]
    db = "nexbot_" + UUID(cut).hex
    require(owner_sql(root, "postgres", f"SELECT count(*) FROM pg_database WHERE datname='{db}'") == "0",
            "cut database already exists")
    before, after = ("drill-" + uuid4().hex for _ in range(2))
    todos(token, before)
    require(before in todos(token), "legacy write not visible")

    s = interrupt_and_resume(root, "cut", "analyze_primary", cut)
    sealed_inputs(root, db, s)
    listener(root, "current/bin/core-edge")
    require(before in todos(token), "legacy write not imported")
    todos(token, after)
    require(after in todos(token), "Rust write not visible")
    main_id, edge_id = UUID(site["wid"]), UUID(site["edge"])
    check = f"""SELECT (SELECT oid FROM pg_database WHERE datname=current_database())={int(s['database_oid'])}
        AND (SELECT count(DISTINCT wid)=2 AND count(*)=2 FROM control.import_batch
             WHERE wid IN ('{main_id}','{edge_id}') AND cut_id='{UUID(cut)}' AND state='sealed')
        AND (SELECT count(*)=2 FROM control.authority WHERE wid IN ('{main_id}','{edge_id}')
             AND phase='RUST_ACTIVE' AND cut_id='{UUID(cut)}')
        AND (SELECT count(*)=2 FROM app.todos WHERE wid='{main_id}'
             AND id IN ('{before}','{after}') AND title=id AND deleted_at IS NULL)"""
    require(owner_sql(root, db, check) == "t", "database, grants, batches or writes disagree")

    interrupt_and_resume(root, "rollback", "start_node", cut)
    listener(root, "node/bin/node")
    restored = todos(token)
    require(before in restored and after not in restored, "wrong return content")
    print("real-process roundtrip passed with two interrupted commands, no admission evidence issued")


if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit("usage: roundtrip.py /absolute/path/to/nex-drill-...")
    os.umask(0o077)
    main(Path(sys.argv[1]))
