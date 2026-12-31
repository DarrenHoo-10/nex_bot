#!/usr/bin/env bash
# Canonical Unified Rust Core release builder (Mac Air).
# Always builds core-edge and core-service with --features local-compose
# (Plain mode, NEVER account-canary), stages binaries plus the full pi-runner
# and PDF worker runtime dependencies, and smoke-verifies every staged artifact.
set -euo pipefail

usage() {
  cat <<'EOF' >&2
Usage: build-unified-release.sh <release-dir> [--commit <sha>]

Builds core-edge (--features local-compose), core-service (--features local-compose),
and core-admin from server/core-rust, stages them into <release-dir>, and verifies:
  1. Neither core-edge nor core-service has account-canary compiled in.
  2. Staged pi-runner/index.ts resolves all server/personal-os, shared, and node_modules imports.
  3. Staged pi-runner/pdf.mjs resolves pdfjs-dist (does not return pdf_worker_unavailable).
EOF
  exit 2
}

[ $# -ge 1 ] || usage
REL="$1"
shift

SHA=""
while [ $# -gt 0 ]; do
  case "$1" in
    --commit)
      [ $# -ge 2 ] || usage
      SHA="$2"
      shift 2
      ;;
    *)
      usage
      ;;
  esac
done

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
RUST_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
REPO_ROOT="$(cd "$RUST_ROOT/../.." && pwd)"

if [ -z "$SHA" ]; then
  SHA="$(git -C "$REPO_ROOT" rev-parse HEAD)"
fi

export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"
NODE_BIN="${CORE_PI_NODE:-$(command -v node)}"

if [ ! -d "$REPO_ROOT/node_modules" ]; then
  echo "ERROR: missing $REPO_ROOT/node_modules (run corepack pnpm install --frozen-lockfile --prefer-offline first)" >&2
  exit 1
fi

cd "$RUST_ROOT"
# Unified Edge and Multi-Workspace Service MUST run in Plain mode (--features local-compose,
# without account-canary) so tickets, tokens, pairing codes, and APNs are never canary-prefixed.
cargo build --release -p core-edge --features local-compose
cargo build --release -p core-service --features local-compose
cargo build --release -p core-admin

# Fail closed if either binary accidentally has account-canary enabled or lacks local-compose.
check_plain_binary() {
  local bin="$1"
  local env_var="$2"
  local out rc
  set +e
  out="$(env -i PATH="$PATH" "$env_var=/nonexistent/plain-guard-check.json" "$bin" 2>&1)"
  rc=$?
  set -e
  if [ "$rc" -eq 0 ]; then
    echo "ERROR: $bin unexpectedly exited 0 with nonexistent $env_var" >&2
    exit 1
  fi
  if printf '%s' "$out" | grep -q 'requires Plain mode'; then
    echo "ERROR: $bin was compiled with account-canary enabled: $out" >&2
    exit 1
  fi
  if printf '%s' "$out" | grep -q 'controller admission is not configured'; then
    echo "ERROR: $bin is missing local-compose feature: $out" >&2
    exit 1
  fi
}

check_plain_binary "$RUST_ROOT/target/release/core-edge" CORE_EDGE_UNIFIED_CONFIG
check_plain_binary "$RUST_ROOT/target/release/core-service" CORE_SERVICE_MULTI_CONFIG

copy_tree() {
  local src="$1"
  local dst="$2"
  if cp -cRp "$src" "$dst" 2>/dev/null; then
    return 0
  fi
  cp -Rp "$src" "$dst"
}

rm -rf "$REL"
mkdir -p "$REL/bin" "$REL/src/server/core-rust"
chmod 700 "$REL" "$REL/bin"
cp "$RUST_ROOT/target/release/core-edge" "$REL/bin/core-edge"
cp "$RUST_ROOT/target/release/core-service" "$REL/bin/core-service"
cp "$RUST_ROOT/target/release/core-admin" "$REL/bin/core-admin"
chmod 700 "$REL/bin/core-edge" "$REL/bin/core-service" "$REL/bin/core-admin"

# Stage Rust ops/migrations/pi-runner and all Node ESM runtime dependencies needed by pi-runner & pdf.mjs.
cp "$REPO_ROOT/package.json" "$REL/src/package.json"
copy_tree "$RUST_ROOT/ops" "$REL/src/server/core-rust/ops"
copy_tree "$RUST_ROOT/pi-runner" "$REL/src/server/core-rust/pi-runner"
copy_tree "$RUST_ROOT/migrations" "$REL/src/server/core-rust/migrations"
copy_tree "$REPO_ROOT/server/personal-os" "$REL/src/server/personal-os"
if [ -d "$REPO_ROOT/server/model-catalog" ]; then
  copy_tree "$REPO_ROOT/server/model-catalog" "$REL/src/server/model-catalog"
fi
copy_tree "$REPO_ROOT/shared" "$REL/src/shared"
copy_tree "$REPO_ROOT/node_modules" "$REL/src/node_modules"

printf '%s\n' "$SHA" > "$REL/SOURCE_COMMIT"
chmod 600 "$REL/SOURCE_COMMIT"

# Smoke-check staged pi-runner and pdf.mjs inside the staged release directory.
"$NODE_BIN" "$REL/src/server/core-rust/pi-runner/index.ts" </dev/null >/dev/null
PDF_OUT="$(printf 'not-a-pdf' | "$NODE_BIN" "$REL/src/server/core-rust/pi-runner/pdf.mjs")"
if ! printf '%s' "$PDF_OUT" | grep -q '"code":"pdf_invalid"'; then
  echo "ERROR: staged pdf.mjs smoke check failed: $PDF_OUT" >&2
  exit 1
fi

ls -lh "$REL/bin"
echo "UNIFIED_RUST_BUILD_OK=$REL"
