#!/bin/bash
# Development loop on the test Mac (default ssh host `macmini-remote`). Everything for one developer lives in
# ~/work/nexcomputer-dev/<tag>/ on that Mac, so several people can build and test side by side.
#
#   scripts/dev-macmini.sh <tag> sync                 copy this package (no .build) to the Mac
#   scripts/dev-macmini.sh <tag> build                sync + swift build + bundle NexComputer.app and the fixture app
#   scripts/dev-macmini.sh <tag> test [filter]        sync + swift test (offline unit tests)
#   scripts/dev-macmini.sh <tag> restart              (re)start this tag's daemon on its own socket
#   scripts/dev-macmini.sh <tag> call <tool> [json]   call a tool on this tag's daemon (json defaults to {})
#   scripts/dev-macmini.sh <tag> calljson <tool> [json]   same, prints the raw wire result
#   scripts/dev-macmini.sh <tag> fixture              (re)start this tag's fixture app; prints its pid
#   scripts/dev-macmini.sh <tag> state                print the fixture's state file
#   scripts/dev-macmini.sh <tag> wake                 wake the display (the screen must not be locked for AX)
#   scripts/dev-macmini.sh <tag> logs                 tail the daemon's stderr
#   scripts/dev-macmini.sh <tag> stop                 stop this tag's daemon and fixture
#   scripts/dev-macmini.sh <tag> fetch <remote> <local>   copy a file back (e.g. an image path printed by call)
#
# The daemon is launched through LaunchServices (`open`), so macOS attributes Accessibility and Screen Recording
# to NexComputer.app (bundle id cn.nexorai.nexbot.computer, signed with the stable "NexComputer Dev Signing"
# identity from a dedicated keychain). A grant given once covers every tag's copy.
set -euo pipefail
HOST=${NEXCOMP_HOST:-macmini-remote}
tag=${1:?tag}
cmd=${2:?command}
shift 2
[[ "$tag" =~ ^[a-z0-9-]+$ ]] || { echo "tag must be [a-z0-9-]+" >&2; exit 2; }
here=$(cd "$(dirname "$0")/.." && pwd)
R="work/nexcomputer-dev/$tag"

remote() { ssh -o BatchMode=yes "$HOST" "bash -s" -- "$@"; }

sync_src() {
  ssh -o BatchMode=yes "$HOST" "mkdir -p $R/src"
  rsync -a --delete --exclude .build --exclude .swiftpm "$here/" "$HOST:$R/src/"
}

case "$cmd" in
  sync) sync_src ;;
  build)
    sync_src
    remote "$R" <<'EOF'
set -euo pipefail
R="$HOME/$1"; cd "$R/src"
swift build -c debug 2>&1 | grep -v -E '^\[|^Failed frontend command|^/Applications/Xcode|^    (cd |builtin-)' | cut -c1-400 | tail -n 80; [ "${PIPESTATUS[0]}" = 0 ] || { echo BUILD FAILED; exit 1; }
BIN=$(swift build -c debug --show-bin-path)
APP="$R/NexComputer.app"; FIX="$R/NexComputerFixture.app"
mkdir -p "$APP/Contents/MacOS" "$FIX/Contents/MacOS"
cp "$BIN/nex-computer" "$APP/Contents/MacOS/nex-computer"
cp Resources/Info.plist "$APP/Contents/Info.plist"
cp "$BIN/NexComputerFixture" "$FIX/Contents/MacOS/NexComputerFixture"
cp Resources/Fixture-Info.plist "$FIX/Contents/Info.plist"
KC="$HOME/Library/Keychains/nexcomputer-dev.keychain-db"
security unlock-keychain -p "$(cat "$HOME/.config/nexcomputer-dev/keychain-pass")" "$KC"
codesign --force --keychain "$KC" -s "NexComputer Dev Signing" --identifier cn.nexorai.nexbot.computer "$APP" 2>&1 | grep -v 'replacing existing signature' || true
codesign --force -s - "$FIX" 2>&1 | grep -v 'replacing existing signature' || true
echo "built $APP"
EOF
    ;;
  test)
    sync_src
    filter=${1:-}
    remote "$R" "$filter" <<'EOF'
