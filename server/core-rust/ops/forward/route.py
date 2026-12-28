"""Offline Seoul relay nginx route generator for a single migrated formal account.

Generates nginx maps and location blocks from a pinned, offline copy of
`relay-base.conf` + `relay-base.sha256` and an authenticated private routing
manifest (`<workspaceKey>.route.json` + `<workspaceKey>.route.sig` verified
against `<workspaceKey>.route-key` in an independent 0700 owner-only directory).

Safety invariants:
- Default-OFF: if no verified `active` manifest with `explicitSwitchConfirmed`
  is supplied, zero migrated (`nxf1`) rules are emitted.
- Preserves legacy single-account canary (`nxc1`), invite-only signup slots
  (`nxc2_0001..0999`), and all unselected Node users (`http://nexbot_mac`).
- Rejects any email, phone, or port collision with `nxc1`, `nxc2`, or reserved
  ports, and verifies plaintext operator hints against the signed manifest's
  SHA-256 digests before generating nginx rules.
- Email/phone hints select a login-start verifier ONLY (never authorization);
  registration endpoints are never routed to the migrated formal account;
  callbacks/polls/sessions bind strictly to their own transaction marker;
  `proxy_next_upstream off;` prevents cross-backend retry / dual execution.
- Never modifies live nginx files or reloads services.
"""

import hashlib
import hmac
import json
import os
import re
import stat
import uuid
from pathlib import Path as P

os.umask(0o077)
if not __debug__:
    raise RuntimeError("validation requires assertions")

ISSUER = "https://user.nexorai.com.cn"
PUBLIC_ORIGIN = "https://bot.nexorai.com.cn"
ROUTE_PREFIX = "nxf1"
ROUTE_SIG_TAG = "nex-route-v1"
MANIFEST_KIND = "forward-single-account-route"
MIGRATED_EDGE_PORT_MIN = 25101
MIGRATED_EDGE_PORT_MAX = 25999
MAX_SAFE_INT = 9_007_199_254_740_991
MAX_SIGNUP_SLOTS = 999
MAX_MANIFEST_BYTES = 64 * 1024
MAX_SIG_BYTES = 4096
EMAIL_PATTERN_BYTES = 2048

Q = r"\\x22"
S = r"\\s*"
JKEY = r"\\x22[^\\x22\\x5c]*\\x22"
JSTR = r"\\x22[^\\x22\\x5c]*(?:\\x5c.[^\\x22\\x5c]*)*\\x22"
JNUM = r"-?(?:0|[1-9][0-9]*)(?:[.][0-9]+)?(?:[eE][+-]?[0-9]+)?"
JVAL = f"(?:{JSTR}|{JNUM}|true|false|null)"
PWD_METHOD = f"(?:{Q}(?:password)?{Q}|null)"

HEX64_RE = re.compile(r"^[0-9a-f]{64}$")
HEX32_RE = re.compile(r"^[0-9a-f]{32}$")
SAFE_DEC_RE = re.compile(r"^(?:0|[1-9][0-9]{0,15})$")
CN_PHONE_RE = re.compile(r"^\+861[3-9][0-9]{9}$")

EXPECTED_MANIFEST_KEYS = frozenset(
    {
        "version",
        "kind",
        "state",
        "explicitSwitchConfirmed",
        "issuer",
        "publicOrigin",
        "routePrefix",
        "workspaceKey",
        "generation",
        "shadowWid",
        "edgeWid",
        "appWid",
        "cutId",
        "cutEpoch",
        "coreSchemaVersion",
        "coreSeq",
        "runtimeSchemaVersion",
        "runtimeSeq",
        "edgePublicPort",
        "workspaceCoreId",
        "emailHintSha256",
        "phoneHintSha256",
        "requestProofSha256",
        "frozenProofSha256",
        "sourceSnapshotDigest",
        "shadowBatchId",
        "shadowCommitReceipt",
        "importSealDigest",
        "assetManifestSha256",
        "leaseProofDigest",
        "acceptanceDigest",
        "approvalTokenSha256",
        "generatedAtMs",
    }
)


class RouteManifestError(ValueError):
    """Fail-closed routing manifest or collision error (never embeds secrets)."""


def sha256_hex(raw: bytes) -> str:
    return hashlib.sha256(raw).hexdigest()


def _parse_strict_json_object(raw_bytes: bytes) -> dict:
    def reject_duplicates(pairs):
        out = {}
        for k, v in pairs:
            if k in out:
                raise RouteManifestError("duplicate JSON key in route manifest")
            out[k] = v
        return out

    try:
        parsed = json.loads(
            raw_bytes.decode("utf-8"), object_pairs_hook=reject_duplicates
        )
    except RouteManifestError:
        raise
    except Exception as exc:
        raise RouteManifestError("malformed route manifest JSON") from exc
    if not isinstance(parsed, dict):
        raise RouteManifestError("route manifest root must be a JSON object")
    return parsed


