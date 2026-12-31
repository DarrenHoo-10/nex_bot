#!/usr/bin/env python3
"""Operator-only sync. No application database credentials are handed to the web server."""
import grp
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import time


def session_directory(subjects):
    # The fixed read-only projection runs with the identity host's local maintenance
    # connection, as in its database backup. No passwords leave the container.
    if not subjects or any(not re.fullmatch(r"[a-f0-9]{32}", s) for s in subjects):
        raise ValueError("Invalid identity scope")
    ids = ",".join("'" + s + "'" for s in subjects)
    query = ("START TRANSACTION READ ONLY;\n"
             "SELECT JSON_ARRAY(user_id,display_name,handle,role,disabled_at IS NOT NULL) "
             "FROM user_accounts WHERE delete_at IS NULL AND user_id IN (" + ids + ");\nCOMMIT;\n")
    cmd = ["docker", "exec", "-i", "usercenter-mysql", "sh", "-c",
           'MYSQL_PWD="$MYSQL_ROOT_PASSWORD" exec mysql --default-character-set=utf8mb4 --batch '
           '--skip-column-names --raw -uroot nexorai_identity']
    result = subprocess.run(cmd, input=query, capture_output=True, encoding="utf-8", timeout=15)
    if result.returncode:
        raise RuntimeError("Directory projection failed")
    return {uid: (name, handle, role, bool(disabled)) for uid, name, handle, role, disabled
            in map(json.loads, result.stdout.splitlines())}


def merge(data):
    if data["version"] not in (1, 2) or data["all"]["accounts"] != len(data["users"]):
        raise ValueError("Invalid report")
    if not -60_000 <= time.time()*1000 - data["asOf"] <= 1_800_000:
        raise ValueError("Origin snapshot stale")
    users = data["users"]
    identities = session_directory([row["subject"] for row in users])
    accounts = {}
    for row in users:
        # Older private snapshots have no workspace mapping. Never forward
        # either kind of cross-service identifier through /api/activity.
        workspace = row.pop("workspace", None)
        uid = row.pop("subject")
        entry = identities.get(uid)
        if entry:
            name, handle, role, disabled = entry
            row.update(name=name, handle=handle, role=role, status="disabled" if disabled else "active")
            if workspace:
                accounts[workspace] = {"name": name, "handle": handle}
        else:
            row.update(name="未匹配用户", handle="", role="", status="missing")
    if not identities:
        raise ValueError("No account matched the user center")
    data["version"] = 1
    return data, {"asOf": data["asOf"], "accounts": accounts}


def sync():
    origin = os.environ["ADMIN_REPORT_ORIGIN"]
    server = "gcp-tw.nexbot.internal"
    tls = "/etc/nginx/nex-gcp-tw/"
    result = subprocess.run([
        "curl", "--disable", "--silent", "--show-error", "--fail", "--noproxy", "*",
        "--connect-timeout", "5", "--max-time", "25", "--max-filesize", "8388608",
        "--resolve", f"{server}:26443:{origin}", "--header", "Host: " + server,
        "--cert", tls+"seoul-client.crt", "--key", tls+"seoul-client.key", "--cacert", tls+"ca.crt",
        f"https://{server}:26443/_private/nexbot/activity-v1",
    ], check=True, stdout=subprocess.PIPE)
    report, accounts = merge(json.loads(result.stdout))
    folder = Path("/var/lib/nexbot-admin")
    publish(folder / "accounts.json", accounts)
    publish(folder / "report.json", report)
    print("Activity sync: accounts=%d unmatched=%d missing_workspaces=%d" %
          (len(report["users"]), sum(row["status"] == "missing" for row in report["users"]), report["all"]["missing"]))


def publish(target, report):
    with tempfile.NamedTemporaryFile(dir=target.parent, mode="w", encoding="utf-8", delete=False) as f:
        try:
            json.dump(report, f, ensure_ascii=False, separators=(",", ":"))
            f.flush()
            os.fchown(f.fileno(), 0, grp.getgrnam("nexbot-admin").gr_gid)
            os.fchmod(f.fileno(), 0o640)
            os.fsync(f.fileno())
            os.replace(f.name, target)
        finally:
            Path(f.name).unlink(missing_ok=True)


if __name__ == "__main__":
    sync()
