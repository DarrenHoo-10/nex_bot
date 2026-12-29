#!/usr/bin/env python3
"""Offline signup slot pool preparation (default-off, invite-only Rust Core).

Prepares isolated empty G+W workspace pairs and PG registration slots in the
existing canary PostgreSQL database (127.0.0.1:56434) for an explicit,
operator-approved list of new emails read from a private local file.

Safety invariants:
- Never reconfigures or stops PostgreSQL, never runs migrations (pre-checks only),
  never deletes any database, role, or existing file, and never prints secrets
  or plaintext emails.
- Never reuses slots, never overwrites established identities, and rejects any
  email already present in the primary account, legacy Node workspaces, base
  canary, PG control schema, or deleted-identity records.
- Read-only inspection of ~/nexbot/data only; no data import.
"""

import argparse
import fcntl
import hashlib
import json
import os
import re
import secrets
import socket
import sqlite3
import sys
import uuid
from pathlib import Path as P

os.umask(0o077)

ISSUER = "https://user.nexorai.com.cn"
ORIGIN = "https://bot.nexorai.com.cn"
PG_HOST = "127.0.0.1"
PG_PORT = 56434
PG_ADMIN_USER = "canary_admin"

MIN_SLOT = 1
MAX_SLOT = 999
SLOT_PORT_BASE = 20000
SLOT_PORT_STRIDE = 5

EDGE_CONN_LIMIT = 3
WORK_CONN_LIMIT = 4
SLOT_CONNS = EDGE_CONN_LIMIT + WORK_CONN_LIMIT
EXISTING_CANARY_CONNS = 14
MIN_MAINTENANCE_HEADROOM = 10

# Stable 64-bit advisory lock key for serializing signup slot pool writes in PG.
PG_ADVISORY_LOCK_KEY = 0x52343437534C4F54

EMAIL_RE = re.compile(r"^[a-z0-9._+-]+@[a-z0-9.-]+$")
HEX64_RE = re.compile(r"^[0-9a-f]{64}$")
UUID_RE = re.compile(
    r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"
)
DB_NAME_RE = re.compile(r"^test_canary_[0-9a-f]{32}$")
SLOT_RE = re.compile(r"^(?:000[1-9]|00[1-9][0-9]|0[1-9][0-9]{2})$")
ROLE_RE = re.compile(r"^test_canary_[0-9a-f]{32}_s[0-9]{4}_(?:edge|second)$")

KEY_NAMES = (
    "g_to_n",
    "g_to_w",
    "w_to_g",
    "bridge",
    "index",
    "root",
    "workspace_key",
)

EMPTY_APP_TABLES = (
    "app.message",
    "app.bots",
    "app.conversations",
    "app.tasks",
    "app.model_connections",
    "app.attachment_objects",
)

EMPTY_EDGE_TABLES = (
    "control.external_identities",
    "control.user_sessions",
    "control.legacy_session",
)


class PrepareError(RuntimeError):
    """Fail-closed operational or invariant violation (never embeds secrets)."""