def _parse_strict_uuid(value: str) -> str:
    if not isinstance(value, str) or len(value) != 36:
        raise RouteManifestError("invalid UUID field")
    try:
        parsed = uuid.UUID(value)
    except Exception as exc:
        raise RouteManifestError("invalid UUID field") from exc
    if parsed.int == 0 or str(parsed) != value:
        raise RouteManifestError("UUID must be non-nil lowercase hyphenated")
    return value


def _parse_safe_nonneg_int(token: str) -> int:
    if not SAFE_DEC_RE.fullmatch(token):
        raise RouteManifestError("invalid non-negative integer token")
    val = int(token)
    if val < 0 or val > MAX_SAFE_INT:
        raise RouteManifestError("integer token out of safe range")
    return val


def _parse_safe_pos_int(token: str) -> int:
    val = _parse_safe_nonneg_int(token)
    if val < 1:
        raise RouteManifestError("expected positive safe integer token")
    return val


def _check_safe_int(value, *, positive: bool = False) -> int:
    if isinstance(value, bool) or not isinstance(value, int):
        raise RouteManifestError("expected integer manifest field")
    lo = 1 if positive else 0
    if value < lo or value > MAX_SAFE_INT:
        raise RouteManifestError("manifest integer out of safe range")
    return value


def _check_hex64(value) -> str:
    if not isinstance(value, str) or not HEX64_RE.fullmatch(value):
        raise RouteManifestError("expected 64-char lowercase hex digest")
    return value


def _validate_email(value: str) -> str:
    if (
        not isinstance(value, str)
        or value != value.strip()
        or not (0 < len(value) <= 254)
        or not re.fullmatch(r"[A-Za-z0-9._+-]+@[A-Za-z0-9.-]+", value)
        or ".." in value
    ):
        raise RouteManifestError("invalid email hint format")
    local, domain = value.split("@", 1)
    if not local or local.startswith(".") or local.endswith("."):
        raise RouteManifestError("invalid email local part")
    labels = domain.split(".")
    if len(labels) < 2 or any(
        not lbl or lbl.startswith("-") or lbl.endswith("-") for lbl in labels
    ):
        raise RouteManifestError("invalid email domain")
    return value.lower()


def _validate_cn_phone(value: str) -> str:
    if not isinstance(value, str) or not CN_PHONE_RE.fullmatch(value):
        raise RouteManifestError("invalid +86 phone hint format")
    return value


def _require_private_dir(path: P) -> P:
    if os.name != "posix":
        raise RouteManifestError("trusted private directory requires POSIX host")
    if not path.is_absolute():
        raise RouteManifestError("route directory must be an absolute path")
    for ancestor in (path, *path.parents):
        if ancestor.is_symlink():
            raise RouteManifestError("symlink forbidden in route directory ancestry")
    st = os.lstat(path)
    if (
        not stat.S_ISDIR(st.st_mode)
        or st.st_uid != os.getuid()
        or stat.S_IMODE(st.st_mode) != 0o700
    ):
        raise RouteManifestError("route directory must be owner-only 0700")
    resolved = path.resolve()
    if resolved != path:
        raise RouteManifestError("route directory path must be canonical")
    return resolved


def _read_private_file(dir_path: P, filename: str, *, max_bytes: int, exact_bytes: int | None = None) -> bytes:
    if os.name != "posix":
        raise RouteManifestError("trusted private file read requires POSIX host")
    if not filename or "/" in filename or "\\" in filename or filename in (".", ".."):
        raise RouteManifestError("invalid private filename")
    full = dir_path / filename
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
    try:
        fd = os.open(str(full), flags)
    except OSError as exc:
        raise RouteManifestError("cannot open private route file") from exc
    try:
        st = os.fstat(fd)
        if (
            not stat.S_ISREG(st.st_mode)
            or st.st_uid != os.getuid()
            or stat.S_IMODE(st.st_mode) != 0o600
            or st.st_nlink != 1
            or st.st_size > max_bytes
        ):
            raise RouteManifestError("unsafe private route file metadata")
        if exact_bytes is not None and st.st_size != exact_bytes:
            raise RouteManifestError("unexpected private route key length")
        with os.fdopen(fd, "rb") as fh:
            fd = -1
            data = fh.read(max_bytes + 1)
    finally:
        if fd >= 0:
            os.close(fd)
    if len(data) != st.st_size or len(data) > max_bytes:
        raise RouteManifestError("private route file size changed during read")
    return data


