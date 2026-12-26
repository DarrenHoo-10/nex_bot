#!/usr/bin/env python3
"""Generate and verify NexBotMac's bundle-anchored Executor/runtime-manifest.json.

Schema matches `server/personal-os/runtime-manifest.ts` and
`DaemonRuntimeManifestVerifier` in `apps/apple/NexBotMac/LocalDevice.swift`.
"""
from __future__ import annotations

import hashlib
import json
import os
import sys
import time

EXCLUDED_TOP_LEVEL = {"runtime-manifest.json", ".bundled", "VERSION"}
REQUIRED_FILES = (
    "node",
    "client-executor/client-node/desktop-daemon.js",
    "client-executor/client-node/node-schema.sql",
    "client-executor/mac-helper/mac-activity.node",
    "client-executor/mac-helper/nexbot-mac-helper",
)


def normalize_arch(raw_arch: str) -> str:
    return "x64" if raw_arch == "x86_64" else raw_arch


def sha256_file(path: str) -> tuple[str, int]:
    h = hashlib.sha256()
    size = 0
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            size += len(chunk)
            h.update(chunk)
    return h.hexdigest(), size


def compute_root_digest(files: dict[str, dict[str, object]]) -> str:
    sorted_entries = [[k, files[k]["sha256"], files[k]["size"]] for k in sorted(files)]
    canonical = json.dumps(sorted_entries, separators=(",", ":"), ensure_ascii=False).encode("utf-8")
    return hashlib.sha256(canonical).hexdigest()


def scan_executor_dir(root: str) -> dict[str, dict[str, object]]:
    files: dict[str, dict[str, object]] = {}
    for dirpath, dirnames, filenames in os.walk(root, followlinks=False):
        dirnames.sort()
        filenames.sort()
        for name in dirnames:
            full_dir = os.path.join(dirpath, name)
            rel_dir = os.path.relpath(full_dir, root).replace(os.sep, "/")
            if os.path.islink(full_dir):
                raise RuntimeError(f"Refusing symlinked directory in executor bundle: {rel_dir}")
        for name in filenames:
            full = os.path.join(dirpath, name)
            rel = os.path.relpath(full, root).replace(os.sep, "/")
            if rel in EXCLUDED_TOP_LEVEL:
                continue
            if os.path.islink(full):
                raise RuntimeError(f"Refusing symlink in executor bundle: {rel}")
            digest, size = sha256_file(full)
            files[rel] = {"sha256": digest, "size": size}
    return files


def cmd_generate(root: str, app_version: str, raw_arch: str) -> int:
    if not os.path.isdir(root) or os.path.islink(root):
        raise RuntimeError(f"Executor directory missing or symlinked: {root}")
    manifest_path = os.path.join(root, "runtime-manifest.json")
    if os.path.lexists(manifest_path):
        os.unlink(manifest_path)
    files = scan_executor_dir(root)
    missing_req = [req for req in REQUIRED_FILES if req not in files]
    if missing_req:
        raise RuntimeError(f"Executor bundle missing required files: {', '.join(missing_req)}")
    root_digest = compute_root_digest(files)
    manifest = {
        "version": 1,
        "appVersion": app_version,
        "platform": "darwin",
        "arch": normalize_arch(raw_arch),
        "generatedAt": int(time.time() * 1000),
        "files": files,
        "rootDigest": root_digest,
    }
    tmp_path = f"{manifest_path}.tmp.{os.getpid()}"
    with open(tmp_path, "w", encoding="utf-8") as out:
        json.dump(manifest, out, indent=2, sort_keys=True, ensure_ascii=False)
        out.write("\n")
    os.replace(tmp_path, manifest_path)
    print(f"Generated runtime-manifest.json ({len(files)} files, rootDigest={root_digest[:12]}...)")
    return 0


def cmd_verify(root: str) -> int:
    if not os.path.isdir(root) or os.path.islink(root):
        raise RuntimeError(f"Executor directory missing or symlinked: {root}")
    manifest_path = os.path.join(root, "runtime-manifest.json")
    if os.path.islink(manifest_path) or not os.path.isfile(manifest_path):
        raise RuntimeError(f"runtime-manifest.json missing or not a regular file: {manifest_path}")
    with open(manifest_path, "rb") as f:
        manifest = json.load(f)
    if not isinstance(manifest, dict) or manifest.get("version") != 1:
        raise RuntimeError("Unsupported runtime-manifest.json version")
    files = manifest.get("files")
    if not isinstance(files, dict) or not files:
        raise RuntimeError("runtime-manifest.json has empty or invalid files map")
    expected_root = manifest.get("rootDigest")
    computed_root = compute_root_digest(files)
    if expected_root != computed_root:
        raise RuntimeError(f"runtime-manifest.json rootDigest mismatch: manifest={expected_root} computed={computed_root}")
    missing_req = [req for req in REQUIRED_FILES if req not in files]
    if missing_req:
        raise RuntimeError(f"runtime-manifest.json missing required files: {', '.join(missing_req)}")

    actual_files = scan_executor_dir(root)
    errors: list[str] = []
    for rel, expected in sorted(files.items()):
        if not rel or rel.startswith("/") or ".." in rel.split("/") or "\x00" in rel:
            errors.append(f"illegal path in manifest: {rel}")
            continue
        actual = actual_files.get(rel)
        if actual is None:
            errors.append(f"missing on disk: {rel}")
            continue
        if actual["sha256"] != expected.get("sha256") or actual["size"] != expected.get("size"):
            errors.append(
                f"mismatch {rel}: disk size={actual['size']} sha256={str(actual['sha256'])[:12]} "
                f"vs manifest size={expected.get('size')} sha256={str(expected.get('sha256'))[:12]}"
            )
    extra = sorted(set(actual_files) - set(files))
    for rel in extra:
        errors.append(f"untracked file on disk: {rel}")
    if errors:
        detail = "\n  ".join(errors[:20])
        more = f"\n  ... and {len(errors) - 20} more" if len(errors) > 20 else ""
        raise RuntimeError(f"runtime-manifest.json verification failed ({len(errors)} issue(s)):\n  {detail}{more}")
    print(f"Verified runtime-manifest.json ({len(files)} files, rootDigest={computed_root[:12]}...)")
    return 0


def main(argv: list[str]) -> int:
    if len(argv) < 3:
        sys.stderr.write(
            "usage:\n"
            "  runtime-manifest.py generate <executor-dir> <app-version> <arch>\n"
            "  runtime-manifest.py verify <executor-dir>\n"
        )
        return 2
    action = argv[1]
    if action == "generate" and len(argv) == 5:
        return cmd_generate(argv[2], argv[3], argv[4])
    if action == "verify" and len(argv) == 3:
        return cmd_verify(argv[2])
    sys.stderr.write(f"invalid arguments: {' '.join(argv[1:])}\n")
    return 2


if __name__ == "__main__":
    try:
        raise SystemExit(main(sys.argv))
    except Exception as exc:
        sys.stderr.write(f"error: {exc}\n")
        raise SystemExit(1)
