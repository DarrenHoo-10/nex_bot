#!/usr/bin/env python3
"""Read-only operator report across G and W. Private transfer between the reporting services, never the public API."""
import argparse
from datetime import datetime, timedelta, timezone
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

TZ = timezone(timedelta(hours=8))
DAY = 86_400_000
ROOT = Path(__file__).resolve().parent
PSQL = ["psql"]
CHANNELS = ("agent", "bot", "group")


def read_rows(database, sql, start, end):
    if not re.fullmatch(r"[a-zA-Z0-9_.-]+", database):
        raise ValueError("Use a database name, never a connection string")
    args = PSQL + ["-X", "-w", "-qAt", "-v", "ON_ERROR_STOP=1", "-v", f"start_ms={start}",
                   "-v", f"end_ms={end}", "-d", database]
    query = ("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;\n"
             "SET LOCAL statement_timeout='12s'; SET LOCAL lock_timeout='500ms';\n"
             "SET LOCAL TIME ZONE 'Asia/Shanghai';\n" + sql + "\nCOMMIT;")
    result = subprocess.run(args, input=query, text=True, capture_output=True, encoding="utf-8")
    if result.returncode:
        raise RuntimeError("Database read failed. Check reporting grants, schema and statement timeout.")
    return [json.loads(line) for line in result.stdout.splitlines() if line]


def summarize(people, reports, include_estimates, start, end):
    result = []
    for day in range(32):
        lower = start + (day if day < 30 else 23 if day == 30 else 0) * DAY
        upper = min(lower + DAY, end) if day < 30 else end
        total = {"active": 0, "firstLogin": 0, "sessions": 0, "messages": 0,
                 "agent": 0, "bot": 0, "group": 0, "inferred": 0}
        for account, first in people.items():
            if first is not None and lower <= first < upper:
                total["firstLogin"] += 1
            active = False
            for bucket, channel, messages, sessions, all_messages, all_sessions, _, _ in reports.get(account, []):
                if bucket != day:
                    continue
                if channel not in CHANNELS or not (0 <= sessions <= messages <= all_messages and
                                                    sessions <= all_sessions <= all_messages):
                    raise ValueError("Unexpected activity counters")
                total["inferred"] += all_messages - messages
                if include_estimates:
                    messages, sessions = all_messages, all_sessions
                total["messages"] += messages
                total["sessions"] += sessions
                total[channel] += sessions
                active |= messages > 0
            total["active"] += int(active)
        result.append(total)
    return result


def collect(edge, workspaces):
    now = datetime.now(TZ)
    end = int(now.timestamp() * 1000)
    start = int(now.replace(hour=0, minute=0, second=0, microsecond=0).timestamp() * 1000) - 29 * DAY
    directory = read_rows(edge, (ROOT / "accounts.sql").read_text(encoding="utf-8"), start, end)
    if not directory:
        raise RuntimeError("No active accounts visible. Check the G reporting scope.")
    reports = {}
    for db in workspaces:
        for wid, rows in read_rows(db, (ROOT / "activity.sql").read_text(encoding="utf-8"), start, end):
            if wid in reports:
                raise RuntimeError("Workspace visible on two shards. Resolve the duplicate first.")
            reports[wid] = rows
    scopes = {}
    for key, flag in (("all", None), ("external", False), ("internal", True)):
        people = {wid: first for wid, internal, first, _ in directory if flag is None or internal == flag}
        scopes[key] = {
            "accounts": len(people),
            "missing": len(people.keys() - reports.keys()),
            "confirmed": summarize(people, reports, False, start, end),
            "inclusive": summarize(people, reports, True, start, end),
        }
    users = []
    for wid, internal, first, subject in directory:
        if not re.fullmatch(r"[0-9a-f]{32}", subject):
            raise ValueError("Unexpected identity subject, cannot reliably resolve user")
        user = {"subject": subject, "workspace": wid, "firstLogin": first, "internal": internal, "missing": wid not in reports}
        for key, estimates in (("confirmed", False), ("inclusive", True)):
            series = summarize({wid: first}, reports, estimates, start, end)
            latest = max((r[7 if estimates else 6] or 0 for r in reports.get(wid, []) if r[0] == 31), default=0)
            user[key] = {"days": sum(d["active"] for d in series[:30]), "last": latest,
                         "periods": [[d["sessions"], d["messages"]] for d in series[29:]]}
        users.append(user)
    if len({u["subject"] for u in users}) != len(users):
        raise ValueError("Ambiguous account identity")
    return {"version": 2, "asOf": end, "start": start, "users": users, **scopes}


def publish(folder, data):
    if not folder.is_absolute() or folder.is_symlink() or folder.stat().st_mode & 0o077:
        raise ValueError("Use an absolute private output directory (0700)")
    target = folder / "platform-activity.json"
    with tempfile.NamedTemporaryFile(dir=folder, mode="w", encoding="utf-8", delete=False) as f:
        try:
            json.dump(data, f, separators=(",", ":"))
            f.flush()
            os.fsync(f.fileno())
            os.replace(f.name, target)
        finally:
            Path(f.name).unlink(missing_ok=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--edge", required=True, help="G database name")
    parser.add_argument("--workspace", action="append", required=True, help="W database name, once per shard")
    parser.add_argument("--output-dir", type=Path, required=True, help="Private directory for the mTLS report")
    args = parser.parse_args()
    data = collect(args.edge, args.workspace)
    publish(args.output_dir, data)


if __name__ == "__main__":
    main()