def verify_signed_route_bytes(
    *,
    route_key: bytes,
    manifest_bytes: bytes,
    sig_bytes: bytes,
    expected_workspace_key: str,
) -> dict:
    """Verify 2-line ASCII+LF HMAC-SHA256 `.route.sig` and bound `.route.json`."""
    _check_hex64(expected_workspace_key)
    if not isinstance(route_key, (bytes, bytearray)) or len(route_key) != 32:
        raise RouteManifestError("route key must be 32 raw bytes")
    if not manifest_bytes or len(manifest_bytes) > MAX_MANIFEST_BYTES:
        raise RouteManifestError("invalid route manifest size")
    if (
        not sig_bytes
        or len(sig_bytes) > MAX_SIG_BYTES
        or b"\r" in sig_bytes
        or not sig_bytes.endswith(b"\n")
    ):
        raise RouteManifestError("invalid route signature framing")
    try:
        sig_text = sig_bytes.decode("ascii")
    except UnicodeDecodeError as exc:
        raise RouteManifestError("route signature must be ASCII") from exc
    lines = sig_text[:-1].split("\n")
    if len(lines) != 2:
        raise RouteManifestError("route signature must have exactly two lines")
    line1, mac_hex = lines
    if (
        not line1
        or line1.startswith(" ")
        or line1.endswith(" ")
        or "  " in line1
        or not HEX64_RE.fullmatch(mac_hex)
    ):
        raise RouteManifestError("malformed route signature payload")
    expected_mac = hmac.new(
        bytes(route_key), (line1 + "\n").encode("ascii"), hashlib.sha256
    ).hexdigest()
    if not hmac.compare_digest(expected_mac, mac_hex):
        raise RouteManifestError("route signature HMAC verification failed")

    parts = line1.split(" ")
    if len(parts) != 16 or parts[0] != ROUTE_SIG_TAG:
        raise RouteManifestError("unexpected route signature header")
    sig_wk = _check_hex64(parts[1])
    if sig_wk != expected_workspace_key:
        raise RouteManifestError("route signature workspaceKey mismatch")
    sig_gen = parts[2]
    if not HEX32_RE.fullmatch(sig_gen):
        raise RouteManifestError("invalid generation in route signature")
    sig_shadow = _parse_strict_uuid(parts[3])
    sig_edge = _parse_strict_uuid(parts[4])
    sig_app = _parse_strict_uuid(parts[5])
    sig_cut = _parse_strict_uuid(parts[6])
    sig_epoch = _parse_safe_pos_int(parts[7])
    sig_cs = _parse_safe_nonneg_int(parts[8])
    sig_cq = _parse_safe_nonneg_int(parts[9])
    sig_rs = _parse_safe_nonneg_int(parts[10])
    sig_rq = _parse_safe_nonneg_int(parts[11])
    sig_prefix = parts[12]
    sig_port = _parse_safe_pos_int(parts[13])
    sig_state = parts[14]
    sig_manifest_sha = _check_hex64(parts[15])

    actual_manifest_sha = sha256_hex(manifest_bytes)
    if not hmac.compare_digest(actual_manifest_sha, sig_manifest_sha):
        raise RouteManifestError("route manifest digest mismatch")

    doc = _parse_strict_json_object(manifest_bytes)
    if set(doc.keys()) != EXPECTED_MANIFEST_KEYS:
        raise RouteManifestError("unexpected keys in route manifest")
    if (
        doc["version"] != 1
        or isinstance(doc["version"], bool)
        or doc["kind"] != MANIFEST_KIND
        or doc["issuer"] != ISSUER
        or doc["publicOrigin"] != PUBLIC_ORIGIN
        or doc["routePrefix"] != ROUTE_PREFIX
    ):
        raise RouteManifestError("invalid route manifest header fields")
    state = doc["state"]
    if state not in ("staged", "active", "revoked"):
        raise RouteManifestError("invalid route manifest state")
    if not isinstance(doc["explicitSwitchConfirmed"], bool):
        raise RouteManifestError("invalid explicitSwitchConfirmed flag")
    if state == "active":
        if not doc["explicitSwitchConfirmed"]:
            raise RouteManifestError("active route requires explicitSwitchConfirmed")
        _check_hex64(doc["approvalTokenSha256"])
    elif state == "staged":
        if doc["explicitSwitchConfirmed"] or doc["approvalTokenSha256"] is not None:
            raise RouteManifestError("staged route cannot assert explicit switch")
    else:
        if doc["explicitSwitchConfirmed"]:
            raise RouteManifestError("revoked route cannot assert explicit switch")
        if doc["approvalTokenSha256"] is not None:
            _check_hex64(doc["approvalTokenSha256"])

    ids = (
        _parse_strict_uuid(doc["shadowWid"]),
        _parse_strict_uuid(doc["edgeWid"]),
        _parse_strict_uuid(doc["appWid"]),
        _parse_strict_uuid(doc["cutId"]),
    )
    if len(set(ids)) != 4:
        raise RouteManifestError("route manifest UUIDs must be pairwise distinct")

    port = _check_safe_int(doc["edgePublicPort"], positive=True)
    if not (MIGRATED_EDGE_PORT_MIN <= port <= MIGRATED_EDGE_PORT_MAX):
        raise RouteManifestError("migrated edgePublicPort outside dedicated range")

    ws_core_id = doc["workspaceCoreId"]
    if (
        not isinstance(ws_core_id, str)
        or not ws_core_id
        or len(ws_core_id) > 128
        or ws_core_id.strip() != ws_core_id
        or ws_core_id == "personal"
        or any(ord(c) < 32 for c in ws_core_id)
    ):
        raise RouteManifestError("invalid workspaceCoreId")

    email_sha = _check_hex64(doc["emailHintSha256"])
    phone_sha = doc["phoneHintSha256"]
    if phone_sha is not None:
        _check_hex64(phone_sha)
        if phone_sha == email_sha:
            raise RouteManifestError("phone hint digest collides with email hint")

    for digest_field in (
        "workspaceKey",
        "requestProofSha256",
        "frozenProofSha256",
        "sourceSnapshotDigest",
        "shadowBatchId",
        "shadowCommitReceipt",
        "importSealDigest",
        "assetManifestSha256",
        "leaseProofDigest",
        "acceptanceDigest",
    ):
        _check_hex64(doc[digest_field])
    if not isinstance(doc["generation"], str) or not HEX32_RE.fullmatch(doc["generation"]):
        raise RouteManifestError("invalid generation")

    cut_epoch = _check_safe_int(doc["cutEpoch"], positive=True)
    core_schema = _check_safe_int(doc["coreSchemaVersion"])
    core_seq = _check_safe_int(doc["coreSeq"])
    rt_schema = _check_safe_int(doc["runtimeSchemaVersion"])
    rt_seq = _check_safe_int(doc["runtimeSeq"])
    _check_safe_int(doc["generatedAtMs"], positive=True)

    if (
        doc["workspaceKey"] != sig_wk
        or doc["generation"] != sig_gen
        or doc["shadowWid"] != sig_shadow
        or doc["edgeWid"] != sig_edge
        or doc["appWid"] != sig_app
        or doc["cutId"] != sig_cut
        or cut_epoch != sig_epoch
        or core_schema != sig_cs
        or core_seq != sig_cq
        or rt_schema != sig_rs
        or rt_seq != sig_rq
        or doc["routePrefix"] != sig_prefix
        or port != sig_port
        or state != sig_state
    ):
        raise RouteManifestError("route signature does not match manifest fields")
    return doc


