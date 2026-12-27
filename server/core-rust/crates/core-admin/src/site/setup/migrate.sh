#!/bin/sh
# Executed only as _nex_pg, over that user's local peer mapping.
set -eu
umask 077
base=/Users/Shared/nexbot-local
export CORE_RUST_MIGRATION_DATABASE_URL="postgresql://nex_bootstrap@localhost:55432/nex_core?host=$base/run/pg"
exec "$base/current/bin/core-admin" migrate "$base/current/migrations"
