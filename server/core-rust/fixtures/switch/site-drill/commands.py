#!/usr/bin/env python3
"""Fixture executables for an isolated core-site rehearsal, never production.

Copy this file as launchctl, lsof, ps and kill under the fixture's bin/
directory. The adjacent synthetic state is the only source of OS facts.
The four programs never signal a real process or call a service manager.
"""
import sqlite3
import sys
from pathlib import Path

GUI = "gui/501"
NODE = GUI + "/cn.nexorai.nexbot-core"
PREFIX = "system/cn.nexorai.core."
EDGE, WORK, LEGACY, EXPORT, PG = (PREFIX + s for s in ("edge", "workspace", "legacy", "export", "pg17"))
NODE_BIN = "/usr/local/bin/node"
ROOT = Path(__file__).resolve().parent.parent


def init():
    # Only initialize a new private fixture. Never adopt another database.
    dbfile = ROOT / "sim.sqlite"
    if not ROOT.name.startswith("nex-drill-") or not (ROOT / ".isolated").is_file():
        return 20
    dbfile.touch(mode=0o600, exist_ok=False)
    with sqlite3.connect(dbfile) as db:
        db.executescript("""
        PRAGMA application_id=913021;
        CREATE TABLE jobs(id TEXT PRIMARY KEY, pid INTEGER, uid INTEGER, program TEXT,
                          loaded INTEGER, disabled INTEGER, retiring INTEGER DEFAULT 0);
        CREATE TABLE scenario(k TEXT PRIMARY KEY, value INTEGER);
        CREATE TABLE events(seq INTEGER PRIMARY KEY, tool TEXT, verb TEXT,
                            old_writer INTEGER, rust_writer INTEGER);
        INSERT INTO scenario VALUES ('desktop',1),('bootout',36),('delay',2),
            ('warning',1),('other_node',1),('extra_listener',0),('legacy_opens_main',0);
        """)
        db.executemany("INSERT INTO jobs VALUES(?,?,?,?,?,?,0)", [
            (NODE, 70144, 501, NODE_BIN, 1, 0),
            (EDGE, 70201, 502, "/fixture/bin/core-edge", 0, 1),
            (WORK, 70202, 503, "/fixture/bin/core-service", 0, 1),
            (LEGACY, 70203, 501, NODE_BIN, 0, 1),
            (EXPORT, 0, 0, "/fixture/bin/core-admin", 1, 0),
            (PG, 70204, 504, "/fixture/bin/postgres", 1, 0),
        ])
    return 0


def launch(db, args, jobs, scenario):
    if len(args) < 2:
        return 64
    op, target = args[:2]
    if target.startswith(GUI) and not scenario["desktop"]:
        print("Could not find domain for user gui: 501", file=sys.stderr)
        return 113
    if op == "print-disabled":
        print("disabled services = {")
        for name, row in jobs.items():
            if name.startswith(target + "/"):
                print('    "' + name.split("/")[-1] + '" => ' + ("disabled" if row["disabled"] else "enabled"))
        print("}")
        return 0
    if op == "print" and target in (GUI, "system"):
        print(target + " = { services = {} }")
        return 0
    if op == "bootstrap" and len(args) == 3:
        target += "/" + Path(args[2]).stem
    if op == "kickstart":
        target = args[-1]
    if target not in jobs:
        return 64
    job = jobs[target]
    if op == "print":
        if not job["loaded"]:
            domain = "user gui: 501" if target == NODE else "system"
            print('Bad request.\nCould not find service "' + target.split("/")[-1] + '" in domain for ' + domain, file=sys.stderr)
            return 113
        print(target + " = {")
        print("    program = " + ("/usr/bin/caffeinate" if target == NODE else job["program"]))
        if job["pid"]:
            print("    pid =", job["pid"])
        print("    state =", "running" if job["pid"] else "not running")
        print("    exit timeout = 5\n}")
        return 0
    if op in ("disable", "enable"):
        db.execute("UPDATE jobs SET disabled=? WHERE id=?", (op == "disable", target))
        return 0
    if op == "bootout":
        if job["loaded"]:
            db.execute("UPDATE jobs SET loaded=0,retiring=? WHERE id=?", (scenario["delay"], target))
        return scenario["bootout"]
    if op in ("bootstrap", "kickstart"):
        if job["disabled"] or job["retiring"]:
            return 36
        db.execute("UPDATE jobs SET loaded=1 WHERE id=?", (target,))
        return 0
    return 64