def load_verified_migrated_route(
    route_dir: P | str,
    workspace_key: str,
    *,
    require_active: bool = False,
) -> dict | None:
    """Load and verify a signed single-account manifest from trusted 0700 `route_dir`.

    Returns `None` when the manifest is `staged` or `revoked` (default-OFF) unless
    `require_active=True`. Fails closed on any permission, symlink, signature, or
    multi-account conflict.
    """
    _check_hex64(workspace_key)
    root = _require_private_dir(P(route_dir))
    for entry in root.iterdir():
        if entry.is_symlink():
            raise RouteManifestError("symlink forbidden inside route directory")
        name = entry.name
        if name.endswith(".route.json"):
            other_wk = name[: -len(".route.json")]
            _check_hex64(other_wk)
            if other_wk != workspace_key:
                other_key = _read_private_file(
                    root, f"{other_wk}.route-key", max_bytes=32, exact_bytes=32
                )
                other_json = _read_private_file(
                    root, f"{other_wk}.route.json", max_bytes=MAX_MANIFEST_BYTES
                )
                other_sig = _read_private_file(
                    root, f"{other_wk}.route.sig", max_bytes=MAX_SIG_BYTES
                )
                other_doc = verify_signed_route_bytes(
                    route_key=other_key,
                    manifest_bytes=other_json,
                    sig_bytes=other_sig,
                    expected_workspace_key=other_wk,
                )
                if other_doc["state"] != "revoked":
                    raise RouteManifestError(
                        "conflicting non-revoked migrated route present in directory"
                    )

    route_key = _read_private_file(
        root, f"{workspace_key}.route-key", max_bytes=32, exact_bytes=32
    )
    manifest_bytes = _read_private_file(
        root, f"{workspace_key}.route.json", max_bytes=MAX_MANIFEST_BYTES
    )
    sig_bytes = _read_private_file(
        root, f"{workspace_key}.route.sig", max_bytes=MAX_SIG_BYTES
    )
    doc = verify_signed_route_bytes(
        route_key=route_key,
        manifest_bytes=manifest_bytes,
        sig_bytes=sig_bytes,
        expected_workspace_key=workspace_key,
    )
    if doc["state"] != "active" or not doc["explicitSwitchConfirmed"]:
        if require_active:
            raise RouteManifestError("migrated route manifest is not active")
        return None
    return doc


def base_location(base_dir: P | str = P(".")) -> str:
    root = P(base_dir)
    raw = (root / "relay-base.conf").read_bytes()
    expected = (root / "relay-base.sha256").read_text("ascii").strip()
    if not hmac.compare_digest(sha256_hex(raw), expected):
        raise RouteManifestError("base relay configuration digest mismatch")
    text = raw.decode("utf-8").rstrip() + "\n"
    start = text.rindex("    location / {")
    assert text.endswith("    }\n}\n") and text.count("proxy_pass http://nexbot_mac;") == 1
    ordinary = text[start:-2]
    assert not re.search(r"return |rewrite |if \(", ordinary)
    return ordinary


