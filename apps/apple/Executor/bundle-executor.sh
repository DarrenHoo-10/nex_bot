#!/bin/sh
# NexBotMac build phase: copies apps/apple/build/Executor (made by `node scripts/build-mac-executor.mjs`) into
# NexBot.app/Contents/Resources/Executor and signs every nested Mach-O file. The app's own signature is applied
# afterwards by Xcode and seals these files. Without the staged directory the app still builds; the executor is then
# reported as unavailable at run time.
set -eu
BUNDLE_ID="${PRODUCT_BUNDLE_IDENTIFIER:-cn.nexorai.nexbot.mac}"
LAUNCH_AGENT_DIR="$TARGET_BUILD_DIR/$CONTENTS_FOLDER_PATH/Library/LaunchAgents"
LAUNCH_AGENT_PLIST="$LAUNCH_AGENT_DIR/${BUNDLE_ID}.daemon.plist"
mkdir -p "$LAUNCH_AGENT_DIR"
rm -f "$LAUNCH_AGENT_DIR"/*.daemon.plist
cat > "$LAUNCH_AGENT_PLIST" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>${BUNDLE_ID}.daemon</string>
	<key>AssociatedBundleIdentifiers</key>
	<array>
		<string>${BUNDLE_ID}</string>
	</array>
	<key>BundleProgram</key>
	<string>Contents/MacOS/NexBot</string>
	<key>ProgramArguments</key>
	<array>
		<string>Contents/MacOS/NexBot</string>
		<string>--daemon-agent</string>
		<string>--auto-relaunch</string>
	</array>
	<key>LimitLoadToSessionType</key>
	<array>
		<string>Aqua</string>
	</array>
	<key>ProcessType</key>
	<string>Background</string>
	<key>RunAtLoad</key>
	<true/>
	<key>KeepAlive</key>
	<false/>
</dict>
</plist>
EOF

SOURCE="$SRCROOT/build/Executor"
DEST="$TARGET_BUILD_DIR/$CONTENTS_FOLDER_PATH/Resources/Executor"
rm -rf "$DEST"
if [ ! -d "$SOURCE" ]; then
  echo "warning: $SOURCE is missing; run 'node scripts/build-mac-executor.mjs'. Building without the device executor."
  mkdir -p "$DEST" && date +%s > "$DEST/.bundled"
  exit 0
fi
mkdir -p "$(dirname "$DEST")"
ditto "$SOURCE" "$DEST"
IDENTITY="${EXPANDED_CODE_SIGN_IDENTITY:-${CODE_SIGN_IDENTITY:--}}"
[ -n "$IDENTITY" ] || IDENTITY="-"
STAMP="--timestamp=none"
[ "$CONFIGURATION" = "Release" ] && [ "$IDENTITY" != "-" ] && STAMP="--timestamp"
ENTITLEMENTS="$SRCROOT/Executor/node.entitlements"
find "$DEST" -type f ! -name '*.mjs' ! -name '*.js' ! -name '*.json' ! -name '*.txt' ! -name '*.sql' | while IFS= read -r file; do
  case "$file" in
    # Native helpers (computer-native, herdr-core, tokendance-collector, mac-helper) use plain hardened runtime without Node's JIT entitlements.
    "$DEST/client-executor/computer-native/"*|"$DEST/client-executor/herdr-core/"*|"$DEST/client-executor/tokendance-collector/"*|"$DEST/client-executor/mac-helper/"*)
      case "$(file -b "$file")" in
        *Mach-O*) codesign --force --sign "$IDENTITY" --options runtime $STAMP "$file" ;;
      esac
      continue ;;
  esac
  case "$(file -b "$file")" in
    *Mach-O*executable*) codesign --force --sign "$IDENTITY" --options runtime $STAMP --entitlements "$ENTITLEMENTS" "$file" ;;
    *Mach-O*) codesign --force --sign "$IDENTITY" --options runtime $STAMP "$file" ;;
  esac
done
# Regenerate bundle-anchored runtime-manifest.json AFTER Mach-O codesign and BEFORE Xcode seals the .app signature (S2.27 / R11).
# Matches the unified schema of `server/personal-os/runtime-manifest.ts`. Fail closed if manifest cannot be regenerated!
rm -f "$DEST/runtime-manifest.json"
if [ -x /usr/bin/python3 ]; then
  /usr/bin/python3 - "$DEST" "${MARKETING_VERSION:-0.0.0}" "${CURRENT_ARCH:-$(uname -m)}" <<'PY'
import hashlib, json, os, sys, time
root, app_version, arch = sys.argv[1], sys.argv[2], sys.argv[3]
if arch == "x86_64":
    arch = "x64"
files = {}
for dirpath, dirnames, filenames in os.walk(root, followlinks=False):
    dirnames.sort()
    filenames.sort()
    for name in filenames:
        full = os.path.join(dirpath, name)
        rel = os.path.relpath(full, root).replace(os.sep, "/")
        if rel in ("runtime-manifest.json", ".bundled", "VERSION"):
            continue
        if os.path.islink(full):
            raise RuntimeError(f"Refusing symlink in executor bundle: {rel}")
        h = hashlib.sha256()
        size = 0
        with open(full, "rb") as f:
            for chunk in iter(lambda: f.read(65536), b""):
                size += len(chunk)
                h.update(chunk)
        files[rel] = {"sha256": h.hexdigest(), "size": size}
sorted_entries = [[k, files[k]["sha256"], files[k]["size"]] for k in sorted(files)]
root_digest = hashlib.sha256(json.dumps(sorted_entries, separators=(",", ":")).encode("utf-8")).hexdigest()
manifest = {
    "version": 1,
    "appVersion": app_version,
    "platform": "darwin",
    "arch": arch,
    "generatedAt": int(time.time() * 1000),
    "files": files,
    "rootDigest": root_digest,
}
with open(os.path.join(root, "runtime-manifest.json"), "w", encoding="utf-8") as out:
    json.dump(manifest, out, indent=2, sort_keys=True)
    out.write("\n")
PY
elif [ -x "$DEST/node" ]; then
  "$DEST/node" -e '
const fs = require("node:fs");
const path = require("node:path");
const crypto = require("node:crypto");
const [root, appVersion, rawArch] = process.argv.slice(1);
const arch = rawArch === "x86_64" ? "x64" : rawArch;
const files = {};
function walk(dir, relBase) {
  for (const name of fs.readdirSync(dir).sort()) {
    const abs = path.join(dir, name);
    const rel = relBase ? `${relBase}/${name}` : name;
    if (rel === "runtime-manifest.json" || rel === ".bundled" || rel === "VERSION") continue;
    const st = fs.lstatSync(abs);
    if (st.isSymbolicLink()) throw new Error(`Refusing symlink in executor bundle: ${rel}`);
    if (st.isDirectory()) walk(abs, rel);
    else if (st.isFile()) {
      const bytes = fs.readFileSync(abs);
      files[rel] = { sha256: crypto.createHash("sha256").update(bytes).digest("hex"), size: bytes.byteLength };
    }
  }
}
walk(root, "");
const sorted = Object.keys(files).sort().map((k) => [k, files[k].sha256, files[k].size]);
const rootDigest = crypto.createHash("sha256").update(JSON.stringify(sorted), "utf8").digest("hex");
fs.writeFileSync(
  path.join(root, "runtime-manifest.json"),
  JSON.stringify({ version: 1, appVersion, platform: "darwin", arch, generatedAt: Date.now(), files, rootDigest }, null, 2) + "\n",
);
' "$DEST" "${MARKETING_VERSION:-0.0.0}" "${CURRENT_ARCH:-$(uname -m)}"
else
  echo "error: neither /usr/bin/python3 nor bundled node is available to regenerate post-codesign runtime-manifest.json" >&2
  exit 1
fi
if [ ! -f "$DEST/runtime-manifest.json" ]; then
  echo "error: post-codesign runtime-manifest.json was not generated" >&2
  exit 1
fi
date +%s > "$DEST/.bundled"
echo "Bundled device executor into $DEST"