def listing(db, args, live, scenario):
    with_args = any("args" in word or "command=" in word for word in args)
    print("1 0 1 0 /sbin/launchd")
    for name, row in live.items():
        extra = ""
        if with_args:
            if name == NODE:
                extra = " /fixture/release/service.js"
            elif name == LEGACY:
                extra = " /fixture/legacy/service.js"
        print(row["pid"], 1, row["pid"], row["uid"], row["program"] + extra)
    if scenario["other_node"]:
        print("79900 1 79900 501 " + NODE_BIN + (" /fixture/unrelated.js" if with_args else ""))
    db.execute("UPDATE jobs SET retiring=retiring-1 WHERE retiring>0")
    return 0


def opened(args, live, scenario):
    if scenario["warning"]:
        print("lsof: WARNING: fixture filesystem unavailable", file=sys.stderr)
    if "-iTCP:8799" in args:
        owners = [live[k]["pid"] for k in (NODE, EDGE) if k in live]
        if scenario["extra_listener"]:
            owners.append(70555)
        for pid in owners:
            print(f"p{pid}\nf27\nn127.0.0.1:8799")
        return 0 if owners else 1
    if "-U" in args:
        seen = False
        for name, path in [(LEGACY, "legacy/legacy.sock"), (WORK, "run/workspace/workspace.sock")]:
            if name in live:
                print("p{}\nf28\nn{}/{}".format(live[name]["pid"], ROOT, path))
                seen = True
        return 0 if seen else 1
    if "+D" in args or any(word.endswith((".db", ".db-wal", ".db-shm")) for word in args):
        owners = [live[k]["pid"] for k in (NODE, LEGACY)
                  if k in live and (k == NODE or "+D" in args or scenario["legacy_opens_main"])]
        for pid in owners:
            print(pid)
        return 0 if owners else 1
    return 64


def main(tool, args):
    if tool == "commands.py" and args == ["init"]:
        return init()
    if tool not in ("launchctl", "ps", "lsof", "kill"):
        return 64
    file = ROOT / "sim.sqlite"
    if not ROOT.name.startswith("nex-drill-") or not (ROOT / ".isolated").is_file() or file.is_symlink():
        return 20
    with sqlite3.connect(file.as_uri() + "?mode=rw", uri=True) as db:
        if db.execute("PRAGMA application_id").fetchone()[0] != 913021:
            return 20
        db.row_factory = sqlite3.Row
        db.execute("BEGIN IMMEDIATE")
        jobs = {r["id"]: r for r in db.execute("SELECT * FROM jobs")}
        scenario = dict(db.execute("SELECT k,value FROM scenario"))
        live = {k: j for k, j in jobs.items() if j["pid"] and (j["loaded"] or j["retiring"])}
        if tool == "launchctl":
            status = launch(db, args, jobs, scenario)
        elif tool == "ps":
            status = listing(db, args, live, scenario)
        elif tool == "lsof":
            status = opened(args, live, scenario)
        else:
            if not args or not args[-1].lstrip("-").isdecimal():
                return 64
            pid = abs(int(args[-1]))
            if pid <= 1 or pid not in {r["pid"] for r in live.values()}:
                return 1
            if "-0" not in args:
                db.execute("UPDATE jobs SET loaded=0,retiring=0 WHERE pid=?", (pid,))
            status = 0
        active = {r[0] for r in db.execute("SELECT id FROM jobs WHERE pid>0 AND (loaded OR retiring>0)")}
        db.execute("INSERT INTO events(tool,verb,old_writer,rust_writer) VALUES(?,?,?,?)",
                   (tool, (args or [""])[0], NODE in active, WORK in active or EDGE in active))
        return status


if __name__ == "__main__":
    sys.exit(main(Path(sys.argv[0]).name, sys.argv[1:]))