def _hex_literal(text_ascii: str) -> str:
    return "".join(r"\x%02x" % b for b in text_ascii.encode("ascii"))


def _other_pair(forbid) -> str:
    ex = "|".join(forbid)
    return f"(?!{Q}(?:{ex}){Q}{S}:){JKEY}{S}:{S}{JVAL}"


def _flat_one(uri_pat: str, key: str, val_pat: str, upstream: str, forbid=()) -> str:
    op = _other_pair((key,) + tuple(forbid))
    pair = f"{Q}{key}{Q}{S}:{S}{val_pat}"
    return (
        f'    "~^{uri_pat}:{S}[{{]{S}(?:{op}{S},{S})*{pair}'
        f'(?:{S},{S}{op})*{S}[}}]{S}$" {upstream};\n'
    )


def _flat_two(uri_pat: str, k1: str, v1: str, k2: str, v2: str, upstream: str) -> str:
    op = _other_pair((k1, k2))
    p1 = f"{Q}{k1}{Q}{S}:{S}{v1}"
    p2 = f"{Q}{k2}{Q}{S}:{S}{v2}"
    mid = f"(?:{S},{S}{op})*"
    return (
        f'    "~^{uri_pat}:{S}[{{]{S}(?:{op}{S},{S})*{p1}{mid}{S},{S}{p2}{mid}{S}[}}]{S}$" {upstream};\n'
        f'    "~^{uri_pat}:{S}[{{]{S}(?:{op}{S},{S})*{p2}{mid}{S},{S}{p1}{mid}{S}[}}]{S}$" {upstream};\n'
    )


def _email_patterns(emails):
    pattern = ""
    for email in emails:
        literal = _hex_literal(email)
        if pattern and len(pattern) + 1 + len(literal) > EMAIL_PATTERN_BYTES:
            yield pattern
            pattern = ""
        pattern = pattern + "|" + literal if pattern else literal
    if pattern:
        yield pattern


def _email_rules(uri_pat: str, key: str, emails, upstream: str, *, password_only: bool = False) -> str:
    out = ""
    for alt in _email_patterns(emails):
        val = f"{Q}{S}(?i:{alt}){S}{Q}"
        if password_only:
            out += _flat_one(uri_pat, key, val, upstream, forbid=("method",))
            out += _flat_two(uri_pat, key, val, "method", PWD_METHOD, upstream)
        else:
            out += _flat_one(uri_pat, key, val, upstream)
    return out


def _phone_rule(phone: str, upstream: str) -> str:
    phone_pat = r"(?:(?:[+]|00)?86[ ()-]*)?" + r"[ ()-]*".join(phone[3:])
    return _flat_two(
        "/api/auth/start",
        "account",
        f"{Q}{S}{phone_pat}{S}{Q}",
        "method",
        f"{Q}sms{Q}",
        upstream,
    )


def _verify_migrated_hints(
    manifest: dict,
    *,
    migrated_email: str | None,
    migrated_phone: str | None,
    canary_email: str,
    canary_phone: str | None,
    signup_emails: list[str],
) -> tuple[str, str | None]:
    if manifest.get("state") != "active" or manifest.get("explicitSwitchConfirmed") is not True:
        raise RouteManifestError("migrated route manifest must be active and explicitly confirmed")
    if migrated_email is None:
        raise RouteManifestError("migrated_email hint is required when active manifest is enabled")
    norm_email = _validate_email(migrated_email)
    if not hmac.compare_digest(sha256_hex(norm_email.encode("ascii")), manifest["emailHintSha256"]):
        raise RouteManifestError("migrated_email does not match signed manifest emailHintSha256")
    if norm_email == canary_email or norm_email in signup_emails:
        raise RouteManifestError("migrated_email collides with existing canary or signup cohort")

    norm_phone = None
    expected_phone_sha = manifest["phoneHintSha256"]
    if expected_phone_sha is None:
        if migrated_phone is not None:
            raise RouteManifestError("migrated_phone supplied but not approved in signed manifest")
    else:
        if migrated_phone is None:
            raise RouteManifestError("manifest approves phoneHintSha256; matching migrated_phone required")
        norm_phone = _validate_cn_phone(migrated_phone)
        if not hmac.compare_digest(sha256_hex(norm_phone.encode("ascii")), expected_phone_sha):
            raise RouteManifestError("migrated_phone does not match signed manifest phoneHintSha256")
        if canary_phone is not None and norm_phone == canary_phone:
            raise RouteManifestError("migrated_phone collides with canary phone")
    return norm_email, norm_phone