def sha256_hex(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def email_digest(normalized_email: str) -> str:
    return sha256_hex(normalized_email.encode("ascii"))


def normalize_email(raw: str) -> str:
    if not isinstance(raw, str):
        raise PrepareError("approved email entry must be a string")
    value = raw.strip().lower()
    if (
        not value
        or len(value) > 254
        or not value.isascii()
        or not EMAIL_RE.fullmatch(value)
    ):
        raise PrepareError("invalid approved email format")
    local, domain = value.split("@", 1)
    if (
        not local
        or len(local) > 64
        or not domain
        or "." not in domain
        or ".." in domain
        or domain.startswith(".")
        or domain.endswith(".")
    ):
        raise PrepareError("invalid approved email domain")
    return value


def require_private_dir(path: P) -> None:
    if not path.exists() or path.is_symlink() or not path.is_dir():
        raise PrepareError(f"missing or unsafe directory: {path}")
    if path.resolve() != path:
        raise PrepareError(f"non-canonical directory path: {path}")
    st = path.stat()
    if st.st_uid != os.getuid() or (st.st_mode & 0o077) != 0:
        raise PrepareError(f"unsafe directory permissions or owner: {path}")


def read_private_file(path: P) -> bytes:
    if not os.path.lexists(path) or path.is_symlink() or not path.is_file():
        raise PrepareError(f"missing or unsafe file: {path}")
    if path.resolve() != path:
        raise PrepareError(f"non-canonical file path: {path}")
    st = path.stat()
    if st.st_uid != os.getuid() or (st.st_mode & 0o077) != 0:
        raise PrepareError(f"unsafe file permissions or owner: {path}")
    return path.read_bytes()


def fsync_dir(path: P) -> None:
    fd = os.open(str(path), os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def write_exclusive(path: P, payload: bytes | dict) -> None:
    raw = (
        payload
        if isinstance(payload, bytes)
        else (
            json.dumps(payload, ensure_ascii=False, separators=(",", ":"))
            + "\n"
        ).encode("utf-8")
    )
    fd = os.open(str(path), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    try:
        with os.fdopen(fd, "wb") as f:
            f.write(raw)
            f.flush()
            os.fsync(f.fileno())
    except BaseException:
        raise
    fsync_dir(path.parent)


def write_atomic(path: P, payload: bytes | dict) -> None:
    raw = (
        payload
        if isinstance(payload, bytes)
        else (
            json.dumps(payload, ensure_ascii=False, separators=(",", ":"))
            + "\n"
        ).encode("utf-8")
    )
    tmp = path.parent / f".{path.name}.tmp.{os.getpid()}.{secrets.token_hex(8)}"
    fd = os.open(str(tmp), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    try:
        with os.fdopen(fd, "wb") as f:
            f.write(raw)
            f.flush()
            os.fsync(f.fileno())
        os.replace(tmp, path)
        fsync_dir(path.parent)
    except BaseException:
        if os.path.lexists(tmp):
            try:
                os.unlink(tmp)
            except OSError:
                pass
        raise


def slot_ports(slot: str) -> dict[str, int]:
    if not SLOT_RE.fullmatch(slot):
        raise PrepareError(f"invalid slot: {slot}")
    base = SLOT_PORT_BASE + SLOT_PORT_STRIDE * int(slot)
    return {
        "edge_public": base + 1,
        "workspace": base + 2,
        "edge_internal": base + 3,
        "node": base + 4,
        "issuer": base + 5,
    }


def check_ports_free(slot: str) -> None:
    ports = slot_ports(slot)
    for role_name, port in ports.items():
        try:
            with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
                sock.bind((PG_HOST, port))
        except OSError as exc:
            raise PrepareError(
                f"slot {slot} port {port} ({role_name}) is unavailable"
            ) from exc


def load_approved_emails(path: P) -> list[str]:
    """Read approved new emails from a private file and return unique sha256 digests.

    Accepts either:
    - JSON: {"version": 1, "emails": [...]} or a JSON array of email strings
    - UTF-8 line-delimited text (blank lines and '#' comments ignored)

    Returns lowercase 64-hex sha256 digests in input order. Plaintext emails
    are discarded immediately after normalization and hashing.
    """
    raw = read_private_file(path).decode("utf-8")
    stripped = raw.strip()
    if not stripped:
        raise PrepareError("approved email file is empty; refusing to open slots")

    items: list[str]
    if stripped.startswith("{") or stripped.startswith("["):
        parsed = json.loads(stripped)
        if isinstance(parsed, dict):
            if parsed.get("version") != 1 or not isinstance(
                parsed.get("emails"), list
            ):
                raise PrepareError(
                    "invalid JSON approved email manifest (expected version=1 and emails list)"
                )
            items = parsed["emails"]
        elif isinstance(parsed, list):
            items = parsed
        else:
            raise PrepareError("invalid JSON approved email manifest")
    else:
        items = [
            line
            for line in raw.splitlines()
            if line.strip() and not line.lstrip().startswith("#")
        ]

    if not items:
        raise PrepareError("approved email list is empty; refusing to open slots")

    digests: list[str] = []
    seen: set[str] = set()
    for entry in items:
        norm = normalize_email(entry)
        digest = email_digest(norm)
        if digest in seen:
            raise PrepareError("duplicate email detected in approved input list")
        seen.add(digest)
        digests.append(digest)
    return digests


def open_sqlite_ro(db_path: P, allowed_root: P) -> sqlite3.Connection:
    resolved = db_path.resolve()
    if (
        db_path.is_symlink()
        or not resolved.is_file()
        or not resolved.is_relative_to(allowed_root.resolve())
    ):
        raise PrepareError(f"unsafe sqlite path: {db_path}")
    if resolved.stat().st_uid != os.getuid():
        raise PrepareError(f"unexpected sqlite owner: {db_path}")
    conn = sqlite3.connect(resolved.as_uri() + "?mode=ro", uri=True, timeout=2)
    conn.execute("PRAGMA query_only=ON")
    conn.execute("PRAGMA trusted_schema=OFF")
    return conn


def sqlite_has_table(conn: sqlite3.Connection, table_name: str) -> bool:
    row = conn.execute(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?",
        (table_name,),
    ).fetchone()
    return row is not None


def inspect_legacy_node_readonly(
    node_data: P, lab: P, relay_dir: P
) -> tuple[set[str], set[str], set[str], set[str]]:
    """Inspect ~/nexbot/data, base canary, and deleted-workspace tombstones read-only.

    Returns:
      - forbidden_email_hashes: sha256 of every email observed in primary,
        legacy Node account workspaces, deleted workspaces, or base canary.
      - existing_core_ids: every workspaces.core_id observed in Node DBs.
      - deleted_hints: lowercase sha256 or raw token hashes from deleted
        identity records to reject any deleted-identity doubt.
      - existing_oss_hashes: sha256 core_id hashes already used in Node
        attachment_objects prefixes.
    """
    if not node_data.exists() or node_data.is_symlink() or not node_data.is_dir():
        raise PrepareError(f"missing or unsafe legacy node data dir: {node_data}")

    forbidden_emails: set[str] = set()
    existing_core_ids: set[str] = set()
    deleted_hints: set[str] = set()
    existing_oss_hashes: set[str] = set()

    # Base single-account canary email hash (nxc1) must never be allocated as a signup slot.
    base_sha = read_private_file(relay_dir / "account.sha256").decode("ascii").strip()
    if not HEX64_RE.fullmatch(base_sha):
        raise PrepareError("invalid base canary relay/account.sha256")
    forbidden_emails.add(base_sha)

    # Also cross-check lab/state/issuer.json if present.
    issuer_file = lab / "state/issuer.json"
    if os.path.lexists(issuer_file):
        issuer_cfg = json.loads(read_private_file(issuer_file))
        if isinstance(issuer_cfg, dict) and isinstance(issuer_cfg.get("email"), str):
            raw_email = issuer_cfg["email"].strip().lower()
            if raw_email:
                forbidden_emails.add(email_digest(raw_email))

    # Collect primary core.db, all account-workspaces/*/core.db, and any deleted-workspaces/*/core.db.
    sqlite_dbs: list[P] = [node_data / "core.db"]
    account_ws_dir = node_data / "account-workspaces"
    if account_ws_dir.exists():
        if account_ws_dir.is_symlink() or not account_ws_dir.is_dir():
            raise PrepareError("unsafe account-workspaces directory")
        for candidate in sorted(account_ws_dir.glob("*/core.db")):
            sqlite_dbs.append(candidate)

    deleted_ws_dir = node_data / "deleted-workspaces"
    if deleted_ws_dir.exists():
        if deleted_ws_dir.is_symlink() or not deleted_ws_dir.is_dir():
            raise PrepareError("unsafe deleted-workspaces directory")
        for item in sorted(deleted_ws_dir.iterdir()):
            if item.is_symlink():
                raise PrepareError(f"unsafe symlink in deleted-workspaces: {item}")
            if item.is_dir() and (item / "core.db").exists():
                sqlite_dbs.append(item / "core.db")
            elif item.is_file() and item.suffix == ".json":
                # Inspect tombstone metadata read-only for any recorded email/hash.
                try:
                    meta = json.loads(item.read_bytes())
                except Exception as exc:
                    raise PrepareError(
                        f"unreadable deleted-workspace tombstone: {item.name}"
                    ) from exc
                if isinstance(meta, dict):
                    for field in ("email", "account", "emailSha256", "email_sha256"):
                        val = meta.get(field)
                        if isinstance(val, str) and val.strip():
                            low = val.strip().lower()
                            if HEX64_RE.fullmatch(low):
                                deleted_hints.add(low)
                            elif "@" in low:
                                deleted_hints.add(email_digest(low))

    for db_path in sqlite_dbs:
        conn = open_sqlite_ro(db_path, node_data)
        try:
            if sqlite_has_table(conn, "users"):
                for (raw_email,) in conn.execute(
                    "SELECT email FROM users WHERE email IS NOT NULL"
                ).fetchall():
                    if isinstance(raw_email, str) and raw_email.strip():
                        forbidden_emails.add(email_digest(raw_email.strip().lower()))
            if sqlite_has_table(conn, "workspaces"):
                for (cid,) in conn.execute(
                    "SELECT core_id FROM workspaces WHERE core_id IS NOT NULL"
                ).fetchall():
                    if isinstance(cid, str) and cid.strip():
                        existing_core_ids.add(cid.strip())
            if sqlite_has_table(conn, "deleted_subjects"):
                for (subj,) in conn.execute(
                    "SELECT subject FROM deleted_subjects WHERE subject IS NOT NULL"
                ).fetchall():
                    if isinstance(subj, str) and subj.strip():
                        low = subj.strip().lower()
                        if HEX64_RE.fullmatch(low):
                            deleted_hints.add(low)
                        elif "@" in low:
                            deleted_hints.add(email_digest(low))
            if sqlite_has_table(conn, "attachment_objects"):
                for (obj_key,) in conn.execute(
                    "SELECT object_key FROM attachment_objects WHERE object_key LIKE 'nexbot/attachments/v1/%'"
                ).fetchall():
                    if isinstance(obj_key, str):
                        parts = obj_key.split("/")
                        if len(parts) >= 4 and HEX64_RE.fullmatch(parts[3]):
                            existing_oss_hashes.add(parts[3])
        finally:
            conn.close()

    return forbidden_emails, existing_core_ids, deleted_hints, existing_oss_hashes


def verify_migrations_readonly(conn, migrations_dir: P | None) -> None:
    """Pre-check PG migrations and control.signup_slot schema without running migrations."""
    failed = conn.run("SELECT count(*) FROM _sqlx_migrations WHERE NOT success")[0][0]
    if failed != 0:
        raise PrepareError(f"PG has {failed} failed _sqlx_migrations entries")

    applied = {
        int(ver): bytes(chk)
        for ver, chk in conn.run(
            "SELECT version, checksum FROM _sqlx_migrations WHERE success"
        )
    }
    if 1000 not in applied:
        raise PrepareError(
            "migration 1000_signup_slots.sql is not applied in _sqlx_migrations (pre-check only; not running migrations)"
        )

    if migrations_dir is not None:
        if (
            not migrations_dir.exists()
            or migrations_dir.is_symlink()
            or not migrations_dir.is_dir()
        ):
            raise PrepareError(f"invalid migrations directory: {migrations_dir}")
        expected: dict[int, bytes] = {}
        for sql_file in sorted(migrations_dir.glob("*.sql")):
            ver_part = sql_file.name.split("_", 1)[0]
            if not ver_part.isdigit():
                raise PrepareError(f"unexpected migration filename: {sql_file.name}")
            expected[int(ver_part)] = hashlib.sha384(sql_file.read_bytes()).digest()
        if 1000 not in expected:
            raise PrepareError("1000_signup_slots.sql missing from migrations directory")
        if applied != expected:
            raise PrepareError(
                "PG _sqlx_migrations versions/checksums do not match migrations directory"
            )

    # Verify control.signup_slot exists, has RLS + FORCE RLS, required columns, and PK/UNIQUE indexes.
    tbl_rows = conn.run(
        "SELECT oid, relrowsecurity, relforcerowsecurity FROM pg_class "
        "WHERE oid = to_regclass('control.signup_slot') AND relkind = 'r'"
    )
    if len(tbl_rows) != 1:
        raise PrepareError("table control.signup_slot does not exist")
    slot_oid, rls, force_rls = tbl_rows[0]
    if not (rls and force_rls):
        raise PrepareError("control.signup_slot must enable RLS and FORCE ROW LEVEL SECURITY")

    cols = {
        name: typ
        for name, typ in conn.run(
            "SELECT attname, format_type(atttypid, atttypmod) "
            "FROM pg_attribute WHERE attrelid = :oid AND attnum > 0 AND NOT attisdropped",
            oid=slot_oid,
        )
    }
    required_cols = {
        "wid": "uuid",
        "runtime_wid": "uuid",
        "slot": "text",
        "email_sha256": "text",
        "state": "text",
    }
    for col_name, col_type in required_cols.items():
        if cols.get(col_name) != col_type:
            raise PrepareError(
                f"control.signup_slot missing or mismatched column {col_name} ({col_type})"
            )

    # Verify single-column unique/PK constraints on wid (PK), runtime_wid, slot, email_sha256.
    uniq_cols: dict[str, bool] = {}
    for is_pk, col in conn.run(
        "SELECT i.indisprimary, a.attname::text FROM pg_index i "
        "JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = i.indkey[0] "
        "WHERE i.indrelid = :oid AND i.indisunique AND i.indisvalid AND i.indpred IS NULL "
        "AND i.indnkeyatts = 1",
        oid=slot_oid,
    ):
        uniq_cols[col] = uniq_cols.get(col, False) or bool(is_pk)
    if not uniq_cols.get("wid", False):
        raise PrepareError("control.signup_slot must have PRIMARY KEY(wid)")
    for ucol in ("runtime_wid", "slot", "email_sha256"):
        if ucol not in uniq_cols:
            raise PrepareError(f"control.signup_slot must enforce UNIQUE({ucol})")

    # Verify all app.* tables enforce RLS + FORCE RLS.
    app_rls = conn.run(
        "SELECT count(*), bool_and(relrowsecurity AND relforcerowsecurity) "
        "FROM pg_class WHERE relnamespace = 'app'::regnamespace AND relkind = 'r'"
    )
    app_count, all_rls = app_rls[0]
    if app_count < 388 or all_rls is not True:
        raise PrepareError(
            f"app schema RLS verification failed (tables={app_count}, all_rls={all_rls})"
        )

    # Verify control.provision(uuid, name, text) exists.
    prov = conn.run(
        "SELECT count(*) FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace "
        "WHERE n.nspname = 'control' AND p.proname = 'provision' "
        "AND pg_get_function_identity_arguments(p.oid) = 'w uuid, login_role name, p text'"
    )[0][0]
    if prov != 1:
        raise PrepareError("control.provision(uuid, name, text) function not found")


def inspect_pg_capacity(conn, maintenance_headroom: int) -> tuple[int, int, int]:
    """Return (max_connections, total_unavailable_for_signup, max_total_slots)."""
    max_conns = int(conn.run("SHOW max_connections")[0][0])
    su_reserved = int(conn.run("SHOW superuser_reserved_connections")[0][0])
    reserved_extra = int(conn.run("SHOW reserved_connections")[0][0])
    # PostgreSQL's reserved connections count toward maintenance, but role checks
    # and readiness probes also need space outside those privileged seats.
    headroom = max(maintenance_headroom, MIN_MAINTENANCE_HEADROOM, su_reserved + reserved_extra + 4)
    overhead = EXISTING_CANARY_CONNS + headroom
    available = max_conns - overhead
    max_slots = max(0, available // SLOT_CONNS)
    return max_conns, overhead, min(max_slots, MAX_SLOT)


def collect_pg_state(conn, db_name: str) -> dict:
    """Read existing PG control state (slots, emails, deleted subjects, occupied slots/core_ids)."""
    pg_forbidden_emails: set[str] = set()
    pg_deleted_hints: set[str] = set()

    for raw_email, own_bound_digest in conn.run(
        "SELECT u.email, s.email_sha256 FROM control.users u "
        "LEFT JOIN control.signup_slot s ON s.wid=u.wid AND s.state='bound' "
        "AND u.id='local-owner' AND u.status='active' WHERE u.email IS NOT NULL"
    ):
        if isinstance(raw_email, str) and raw_email.strip():
            digest = email_digest(raw_email.strip().lower())
            if digest != own_bound_digest:
                pg_forbidden_emails.add(digest)

    for (subj,) in conn.run(
        "SELECT subject FROM control.deleted_subjects WHERE subject IS NOT NULL"
    ):
        if isinstance(subj, str) and subj.strip():
            low = subj.strip().lower()
            if HEX64_RE.fullmatch(low):
                pg_deleted_hints.add(low)
            elif "@" in low:
                pg_deleted_hints.add(email_digest(low))

    for subj, ext_status in conn.run(
        "SELECT subject, status FROM control.external_identities WHERE subject IS NOT NULL"
    ):
        if isinstance(subj, str) and subj.strip():
            low = subj.strip().lower()
            target_set = pg_deleted_hints if ext_status != "active" else pg_forbidden_emails
            if HEX64_RE.fullmatch(low):
                target_set.add(low)
            elif "@" in low:
                target_set.add(email_digest(low))

    workspaces_by_wid: dict[str, dict] = {}
    occupied_slots: set[str] = set()
    used_core_ids: set[str] = set()
    used_wids: set[str] = set()

    for wid, legacy_key, legacy_core_id, public_core_id, status in conn.run(
        "SELECT wid::text, legacy_key, legacy_core_id, public_core_id, status "
        "FROM control.workspace"
    ):
        workspaces_by_wid[wid] = {
            "wid": wid,
            "legacy_key": legacy_key,
            "legacy_core_id": legacy_core_id,
            "public_core_id": public_core_id,
            "status": status,
        }
        used_wids.add(wid)
        used_core_ids.add(legacy_core_id)
        used_core_ids.add(public_core_id)
        m = re.fullmatch(r"signup-(?:edge|work):([0-9]{4})", legacy_key)
        if m:
            occupied_slots.add(m.group(1))

    authority_by_wid: dict[str, dict] = {}
    for wid, cut_id, phase, cut_epoch in conn.run(
        "SELECT wid::text, cut_id::text, phase, cut_epoch FROM control.authority"
    ):
        authority_by_wid[wid] = {
            "cut_id": cut_id,
            "phase": phase,
            "cut_epoch": int(cut_epoch),
        }

    slots_by_email: dict[str, dict] = {}
    slots_by_slot: dict[str, dict] = {}
    for wid, runtime_wid, slot, sha_val, state_val in conn.run(
        "SELECT wid::text, runtime_wid::text, slot, email_sha256, state "
        "FROM control.signup_slot ORDER BY slot"
    ):
        rec = {
            "wid": wid,
            "runtime_wid": runtime_wid,
            "slot": slot,
            "email_sha256": sha_val,
            "state": state_val,
        }
        slots_by_email[sha_val] = rec
        slots_by_slot[slot] = rec
        occupied_slots.add(slot)

    role_prefix = f"{db_name}_s"
    for (rolname,) in conn.run(
        "SELECT rolname FROM pg_roles WHERE rolname LIKE :pat",
        pat=role_prefix + "%",
    ):
        m = re.fullmatch(
            re.escape(db_name) + r"_s([0-9]{4})_(?:edge|second)", rolname
        )
        if m:
            occupied_slots.add(m.group(1))

    return {
        "forbidden_emails": pg_forbidden_emails,
        "deleted_hints": pg_deleted_hints,
        "workspaces_by_wid": workspaces_by_wid,
        "authority_by_wid": authority_by_wid,
        "slots_by_email": slots_by_email,
        "slots_by_slot": slots_by_slot,
        "occupied_slots": occupied_slots,
        "used_core_ids": used_core_ids,
        "used_wids": used_wids,
    }


def collect_disk_occupied_slots(signup_root: P) -> set[str]:
    occupied: set[str] = set()
    if not signup_root.exists():
        return occupied
    require_private_dir(signup_root)
    for child in signup_root.iterdir():
        if child.name == ".prepare.lock":
            continue
        if re.fullmatch(r"[0-9]{4}", child.name):
            occupied.add(child.name)
    return occupied


def verify_slot_local_files(
    slot_root: P,
    db_name: str,
    public_core_id: str,
    expected_slot: str,
    expected_sha: str,
    expected_g_wid: str,
    expected_w_wid: str,
    expected_cut: str,
    require_ready: bool,
) -> tuple[dict, bool]:
    """Verify local private files for an existing slot match PG metadata.

    Returns (lab_json, has_ready). Raises PrepareError on any mismatch or unsafe perms.
    """
    require_private_dir(slot_root)
    slot_state = slot_root / "state"
    require_private_dir(slot_state)
    for sub in (
        slot_root / "logs",
        slot_root / "run",
        slot_root / "run/protection",
        slot_root / "run/edge",
        slot_root / "run/edge/tmp",
        slot_root / "run/workspace",
        slot_root / "run/workspace/tmp",
    ):
        require_private_dir(sub)

    actual_db = read_private_file(slot_state / "database").decode("ascii").strip()
    if actual_db != db_name:
        raise PrepareError(f"slot {expected_slot} database file mismatch")

    for kname in KEY_NAMES:
        raw_key = read_private_file(slot_state / kname)
        if len(raw_key) != 32:
            raise PrepareError(f"slot {expected_slot} key file {kname} invalid length")

    lab_cfg = json.loads(read_private_file(slot_state / "lab.json"))
    if (
        not isinstance(lab_cfg, dict)
        or lab_cfg.get("slot") != expected_slot
        or lab_cfg.get("email_sha256") != expected_sha
        or lab_cfg.get("edge") != expected_g_wid
        or lab_cfg.get("primary") != expected_w_wid
        or lab_cfg.get("cut") != expected_cut
        or not HEX64_RE.fullmatch(str(lab_cfg.get("edge_pw", "")))
        or not HEX64_RE.fullmatch(str(lab_cfg.get("workspace_pw", "")))
    ):
        raise PrepareError(f"slot {expected_slot} lab.json conflicts with PG state")

    ports = slot_ports(expected_slot)
    edge_cfg = json.loads(read_private_file(slot_state / "edge.json"))
    if (
        not isinstance(edge_cfg, dict)
        or edge_cfg.get("wid") != expected_g_wid
        or edge_cfg.get("primary") != expected_w_wid
        or edge_cfg.get("cut_id") != expected_cut
        or edge_cfg.get("core_id") != public_core_id
        or edge_cfg.get("origin") != ORIGIN
        or edge_cfg.get("workspace") != f"{PG_HOST}:{ports['workspace']}"
        or edge_cfg.get("node") != f"{PG_HOST}:{ports['node']}"
        or edge_cfg.get("issuer") != f"{PG_HOST}:{ports['issuer']}"
    ):
        raise PrepareError(f"slot {expected_slot} edge.json conflicts with contract")

    ws_cfg = json.loads(read_private_file(slot_state / "workspace.json"))
    if (
        not isinstance(ws_cfg, dict)
        or ws_cfg.get("wid") != expected_w_wid
        or ws_cfg.get("cut_id") != expected_cut
        or ws_cfg.get("core_id") != public_core_id
        or ws_cfg.get("origin") != ORIGIN
        or ws_cfg.get("edge_internal") != f"{PG_HOST}:{ports['edge_internal']}"
        or not UUID_RE.fullmatch(str(ws_cfg.get("workspace_core_id", "")))
    ):
        raise PrepareError(
            f"slot {expected_slot} workspace.json conflicts with contract"
        )

    ready_path = slot_state / "ready"
    has_ready = os.path.lexists(ready_path)
    if require_ready and not has_ready:
        raise PrepareError(f"slot {expected_slot} missing ready marker")
    if has_ready:
        ready_cfg = json.loads(read_private_file(ready_path))
        expected_ready = {
            "version": 1,
            "slot": expected_slot,
            "edge": expected_g_wid,
            "primary": expected_w_wid,
            "cut": expected_cut,
        }
        if ready_cfg != expected_ready:
            raise PrepareError(f"slot {expected_slot} ready marker mismatch")

    return lab_cfg, has_ready


def create_slot_local_files(
    slot_root: P,
    db_name: str,
    public_core_id: str,
    slot: str,
    email_sha: str,
    g_wid: str,
    w_wid: str,
    cut_id: str,
    workspace_core_id: str,
    edge_pw: str,
    workspace_pw: str,
) -> None:
    """Create private 0700 dirs and 0600 key/config files (without ready marker)."""
    if os.path.lexists(slot_root):
        raise PrepareError(f"slot directory already exists: {slot_root}")

    slot_state = slot_root / "state"
    for d in (
        slot_root,
        slot_state,
        slot_root / "logs",
        slot_root / "run",
        slot_root / "run/protection",
        slot_root / "run/edge",
        slot_root / "run/edge/tmp",
        slot_root / "run/workspace",
        slot_root / "run/workspace/tmp",
    ):
        d.mkdir(mode=0o700)

    write_exclusive(slot_state / "database", db_name.encode("ascii"))

    key_paths: dict[str, str] = {}
    for kname in KEY_NAMES:
        kpath = slot_state / kname
        write_exclusive(kpath, secrets.token_bytes(32))
        key_paths[kname] = str(kpath)

    lab_cfg = {
        "slot": slot,
        "email_sha256": email_sha,
        "cut": cut_id,
        "edge": g_wid,
        "primary": w_wid,
        "edge_pw": edge_pw,
        "workspace_pw": workspace_pw,
    }
    write_exclusive(slot_state / "lab.json", lab_cfg)

    ports = slot_ports(slot)
    common = {
        "cut_id": cut_id,
        "cut_epoch": 1,
        "core_id": public_core_id,
        "origin": ORIGIN,
        "protection": str(slot_root / "run/protection"),
        "shared_feishu": None,
    }
    edge_cfg = {
        **common,
        "wid": g_wid,
        "primary": w_wid,
        "workspace_epoch": 1,
        "legacy": [],
        "workspace": f"{PG_HOST}:{ports['workspace']}",
        "node": f"{PG_HOST}:{ports['node']}",
        "issuer": f"{PG_HOST}:{ports['issuer']}",
        "ui": None,
        **{k: v for k, v in key_paths.items() if k != "workspace_key"},
    }
    write_exclusive(slot_state / "edge.json", edge_cfg)

    ws_cfg = {
        **common,
        "wid": w_wid,
        "workspace_core_id": workspace_core_id,
        "incoming": key_paths["g_to_w"],
        "outgoing": key_paths["w_to_g"],
        "bridge": key_paths["bridge"],
        "workspace_key": key_paths["workspace_key"],
        "edge_internal": f"{PG_HOST}:{ports['edge_internal']}",
    }
    write_exclusive(slot_state / "workspace.json", ws_cfg)
    fsync_dir(slot_root)
    fsync_dir(slot_root.parent)


def provision_slot_in_pg(
    conn,
    db_name: str,
    public_core_id: str,
    slot: str,
    email_sha: str,
    g_wid: str,
    w_wid: str,
    cut_id: str,
    workspace_core_id: str,
    edge_pw: str,
    workspace_pw: str,
    maintenance_headroom: int,
) -> None:
    """Atomically provision PG workspaces, roles, empty G/W seeds, and control.signup_slot."""
    edge_role = f"{db_name}_s{slot}_edge"
    work_role = f"{db_name}_s{slot}_second"
    if (
        len(edge_role) > 63
        or len(work_role) > 63
        or not ROLE_RE.fullmatch(edge_role)
        or not ROLE_RE.fullmatch(work_role)
    ):
        raise PrepareError(f"invalid role identifier for slot {slot}")
    if not (HEX64_RE.fullmatch(edge_pw) and HEX64_RE.fullmatch(workspace_pw)):
        raise PrepareError("generated role password failed format check")
    if not (
        SLOT_RE.fullmatch(slot)
        and HEX64_RE.fullmatch(email_sha)
        and UUID_RE.fullmatch(g_wid)
        and UUID_RE.fullmatch(w_wid)
        and UUID_RE.fullmatch(cut_id)
        and UUID_RE.fullmatch(workspace_core_id)
    ):
        raise PrepareError("invalid slot metadata for PG provisioning")

    conn.run("BEGIN")
    try:
        conn.run(
            "SELECT pg_advisory_xact_lock(:key)",
            key=PG_ADVISORY_LOCK_KEY,
        )

        # Re-check capacity and conflicts under transaction advisory lock.
        _, _, max_slots = inspect_pg_capacity(conn, maintenance_headroom)
        current_slots = conn.run("SELECT count(*) FROM control.signup_slot")[0][0]
        if current_slots + 1 > max_slots:
            raise PrepareError(
                f"PG connection capacity exhausted ({current_slots}/{max_slots} slots)"
            )

        dup_slot = conn.run(
            "SELECT 1 FROM control.signup_slot WHERE slot = :slot OR email_sha256 = :sha",
            slot=slot,
            sha=email_sha,
        )
        if dup_slot:
            raise PrepareError(f"concurrent conflict on slot {slot} or email digest")

        dup_ws = conn.run(
            "SELECT 1 FROM control.workspace WHERE wid IN (cast(:g as uuid), cast(:w as uuid)) "
            "OR legacy_key IN (:gk, :wk) OR legacy_core_id = :core",
            g=g_wid,
            w=w_wid,
            gk=f"signup-edge:{slot}",
            wk=f"signup-work:{slot}",
            core=workspace_core_id,
        )
        if dup_ws:
            raise PrepareError(f"workspace key or UUID collision for slot {slot}")

        dup_roles = conn.run(
            "SELECT 1 FROM pg_roles WHERE rolname IN (:er, :wr)",
            er=edge_role,
            wr=work_role,
        )
        if dup_roles:
            raise PrepareError(f"PG roles already exist for slot {slot}")

        # Re-check no existing user email in control.users matches this digest.
        for (raw_email,) in conn.run(
            "SELECT email FROM control.users WHERE email IS NOT NULL"
        ):
            if (
                isinstance(raw_email, str)
                and raw_email.strip()
                and email_digest(raw_email.strip().lower()) == email_sha
            ):
                raise PrepareError("email matches an existing control.users record")

        roles = (
            (
                g_wid,
                "edge",
                f"signup-edge:{slot}",
                edge_role,
                edge_pw,
                EDGE_CONN_LIMIT,
            ),
            (
                w_wid,
                "runtime",
                f"signup-work:{slot}",
                work_role,
                workspace_pw,
                WORK_CONN_LIMIT,
            ),
        )

        for wid, purpose, legacy_key, role, pw, conn_limit in roles:
            conn.run(
                "INSERT INTO control.workspace(wid, legacy_key, legacy_core_id, public_core_id) "
                "VALUES (cast(:wid as uuid), :key, :core, :public)",
                wid=wid,
                key=legacy_key,
                core=workspace_core_id,
                public=public_core_id,
            )
            conn.run(
                "INSERT INTO control.authority(wid, cut_id, phase, cut_epoch) "
                "VALUES (cast(:wid as uuid), cast(:cut as uuid), 'RUST_ACTIVE', 1)",
                wid=wid,
                cut=cut_id,
            )
            conn.run(
                f"CREATE ROLE {role} NOLOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE"
            )
            conn.run(
                "SELECT control.provision(cast(:wid as uuid), cast(:role as name), cast(:purpose as text))",
                wid=wid,
                role=role,
                purpose=purpose,
            )
            conn.run(
                f"ALTER ROLE {role} LOGIN CONNECTION LIMIT {conn_limit} PASSWORD '{pw}'"
            )

        # Seed empty G and W under restricted roles with real writer fences and deferred checks.
        for wid, purpose, _, role, _, _ in roles:
            conn.run(f"SET LOCAL SESSION AUTHORIZATION {role}")
            conn.run("SELECT set_config('app.wid', :wid, true)", wid=wid)
            boot = str(uuid.uuid4())
            epoch = conn.run(
                "SELECT control.claim(cast(:cut as uuid), 1, cast(:boot as uuid))",
                cut=cut_id,
                boot=boot,
            )[0][0]
            conn.run(
                "SELECT control.bind_writer(cast(:cut as uuid), 1, cast(:boot as uuid), cast(:epoch as bigint))",
                cut=cut_id,
                boot=boot,
                epoch=epoch,
            )
            if purpose == "edge":
                conn.run(
                    "INSERT INTO control.users "
                    "VALUES (app.current_wid(), 'local-owner', 'Owner', 'active', 1, 1, NULL, NULL)"
                )
                conn.run(
                    "INSERT INTO control.workspaces "
                    "VALUES (app.current_wid(), 'personal', :core, 1, 'local-owner', 'NexBot', 'active', 1, 1)",
                    core=public_core_id,
                )
                conn.run(
                    "INSERT INTO control.memberships "
                    "VALUES (app.current_wid(), 'personal', 'local-owner', 'active', 1, 1)"
                )
                # Empty signup slot: no external_identities row; provider unconnected with version=1.
                conn.run(
                    "INSERT INTO control.identity_provider "
                    "VALUES (app.current_wid(), 1, 'nex-user', :issuer, 'NexBot', NULL, FALSE, 1)",
                    issuer=ISSUER,
                )
                conn.run(
                    "INSERT INTO control.signup_slot(wid, runtime_wid, slot, email_sha256) "
                    "VALUES (app.current_wid(), cast(:runtime_wid as uuid), :slot, :sha)",
                    runtime_wid=w_wid,
                    slot=slot,
                    sha=email_sha,
                )
            else:
                conn.run("INSERT INTO app.sync_head(wid) VALUES (app.current_wid())")
                conn.run(
                    "INSERT INTO app.users VALUES (app.current_wid(), 'local-owner', 'active')"
                )
                conn.run(
                    "INSERT INTO app.memberships VALUES (app.current_wid(), 'personal', 'local-owner', 'active')"
                )
            conn.run("SET CONSTRAINTS ALL IMMEDIATE")
            conn.run("RESET SESSION AUTHORIZATION")
            conn.run("SET CONSTRAINTS ALL DEFERRED")

        conn.run("COMMIT")
    except BaseException:
        try:
            conn.run("ROLLBACK")
        except Exception:
            pass
        raise


def verify_slot_isolation(
    connect_fn,
    db_name: str,
    slot: str,
    email_sha: str,
    g_wid: str,
    w_wid: str,
    edge_pw: str,
    workspace_pw: str,
    base_g_wid: str,
    base_w_wid: str,
    expect_empty: bool,
) -> None:
    """Verify restricted roles, RLS isolation from base canary/peer, and empty initial state."""
    edge_role = f"{db_name}_s{slot}_edge"
    work_role = f"{db_name}_s{slot}_second"

    g_conn = connect_fn(db_name, edge_role, edge_pw)
    try:
        if g_conn.run(
            "SELECT control.allowed(cast(:wid as uuid), ARRAY['edge'])", wid=g_wid
        ) != [[True]]:
            raise PrepareError(f"slot {slot} edge role denied own wid")
        if g_conn.run(
            "SELECT control.allowed(cast(:wid as uuid), ARRAY['runtime'])", wid=w_wid
        ) != [[False]]:
            raise PrepareError(f"slot {slot} edge role improperly allowed runtime wid")
        if g_conn.run(
            "SELECT control.allowed(cast(:wid as uuid), ARRAY['edge'])", wid=base_g_wid
        ) != [[False]]:
            raise PrepareError(f"slot {slot} edge role leaked into base canary wid")

        g_conn.run("BEGIN")
        try:
            g_conn.run("SELECT set_config('app.wid', :wid, true)", wid=g_wid)
            rows = g_conn.run(
                "SELECT wid::text, runtime_wid::text, slot, email_sha256, state "
                "FROM control.signup_slot"
            )
            if len(rows) != 1 or tuple(rows[0][:4]) != (g_wid, w_wid, slot, email_sha):
                raise PrepareError(
                    f"slot {slot} RLS/signup_slot visibility verification failed"
                )
            if expect_empty:
                if rows[0][4] != "reserved":
                    raise PrepareError(
                        f"slot {slot} expected initial state 'reserved', got {rows[0][4]}"
                    )
                for tbl in EMPTY_EDGE_TABLES:
                    cnt = g_conn.run(f"SELECT count(*) FROM {tbl}")[0][0]
                    if cnt != 0:
                        raise PrepareError(f"slot {slot} non-empty edge table {tbl}")
                prov_rows = g_conn.run(
                    "SELECT external_identity_id, connected, version "
                    "FROM control.identity_provider WHERE id = 1"
                )
                if prov_rows != [[None, False, 1]]:
                    raise PrepareError(
                        f"slot {slot} unexpected initial identity_provider state"
                    )
                user_email = g_conn.run(
                    "SELECT email FROM control.users WHERE id = 'local-owner'"
                )
                if user_email != [[None]]:
                    raise PrepareError(f"slot {slot} initial control.users.email must be NULL")
        finally:
            g_conn.run("ROLLBACK")
    finally:
        g_conn.close()

    w_conn = connect_fn(db_name, work_role, workspace_pw)
    try:
        if w_conn.run(
            "SELECT control.allowed(cast(:wid as uuid), ARRAY['runtime'])", wid=w_wid
        ) != [[True]]:
            raise PrepareError(f"slot {slot} runtime role denied own wid")
        if w_conn.run(
            "SELECT control.allowed(cast(:wid as uuid), ARRAY['edge'])", wid=g_wid
        ) != [[False]]:
            raise PrepareError(f"slot {slot} runtime role improperly allowed edge wid")
        if w_conn.run(
            "SELECT control.allowed(cast(:wid as uuid), ARRAY['runtime'])",
            wid=base_w_wid,
        ) != [[False]]:
            raise PrepareError(f"slot {slot} runtime role leaked into base canary wid")

        if expect_empty:
            w_conn.run("BEGIN")
            try:
                w_conn.run("SELECT set_config('app.wid', :wid, true)", wid=w_wid)
                if w_conn.run("SELECT count(*) FROM app.sync_head")[0][0] != 1:
                    raise PrepareError(f"slot {slot} missing initial app.sync_head row")
                if w_conn.run(
                    "SELECT id, status FROM app.users"
                ) != [["local-owner", "active"]]:
                    raise PrepareError(f"slot {slot} unexpected initial app.users seed")
                if w_conn.run(
                    "SELECT workspace_id, user_id, status FROM app.memberships"
                ) != [["personal", "local-owner", "active"]]:
                    raise PrepareError(
                        f"slot {slot} unexpected initial app.memberships seed"
                    )
                for tbl in EMPTY_APP_TABLES:
                    cnt = w_conn.run(f"SELECT count(*) FROM {tbl}")[0][0]
                    if cnt != 0:
                        raise PrepareError(f"slot {slot} non-empty app table {tbl}")
            finally:
                w_conn.run("ROLLBACK")
    finally:
        w_conn.close()


def next_free_slot(occupied: set[str]) -> str:
    for num in range(MIN_SLOT, MAX_SLOT + 1):
        candidate = f"{num:04d}"
        if candidate not in occupied:
            return candidate
    raise PrepareError("all signup slots 0001..0999 are occupied")


def fresh_uuid(used: set[str]) -> str:
    for _ in range(16):
        candidate = str(uuid.uuid4())
        if candidate not in used:
            used.add(candidate)
            return candidate
    raise PrepareError("failed to allocate unique UUIDv4")


def build_relay_routes(
    conn,
    signup_root: P,
    db_name: str,
    public_core_id: str,
) -> list[dict[str, str]]:
    """Build deterministic relay route list from active PG slots verified ready on disk."""
    rows = conn.run(
        "SELECT s.slot, s.email_sha256, s.wid::text, s.runtime_wid::text, "
        "       a.cut_id::text, wg.status, ww.status "
        "FROM control.signup_slot s "
        "JOIN control.workspace wg ON wg.wid = s.wid "
        "JOIN control.workspace ww ON ww.wid = s.runtime_wid "
        "JOIN control.authority a ON a.wid = s.wid "
        "ORDER BY s.slot"
    )
    routes: list[dict[str, str]] = []
    for slot, sha_val, g_wid, w_wid, cut_id, g_status, w_status in rows:
        if g_status != "active" or w_status != "active":
            continue
        if not (SLOT_RE.fullmatch(slot) and HEX64_RE.fullmatch(sha_val)):
            raise PrepareError(f"corrupt PG signup_slot entry: {slot}")
        slot_root = signup_root / slot
        if not os.path.lexists(slot_root / "state/ready"):
            raise PrepareError(
                f"active PG slot {slot} is missing ready marker on disk"
            )
        verify_slot_local_files(
            slot_root=slot_root,
            db_name=db_name,
            public_core_id=public_core_id,
            expected_slot=slot,
            expected_sha=sha_val,
            expected_g_wid=g_wid,
            expected_w_wid=w_wid,
            expected_cut=cut_id,
            require_ready=True,
        )
        routes.append({"slot": slot, "emailSha256": sha_val})
    return routes


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Offline signup slot pool allocator (invite-only, default-off)."
    )
    parser.add_argument(
        "emails_file",
        type=P,
        help="Path to private (0600/0400) file containing approved new emails (JSON or one per line).",
    )
    parser.add_argument(
        "--migrations-dir",
        type=P,
        default=None,
        help="Optional SQL migrations directory for full SHA-384 checksum pre-check (never executes migrations).",
    )
    parser.add_argument(
        "--maintenance-headroom",
        type=int,
        default=MIN_MAINTENANCE_HEADROOM,
        help=f"Total PG maintenance headroom including reserved connections (default {MIN_MAINTENANCE_HEADROOM}, min {MIN_MAINTENANCE_HEADROOM}).",
    )
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    if not __debug__:
        raise PrepareError("refusing to run with Python assertions disabled (-O)")
    if os.getuid() == 0 or P.home().stat().st_uid != os.getuid():
        raise PrepareError("run as the unprivileged canary owner")

    args = parse_args(sys.argv[1:] if argv is None else argv)
    if args.maintenance_headroom < MIN_MAINTENANCE_HEADROOM:
        raise PrepareError(
            f"maintenance headroom must be >= {MIN_MAINTENANCE_HEADROOM}"
        )

    lab = P.home() / "nex-work/rust-lab"
    root = lab.parent / "rust-canary"
    state = root / "state"
    relay_dir = root / "relay"
    signup_root = root / "signup"
    node_data = P.home() / "nexbot/data"

    require_private_dir(lab)
    require_private_dir(root)
    require_private_dir(state)
    require_private_dir(relay_dir)
    if not (state / "ready").is_file() or (state / "ready").is_symlink():
        raise PrepareError("base rust-canary is not initialized (missing state/ready)")

    # Parse approved new emails from restricted file before touching PG or disk.
    approved_digests = load_approved_emails(args.emails_file)

    # Read base canary configuration (read-only; never mutates base state).
    db_name = read_private_file(state / "database").decode("ascii").strip()
    if not DB_NAME_RE.fullmatch(db_name):
        raise PrepareError("invalid base canary database name")
    admin_pw = read_private_file(state / "admin.pg").decode("ascii").strip()
    if not admin_pw:
        raise PrepareError("empty base canary admin.pg")

    base_edge = json.loads(read_private_file(state / "edge.json"))
    base_ws = json.loads(read_private_file(state / "workspace.json"))
    base_lab = json.loads(read_private_file(state / "lab.json"))
    public_core_id = str(base_edge.get("core_id", ""))
    base_origin = str(base_edge.get("origin", ""))
    base_ws_core_id = str(base_ws.get("workspace_core_id", ""))
    base_g_wid = str(base_lab.get("edge", ""))
    base_w_wid = str(base_lab.get("primary", ""))
    if (
        not public_core_id
        or base_origin != ORIGIN
        or not UUID_RE.fullmatch(base_ws_core_id)
        or not UUID_RE.fullmatch(base_g_wid)
        or not UUID_RE.fullmatch(base_w_wid)
    ):
        raise PrepareError("unexpected base canary state metadata")

    # Ensure signup root exists (0700) and take local process lock.
    if not os.path.lexists(signup_root):
        signup_root.mkdir(mode=0o700)
        fsync_dir(root)
    require_private_dir(signup_root)

    lock_path = signup_root / ".prepare.lock"
    lock_fd = os.open(str(lock_path), os.O_RDWR | os.O_CREAT, 0o600)
    try:
        fcntl.flock(lock_fd, fcntl.LOCK_EX)

        # Read-only scan of ~/nexbot/data, base canary, and deleted-workspace tombstones.
        node_forbidden, node_core_ids, node_deleted_hints, node_oss_hashes = (
            inspect_legacy_node_readonly(node_data, lab, relay_dir)
        )

        # Import vendored pg8000 from rust-lab (same library as create-canary.py).
        tools_dir = lab / "pkg/tools"
        require_private_dir(tools_dir)
        sys.path.insert(0, str(tools_dir))
        from pg8000.native import Connection  # type: ignore

        def connect(database: str, user: str, pw: str):
            return Connection(
                user,
                password=pw,
                database=database,
                host=PG_HOST,
                port=PG_PORT,
                timeout=8,
            )

        admin_conn = connect(db_name, PG_ADMIN_USER, admin_pw)
        try:
            # Verify live PG target matches local canary cluster (never stop/restart PG).
            actual_data_dir = admin_conn.run("SHOW data_directory")[0][0]
            actual_listen = admin_conn.run("SHOW listen_addresses")[0][0]
            if actual_data_dir != str(state / "db") or actual_listen != PG_HOST:
                raise PrepareError("PG cluster data_directory or listen_addresses mismatch")

            # Pre-check migrations & control.signup_slot schema (never executes migrations).
            verify_migrations_readonly(admin_conn, args.migrations_dir)

            pg_state = collect_pg_state(admin_conn, db_name)
            disk_occupied = collect_disk_occupied_slots(signup_root)
            occupied_slots = pg_state["occupied_slots"] | disk_occupied

            forbidden_emails = node_forbidden | pg_state["forbidden_emails"]
            deleted_hints = node_deleted_hints | pg_state["deleted_hints"]
            used_core_ids = (
                node_core_ids
                | pg_state["used_core_ids"]
                | {public_core_id, base_ws_core_id, "personal"}
            )
            used_wids = pg_state["used_wids"] | {base_g_wid, base_w_wid}

            # Classify every approved email digest before making any changes (fail-closed).
            to_create: list[str] = []
            to_recover: list[dict] = []
            existing_ready: list[dict] = []

            for digest in approved_digests:
                if digest in forbidden_emails:
                    raise PrepareError(
                        f"refusing approved email {digest[:12]}...: already exists in primary, legacy Node, base canary, or PG control.users"
                    )
                if digest in deleted_hints:
                    raise PrepareError(
                        f"refusing approved email {digest[:12]}...: matches deleted-identity tombstone"
                    )

                existing = pg_state["slots_by_email"].get(digest)
                if existing is None:
                    to_create.append(digest)
                    continue

                slot = existing["slot"]
                g_wid = existing["wid"]
                w_wid = existing["runtime_wid"]
                ws_g = pg_state["workspaces_by_wid"].get(g_wid)
                ws_w = pg_state["workspaces_by_wid"].get(w_wid)
                auth_g = pg_state["authority_by_wid"].get(g_wid)
                auth_w = pg_state["authority_by_wid"].get(w_wid)
                if (
                    ws_g is None
                    or ws_w is None
                    or auth_g is None
                    or auth_w is None
                    or ws_g["status"] != "active"
                    or ws_w["status"] != "active"
                    or auth_g["cut_id"] != auth_w["cut_id"]
                ):
                    raise PrepareError(
                        f"refusing email {digest[:12]}...: existing slot {slot} is inactive, deleted, or inconsistent"
                    )

                slot_root = signup_root / slot
                lab_cfg, has_ready = verify_slot_local_files(
                    slot_root=slot_root,
                    db_name=db_name,
                    public_core_id=public_core_id,
                    expected_slot=slot,
                    expected_sha=digest,
                    expected_g_wid=g_wid,
                    expected_w_wid=w_wid,
                    expected_cut=auth_g["cut_id"],
                    require_ready=False,
                )
                if has_ready:
                    existing_ready.append(
                        {
                            "slot": slot,
                            "email_sha256": digest,
                            "edge": g_wid,
                            "primary": w_wid,
                            "state": existing["state"],
                        }
                    )
                else:
                    if existing["state"] != "reserved":
                        raise PrepareError(
                            f"slot {slot} has state={existing['state']} without ready marker; refusing to recover"
                        )
                    to_recover.append(
                        {
                            "slot": slot,
                            "email_sha256": digest,
                            "edge": g_wid,
                            "primary": w_wid,
                            "cut": auth_g["cut_id"],
                            "lab": lab_cfg,
                        }
                    )

            # Capacity pre-check for all newly requested slots.
            max_conns, overhead, max_slots = inspect_pg_capacity(
                admin_conn, args.maintenance_headroom
            )
            existing_slot_count = len(pg_state["slots_by_slot"])
            if existing_slot_count + len(to_create) > max_slots:
                raise PrepareError(
                    f"PG connection capacity exceeded: existing={existing_slot_count}, "
                    f"new={len(to_create)}, max_slots={max_slots} "
                    f"(max_connections={max_conns}, reserved_overhead={overhead}, per_slot={SLOT_CONNS})"
                )

            # Complete crash-interrupted slots (PG committed, local files verified, ready missing).
            recovered_count = 0
            for rec in to_recover:
                slot = rec["slot"]
                verify_slot_isolation(
                    connect_fn=connect,
                    db_name=db_name,
                    slot=slot,
                    email_sha=rec["email_sha256"],
                    g_wid=rec["edge"],
                    w_wid=rec["primary"],
                    edge_pw=rec["lab"]["edge_pw"],
                    workspace_pw=rec["lab"]["workspace_pw"],
                    base_g_wid=base_g_wid,
                    base_w_wid=base_w_wid,
                    expect_empty=True,
                )
                write_atomic(
                    signup_root / slot / "state/ready",
                    {
                        "version": 1,
                        "slot": slot,
                        "edge": rec["edge"],
                        "primary": rec["primary"],
                        "cut": rec["cut"],
                    },
                )
                recovered_count += 1
                print(
                    f"slot={slot} status=recovered sha256={rec['email_sha256'][:12]}... "
                    f"edge={rec['edge']} primary={rec['primary']}",
                    flush=True,
                )

            # Allocate and provision each brand-new approved email.
            created_count = 0
            for digest in to_create:
                slot = next_free_slot(occupied_slots)
                occupied_slots.add(slot)
                check_ports_free(slot)

                g_wid = fresh_uuid(used_wids)
                w_wid = fresh_uuid(used_wids)
                cut_id = fresh_uuid(used_wids)
                workspace_core_id = ""
                for _ in range(16):
                    cand = str(uuid.uuid4())
                    oss_hash = sha256_hex(cand.encode("ascii"))
                    if (
                        cand not in used_core_ids
                        and cand not in used_wids
                        and oss_hash not in node_oss_hashes
                    ):
                        workspace_core_id = cand
                        used_core_ids.add(cand)
                        node_oss_hashes.add(oss_hash)
                        break
                if not workspace_core_id:
                    raise PrepareError("failed to allocate unique workspace_core_id")
                edge_pw = secrets.token_hex(32)
                workspace_pw = secrets.token_hex(32)

                # Step 1: write private local directory and configs (without ready marker).
                slot_root = signup_root / slot
                create_slot_local_files(
                    slot_root=slot_root,
                    db_name=db_name,
                    public_core_id=public_core_id,
                    slot=slot,
                    email_sha=digest,
                    g_wid=g_wid,
                    w_wid=w_wid,
                    cut_id=cut_id,
                    workspace_core_id=workspace_core_id,
                    edge_pw=edge_pw,
                    workspace_pw=workspace_pw,
                )

                # Step 2: atomic PG provisioning with restricted roles and writer fences.
                provision_slot_in_pg(
                    conn=admin_conn,
                    db_name=db_name,
                    public_core_id=public_core_id,
                    slot=slot,
                    email_sha=digest,
                    g_wid=g_wid,
                    w_wid=w_wid,
                    cut_id=cut_id,
                    workspace_core_id=workspace_core_id,
                    edge_pw=edge_pw,
                    workspace_pw=workspace_pw,
                    maintenance_headroom=args.maintenance_headroom,
                )

                # Step 3: verify restricted-role isolation and empty state.
                verify_slot_isolation(
                    connect_fn=connect,
                    db_name=db_name,
                    slot=slot,
                    email_sha=digest,
                    g_wid=g_wid,
                    w_wid=w_wid,
                    edge_pw=edge_pw,
                    workspace_pw=workspace_pw,
                    base_g_wid=base_g_wid,
                    base_w_wid=base_w_wid,
                    expect_empty=True,
                )

                # Step 4: atomically mark slot ready.
                write_atomic(
                    slot_root / "state/ready",
                    {
                        "version": 1,
                        "slot": slot,
                        "edge": g_wid,
                        "primary": w_wid,
                        "cut": cut_id,
                    },
                )
                created_count += 1
                print(
                    f"slot={slot} status=created sha256={digest[:12]}... "
                    f"edge={g_wid} primary={w_wid}",
                    flush=True,
                )

            for rec in existing_ready:
                print(
                    f"slot={rec['slot']} status=existing({rec['state']}) "
                    f"sha256={rec['email_sha256'][:12]}... "
                    f"edge={rec['edge']} primary={rec['primary']}",
                    flush=True,
                )

            # Step 5: atomically generate r/relay/signup-routes.json (hashes only, no plaintext emails).
            routes = build_relay_routes(admin_conn, signup_root, db_name, public_core_id)
            write_atomic(
                relay_dir / "signup-routes.json",
                {"version": 1, "routes": routes},
            )
            print(
                f"signup-prepare complete: created={created_count} recovered={recovered_count} "
                f"existing={len(existing_ready)} total_routes={len(routes)} max_slots={max_slots}",
                flush=True,
            )
            return 0
        finally:
            admin_conn.close()
    finally:
        try:
            fcntl.flock(lock_fd, fcntl.LOCK_UN)
        finally:
            os.close(lock_fd)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except PrepareError as exc:
        print(f"signup-prepare refused: {exc}", file=sys.stderr, flush=True)
        sys.exit(1)