set -euo pipefail
cd "$HOME/$1/src"
if [ -n "${2:-}" ]; then swift test --filter "$2" 2>&1 | grep -v -E "^Failed frontend command|^/Applications/Xcode" | cut -c1-400 | tail -n 60; else swift test 2>&1 | grep -v -E "^Failed frontend command|^/Applications/Xcode" | cut -c1-400 | tail -n 60; fi
EOF
    ;;
  restart)
    remote "$R" "$tag" <<'EOF'
set -euo pipefail
R="$HOME/$1"; SOCK="$HOME/Library/Caches/nex-computer/dev-$2.sock"
if [ -f "$R/daemon.pid" ]; then
  pid=$(cat "$R/daemon.pid")
  if ps -p "$pid" -o command= 2>/dev/null | grep -q "$R/NexComputer.app"; then kill "$pid"; sleep 0.5; fi
  rm -f "$R/daemon.pid"
fi
rm -f "$SOCK"
open -n -g --stderr "$R/daemon.log" --stdout "$R/daemon.log" "$R/NexComputer.app" --args serve --socket "$SOCK" --pid-file "$R/daemon.pid"
for i in $(seq 1 50); do [ -S "$SOCK" ] && break; sleep 0.1; done
[ -S "$SOCK" ] || { echo "daemon did not start; see $R/daemon.log"; tail -n 20 "$R/daemon.log"; exit 1; }
echo "daemon pid $(cat "$R/daemon.pid") on $SOCK"
EOF
    ;;
  call|calljson)
    tool=${1:?tool}; json=${2:-'{}'}
    flag=""; [ "$cmd" = calljson ] && flag="--json"
    printf '%s' "$json" | ssh -o BatchMode=yes "$HOST" "$R/NexComputer.app/Contents/MacOS/nex-computer call --socket \$HOME/Library/Caches/nex-computer/dev-$tag.sock $flag $tool -"
    ;;
  fixture)
    remote "$R" <<'EOF'
set -euo pipefail
R="$HOME/$1"; ST="$R/fixture-state.json"
if [ -f "$ST" ]; then
  pid=$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1])).get("pid",""))' "$ST" 2>/dev/null || true)
  if [ -n "$pid" ] && ps -p "$pid" -o command= 2>/dev/null | grep -q "$R/NexComputerFixture.app"; then kill "$pid"; sleep 0.5; fi
  rm -f "$ST"
fi
open -n -g "$R/NexComputerFixture.app" --args --state-file "$ST"
for i in $(seq 1 50); do [ -s "$ST" ] && break; sleep 0.1; done
python3 -c 'import json,sys;d=json.load(open(sys.argv[1]));print("fixture pid", d["pid"], "window_number", d.get("window_number"))' "$ST"
EOF
    ;;
  state) ssh -o BatchMode=yes "$HOST" "cat $R/fixture-state.json"; echo ;;
  wake) ssh -o BatchMode=yes "$HOST" "caffeinate -u -t 2" ;;
  logs) ssh -o BatchMode=yes "$HOST" "tail -n ${1:-60} $R/daemon.log" ;;
  stop)
    remote "$R" <<'EOF'
R="$HOME/$1"
for f in daemon.pid; do
  [ -f "$R/$f" ] || continue
  pid=$(cat "$R/$f"); ps -p "$pid" -o command= 2>/dev/null | grep -q "$R/" && kill "$pid"
  rm -f "$R/$f"
done
ST="$R/fixture-state.json"
if [ -f "$ST" ]; then
  pid=$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1])).get("pid",""))' "$ST" 2>/dev/null || true)
  [ -n "$pid" ] && ps -p "$pid" -o command= 2>/dev/null | grep -q "$R/" && kill "$pid"
fi
echo stopped
EOF
    ;;
  fetch) scp -q "$HOST:${1:?remote path}" "${2:?local path}" ;;
  *) echo "unknown command $cmd" >&2; exit 2 ;;
esac