def config(
    canary_email: str,
    *,
    canary_phone: str | None = None,
    signup_emails=(),
    migrated_manifest: dict | None = None,
    migrated_email: str | None = None,
    migrated_phone: str | None = None,
) -> str:
    """Generate Seoul relay nginx map definitions preserving nxc1, nxc2, Node,
    and optionally adding the verified single migrated formal account (nxf1).
    """
    primary_email = _validate_email(canary_email)
    norm_canary_phone = _validate_cn_phone(canary_phone) if canary_phone is not None else None
    if isinstance(signup_emails, (str, bytes)):
        raise RouteManifestError("signup_emails must be an iterable of email strings")
    signup_list = []
    seen = set()
    for raw in signup_emails:
        norm = _validate_email(raw)
        if norm == primary_email or norm in seen:
            raise RouteManifestError("duplicate or colliding signup email")
        seen.add(norm)
        signup_list.append(norm)
    if len(signup_list) > MAX_SIGNUP_SLOTS:
        raise RouteManifestError("signup slot count exceeds maximum")

    signup = bool(signup_list)
    migrated_active = False
    norm_migrated_email = None
    norm_migrated_phone = None
    if migrated_manifest is not None:
        if (
            migrated_manifest.get("state") == "active"
            and migrated_manifest.get("explicitSwitchConfirmed") is True
        ):
            norm_migrated_email, norm_migrated_phone = _verify_migrated_hints(
                migrated_manifest,
                migrated_email=migrated_email,
                migrated_phone=migrated_phone,
                canary_email=primary_email,
                canary_phone=norm_canary_phone,
                signup_emails=signup_list,
            )
            migrated_active = True

    canary_prefix = "(?:nxc1_|nxc2_[0-9]{4}_)" if signup else "nxc1_"
    canary_ticket = "(?:0|02[0-9]{4})" if signup else "0"
    canary_hook = "(?:8[0-9a-f]{3}|b[0-9]{3})" if signup else "8[0-9a-f]{3}"
    canary_claim = (
        "(?:NXC1-?[A-Z2-9-]{12,14}|NXC2-?[0-9]{4}-?[A-Z2-9-]{12,14})"
        if signup
        else "NXC1-?[A-Z2-9-]{12,14}"
    )
    canary_pair = (
        "(?:NXC1-?[A-Z2-9-]{8,9}|NXC2-?[0-9]{4}-?[A-Z2-9-]{8,9})"
        if signup
        else "NXC1-?[A-Z2-9-]{8,9}"
    )

    body_rules = _email_rules(
        "/api/auth/start", "account", [primary_email], "https://nexbot_canary", password_only=True
    )
    if norm_canary_phone is not None:
        body_rules += _phone_rule(norm_canary_phone, "https://nexbot_canary")
    if signup:
        body_rules += _email_rules(
            "/api/auth/(?:email/continue|register/code|register)",
            "email",
            signup_list,
            "https://nexbot_canary",
            password_only=False,
        )
        body_rules += _email_rules(
            "/api/auth/start", "account", signup_list, "https://nexbot_canary", password_only=True
        )
    canary_tok = f"{Q}{canary_prefix}[a-zA-Z0-9_-]{{43}}{Q}"
    body_rules += _flat_one("/api/auth/respond", "bindingToken", canary_tok, "https://nexbot_canary")
    body_rules += _flat_one("/api/auth/poll", "bindingToken", canary_tok, "https://nexbot_canary")
    body_rules += _flat_one("/api/session", "token", canary_tok, "https://nexbot_canary")
    body_rules += _flat_one(
        "/api/devices/claim", "code", f"{Q}{S}(?i:{canary_claim}){S}{Q}", "https://nexbot_canary"
    )
    body_rules += _flat_one(
        "/api/ext/v1/pair", "code", f"{Q}{S}(?i:{canary_pair}){S}{Q}", "https://nexbot_canary"
    )

    # Migrated formal account rules: password login start hint (plus optional approved SMS),
    # NEVER registration endpoints, and transaction-bound respond/poll/session/claim/pair.
    if migrated_active:
        body_rules += _email_rules(
            "/api/auth/start",
            "account",
            [norm_migrated_email],
            "https://nexbot_forward",
            password_only=True,
        )
        if norm_migrated_phone is not None:
            body_rules += _phone_rule(norm_migrated_phone, "https://nexbot_forward")
        mig_tok = f"{Q}{ROUTE_PREFIX}_[a-zA-Z0-9_-]{{43}}{Q}"
        body_rules += _flat_one(
            "/api/auth/respond", "bindingToken", mig_tok, "https://nexbot_forward"
        )
        body_rules += _flat_one(
            "/api/auth/poll", "bindingToken", mig_tok, "https://nexbot_forward"
        )
        body_rules += _flat_one("/api/session", "token", mig_tok, "https://nexbot_forward")
        body_rules += _flat_one(
            "/api/devices/claim",
            "code",
            f"{Q}{S}(?i:NXF1-?[A-Z2-9-]{{12,14}}){S}{Q}",
            "https://nexbot_forward",
        )
        body_rules += _flat_one(
            "/api/ext/v1/pair",
            "code",
            f"{Q}{S}(?i:NXF1-?[A-Z2-9-]{{8,9}}){S}{Q}",
            "https://nexbot_forward",
        )

    mig_session = f'    "~^{ROUTE_PREFIX}_[a-zA-Z0-9_-]{{43}}$" forward;\n' if migrated_active else ""
    mig_client = (
        f'    "~^Bearer (?:nbext_)?{ROUTE_PREFIX}_[a-zA-Z0-9_-]{{43}}$" forward;\n'
        if migrated_active
        else ""
    )
    mig_device_bearer = (
        f'    "~^Bearer {ROUTE_PREFIX}_[a-zA-Z0-9_-]{{43}}$" forward;\n'
        if migrated_active
        else ""
    )
    mig_signal = (
        f'    "~^nbsig_{ROUTE_PREFIX}_[a-zA-Z0-9_-]{{43}}$" forward;\n'
        if migrated_active
        else ""
    )
    mig_state = (
        f'    "~(?:^|&)state={ROUTE_PREFIX}_[a-zA-Z0-9_-]{{43}}(?:&|$)" forward;\n'
        if migrated_active
        else ""
    )
    mig_ticket = (
        '    "~(?:^|&)ticket=03[1-9][0-9]{12}[.][0-9a-f]{64}(?:&|$)" forward;\n'
        if migrated_active
        else ""
    )
    mig_uri = (
        f'    "~^/feishu/s/{ROUTE_PREFIX}_[a-zA-Z0-9_-]{{22}}$" forward;\n'
        f'    "~^/api/cli-agents/site/{ROUTE_PREFIX}_[a-zA-Z0-9_-]{{43}}/" forward;\n'
        '    "~^/hooks/github/[0-9a-f]{8}-[0-9a-f]{4}-c[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$" forward;\n'
        if migrated_active
        else ""
    )

    return f"""
map $cookie_nex $nxc_session {{
    default 0;
    "~^{canary_prefix}[a-zA-Z0-9_-]{{43}}$" canary;
{mig_session}}}
map $http_authorization $nxc_client {{
    default 0;
    "" $nxc_session;
    "~^Bearer (?:nbext_)?{canary_prefix}[a-zA-Z0-9_-]{{43}}$" canary;
{mig_client}}}
map $http_authorization $nxc_device_bearer {{
    default 0;
    "~^Bearer {canary_prefix}[a-zA-Z0-9_-]{{43}}$" canary;
{mig_device_bearer}}}
map $args $nxc_dcp_connect {{
    default 0;
    "" $nxc_device_bearer;
}}
map $http_x_nexbot_signal_key $nxc_signal {{
    default 0;
    "~^nbsig_{canary_prefix}[a-zA-Z0-9_-]{{43}}$" canary;
{mig_signal}}}
map $args $nxc_state {{
    default 0;
    "~(?:^|&)state(?:=|&|$).*&state(?:=|&|$)" 0;
    "~(?:^|&)state={canary_prefix}[a-zA-Z0-9_-]{{43}}(?:&|$)" canary;
{mig_state}}}
map $args $nxc_auth_callback {{
    default 0;
    "~(?:^|&)binding(?:=|&|$)" 0;
    "~(?:^|&)state(?:=|&|$).*&state(?:=|&|$)" 0;
    "~(?:^|&)state={canary_prefix}[a-zA-Z0-9_-]{{43}}(?:&|$)" canary;
{mig_state}}}
map $args $nxc_image_ticket {{
    default $nxc_client;
    "~(?:^|&)ticket(?:=|&|$).*&ticket(?:=|&|$)" 0;
    "~(?:^|&)ticket={canary_ticket}[1-9][0-9]{{12}}[.][0-9a-f]{{64}}(?:&|$)" canary;
{mig_ticket}    "~(?:^|&)ticket(?:=|&|$)" 0;
}}
map $uri $nxc_selected {{
    default 0;
    /api/auth/start 0;
    /api/auth/respond 0;
    /api/auth/poll 0;
    /api/auth/callback $nxc_auth_callback;
    /api/auth/email/continue 0;
    /api/auth/register 0;
    /api/auth/register/code 0;
    /api/client/identity 0;
    /api/client/login 0;
    /api/client/downloads 0;
    /api/client/update 0;
    /api/devices/hold-status $nxc_device_bearer;
    /api/ext/v1/signal $nxc_signal;
    /api/connectors/oauth/google/callback $nxc_state;
    /api/connectors/oauth/github/callback $nxc_state;
    /dcp/v1/connect $nxc_dcp_connect;
    ~^/api/client/installer/ 0;
    "~^/feishu/s/{canary_prefix}[a-zA-Z0-9_-]{{22}}$" canary;
    "~^/api/cli-agents/site/{canary_prefix}[a-zA-Z0-9_-]{{43}}/" canary;
{mig_uri}    ~^/api/cli-agents/site/ 0;
    "~*^/api/cli-agents/images/[0-9a-f]{{8}}-[0-9a-f]{{4}}-[0-9a-f]{{4}}-[0-9a-f]{{4}}-[0-9a-f]{{12}}$" $nxc_image_ticket;
    "~^/hooks/github/[0-9a-f]{{8}}-[0-9a-f]{{4}}-{canary_hook}-[89ab][0-9a-f]{{3}}-[0-9a-f]{{12}}$" canary;
    ~^/api/ $nxc_client;
}}
map "$uri:$request_body" $nxc_body_upstream {{
    default http://nexbot_mac;
{body_rules}}}
map $nxc_body_upstream $nxc_body_ssl_name {{
    default rust-canary.local;
    https://nexbot_forward rust-forward.local;
}}
"""


