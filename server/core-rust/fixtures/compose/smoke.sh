#!/usr/bin/env bash
set -eu
cd "$(dirname "$0")/../.."
case "${CORE_RUST_TEST_DATABASE_URL:-}" in
  *test*) ;;
  *) echo 'An empty loopback PostgreSQL test database is required.' >&2; exit 1;;
esac
unset HTTPS_PROXY HTTP_PROXY ALL_PROXY
export CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_BUILD_JOBS=2
if [ "${1:-}" = "--compare" ]; then
    set -- --ignored compose::integration::compare::legacy_round_trip
else
    set -- compose::integration::real_listeners_and_signed_workspace_round_trip \
        compose::integration::active_sse_drains_on_shutdown compose::restart::
fi
cargo test --locked --all-features -p core-edge -p core-service --lib -- --nocapture --test-threads=2 "$@"