def _relay_block(
    ordinary: str,
    *,
    ssl_name: str,
    trust_pem: str,
    cert_pem: str,
    key_pem: str,
) -> str:
    block = ordinary[
        ordinary.index("        proxy_http_version") : ordinary.index("        # Fail over")
    ]
    block = block.replace(
        "proxy_ssl_name bot.nexorai.com.cn;", f"proxy_ssl_name {ssl_name};"
    ).replace("/etc/nginx/ssl/nexbot/origin-trust.pem", trust_pem)
    block += (
        "        proxy_ssl_protocols TLSv1.3;\n"
        f"        proxy_ssl_certificate {cert_pem};\n"
        f"        proxy_ssl_certificate_key {key_pem};\n"
        "        access_log off;\n"
        "        error_log /dev/null crit;\n"
        "        proxy_redirect off;\n"
        "        proxy_next_upstream off;\n"
    )
    return block


def locations(*, signup: bool = False, migrated_active: bool = False, base_dir: P | str = P(".")) -> str:
    """Generate nginx location blocks with strict `proxy_next_upstream off;`
    and separate mTLS upstreams for canary (`nexbot_canary`) and migrated
    formal account (`nexbot_forward`), keeping unselected users on Node.
    """
    ordinary = base_location(base_dir)
    body_re = (
        "auth/email/continue|auth/register/code|auth/register|auth/start|auth/respond|auth/poll|session|devices/claim|ext/v1/pair"
        if signup
        else "auth/start|auth/respond|auth/poll|session|devices/claim|ext/v1/pair"
    )
    canary_block = _relay_block(
        ordinary,
        ssl_name="rust-canary.local",
        trust_pem="/etc/nginx/nex-canary/mac.crt",
        cert_pem="/etc/nginx/nex-canary/seoul.crt",
        key_pem="/etc/nginx/nex-canary/seoul.key",
    )
    body_block = (
        _relay_block(
            ordinary,
            ssl_name="$nxc_body_ssl_name",
            trust_pem="/etc/nginx/nex-forward/body-trust.pem",
            cert_pem="/etc/nginx/nex-canary/seoul.crt",
            key_pem="/etc/nginx/nex-canary/seoul.key",
        )
        if migrated_active
        else canary_block
    )
    forward_loc = ""
    forward_dispatch = ""
    if migrated_active:
        forward_block = _relay_block(
            ordinary,
            ssl_name="rust-forward.local",
            trust_pem="/etc/nginx/nex-forward/mac.crt",
            cert_pem="/etc/nginx/nex-forward/seoul.crt",
            key_pem="/etc/nginx/nex-forward/seoul.key",
        )
        forward_loc = (
            "    location @nxf_account {\n"
            "        proxy_pass https://nexbot_forward;\n"
            + forward_block
            + "    }\n"
        )
        forward_dispatch = (
            "        error_page 419 = @nxf_account;\n"
            '        if ($nxc_selected = "forward") { return 419; }\n'
        )
    # Body-read mirror keeps client_max_body_size == client_body_buffer_size == 64k
    # so oversized auth bodies fail with 413 rather than spilling to Node.
    # When `migrated_active=True`, `/etc/nginx/nex-forward/body-trust.pem` pins
    # both `nex-canary/mac.crt` and `nex-forward/mac.crt`, while `$nxc_body_ssl_name`
    # selects the exact expected SNI/SAN per HTTPS upstream without touching
    # `/etc/nginx/nex-canary/*` or allowing cross-backend retry.
    return (
        "    location = /_nxc_read_body { internal; access_log off; return 204; }\n"
        f"    location ~ ^/api/({body_re})$ {{\n"
        "        client_max_body_size 64k;\n"
        "        client_body_buffer_size 64k;\n"
        "        mirror /_nxc_read_body;\n"
        "        mirror_request_body on;\n"
        "        proxy_pass $nxc_body_upstream;\n"
        + body_block
        + "    }\n"
        "    location @nxc_account {\n"
        "        proxy_pass https://nexbot_canary;\n"
        + canary_block
        + "    }\n"
        + forward_loc
        + ordinary.replace(
            "    location / {\n",
            "    location / {\n"
            "        error_page 418 = @nxc_account;\n"
            '        if ($nxc_selected = "canary") { return 418; }\n'
            + forward_dispatch,
        )
    )
