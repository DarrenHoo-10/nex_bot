// The install script Core serves at /api/client/linux/install.sh. It downloads the
// Linux node (`nexbot-node`) through Core, verifies it against the release
// manifest, installs it for one ordinary user, pairs it once with a code from
// the 设备 page and keeps it running as a systemd service. Running it again
// without a code updates an installed node in place.
export const LINUX_INSTALL_PATH = "/api/client/linux/install.sh";

const shellQuote = (value: string) => `'${value.replace(/'/g, `'\\''`)}'`;

/** The one line the 设备 page shows: run it on the Linux machine as the user the node should run as, or as root. */
export function linuxInstallCommand(origin: string, code: string) {
  return `curl -fsSL ${shellQuote(new URL(origin).origin + LINUX_INSTALL_PATH)} | sh -s -- --code ${code}`;
}

/** Shared by the system and the user unit. KillMode=process: Agent terminals live in herdr-core and must outlive a
 * restart or an update of the node; exit status 3 means "not paired", which a restart cannot fix. */
const unitBody = `Wants=network-online.target
After=network-online.target

[Service]
EnvironmentFile=-$CONF/env
ExecStart="$BIN/nexbot-node" run
Restart=always
RestartSec=5
RestartPreventExitStatus=3
KillMode=process`;

export function linuxInstallScript(origin: string) {
  const core = new URL(origin).origin;
  return `#!/bin/sh
# NexBot Linux node installer, served by ${core}
#   curl -fsSL ${shellQuote(core + LINUX_INSTALL_PATH)} | sh -s -- --code XXXX-XXXX-XXXX
# --code CODE   one-time pairing code (first install only; the AI adds it via device.linux_command or nex linux command)
# --user NAME   account the node runs as when this runs as root (default: the sudo user, else nexbot)
# --name NAME   device name shown in NexBot (default: the host name)
# --proxy URL   HTTP(S) proxy for the node and the coding agents it starts
# Run it again without --code to update.
set -eu
CORE=${shellQuote(core)}
CODE='' TARGET_USER='' NAME='' PROXY=''
say() { printf 'nexbot-node: %s\\n' "$*"; }
fail() { printf 'nexbot-node: %s\\n' "$*" >&2; exit 1; }
while [ $# -gt 0 ]; do
  [ $# -ge 2 ] || fail "$1 缺少取值"
  case "$1" in
    --code) CODE=$2 ;;
    --user) TARGET_USER=$2 ;;
    --name) NAME=$2 ;;
    --proxy) PROXY=$2 ;;
    *) fail "未知参数：$1" ;;
  esac
  shift 2
done

[ "$(uname -s)" = Linux ] || fail "只支持 Linux"
case "$(uname -m)" in
  x86_64|amd64) ARCH=x64 ;;
  aarch64|arm64) ARCH=arm64 ;;
  *) fail "不支持的 CPU 架构：$(uname -m)" ;;
esac
for tool in curl tar gzip sha256sum; do
  command -v "$tool" >/dev/null 2>&1 || fail "缺少 $tool，请先安装"
done
case "$CODE" in *[!A-Za-z0-9-]*) fail "配对码格式不对" ;; esac
case "$PROXY" in
  '') ;;
  *[!A-Za-z0-9:/._@%+-]*) fail "代理地址格式不对" ;;
  http://*|https://*|socks5://*|socks5h://*) ;;
  *) fail "代理地址须以 http://、https:// 或 socks5:// 开头" ;;
esac

# The node never runs as root. As root, install it for an ordinary account.
if [ "$(id -u)" = 0 ]; then
  MODE=system
  if [ -z "$TARGET_USER" ] && [ -n "\${SUDO_USER:-}" ] && [ "\${SUDO_USER:-}" != root ]; then TARGET_USER=$SUDO_USER; fi
  [ -n "$TARGET_USER" ] || TARGET_USER=nexbot
  [ "$TARGET_USER" != root ] || fail "节点不能以 root 运行，请用 --user 指定一个普通用户"
  case "$TARGET_USER" in -*|*[!A-Za-z0-9._-]*) fail "用户名无效：$TARGET_USER" ;; esac
  if ! id "$TARGET_USER" >/dev/null 2>&1; then
    command -v useradd >/dev/null 2>&1 || fail "缺少 useradd，无法创建用户 $TARGET_USER"
    useradd -m -s /bin/bash "$TARGET_USER" || fail "创建用户 $TARGET_USER 失败"
    say "已创建用户 $TARGET_USER"
  fi
else
  MODE=user
  [ -z "$TARGET_USER" ] || [ "$TARGET_USER" = "$(id -un)" ] || fail "只有 root 能为其他用户安装"
  TARGET_USER=$(id -un)
fi
TARGET_GROUP=$(id -gn "$TARGET_USER")
TARGET_HOME=$(getent passwd "$TARGET_USER" 2>/dev/null | cut -d: -f6)
[ -n "$TARGET_HOME" ] || TARGET_HOME=$(awk -F: -v u="$TARGET_USER" '$1 == u { print $6 }' /etc/passwd)
[ -n "$TARGET_HOME" ] && [ -d "$TARGET_HOME" ] || fail "找不到用户 $TARGET_USER 的主目录"

as_target() {
  if [ "$MODE" = user ]; then "$@"; return; fi
  if command -v runuser >/dev/null 2>&1; then
    runuser -u "$TARGET_USER" -- env HOME="$TARGET_HOME" USER="$TARGET_USER" LOGNAME="$TARGET_USER" "$@"
  elif command -v sudo >/dev/null 2>&1; then
    sudo -u "$TARGET_USER" -H -- "$@"
  else
    fail "缺少 runuser 或 sudo，无法切换到用户 $TARGET_USER"
  fi
}
write_as_target() { as_target sh -c 'umask 077; cat > "$1"' sh "$1"; }

BASE=$TARGET_HOME/.local/share/nexbot-node
BIN=$TARGET_HOME/.local/bin
CONF=$TARGET_HOME/.config/nexbot-node
as_target mkdir -p "$BASE/versions" "$BIN" "$CONF"

INFO=$(curl -fsS --retry 2 "$CORE/api/client/update?platform=linux-$ARCH&version=0.0.0") || fail "无法连接 Core：$CORE"
INFO=$(printf '%s' "$INFO" | tr -d '\\n')
field() { printf '%s' "$INFO" | sed -n "s/.*\\"$1\\":\\"\\([^\\"]*\\)\\".*/\\1/p"; }
case "$INFO" in *'"available":true'*) ;; *) fail "Core 还没有发布 Linux ($ARCH) 版节点" ;; esac
VERSION=$(field version) FILE=$(field file) SHA=$(field sha256) URL=$(field url)
printf '%s' "$VERSION" | grep -Eq '^[0-9]+\\.[0-9]+\\.[0-9]+$' || fail "Core 返回的版本号无效"
printf '%s' "$SHA" | grep -Eq '^[0-9a-f]{64}$' || fail "Core 返回的校验值无效"
printf '%s' "$FILE" | grep -Eq '^[A-Za-z0-9._-]+$' || fail "Core 返回的文件名无效"
case "$URL" in "$CORE"/api/client/installer/linux-*) ;; *) fail "Core 返回的下载地址无效" ;; esac

if [ -x "$BASE/versions/$VERSION/node/bin/node" ] && [ "$(readlink "$BASE/current" 2>/dev/null || true)" = "versions/$VERSION" ]; then
  say "已是最新版本 $VERSION"
else
  TMP=$(mktemp -d)
  trap 'rm -rf "$TMP"' EXIT
  say "正在下载 $FILE"
  curl -fL --retry 3 -o "$TMP/$FILE" "$URL" || fail "下载失败"
  printf '%s  %s\\n' "$SHA" "$TMP/$FILE" | sha256sum -c - >/dev/null 2>&1 || fail "安装包校验失败"
  STAGE=$BASE/versions/.incoming-$$
  rm -rf "$STAGE"
  mkdir -p "$STAGE"
  tar -xzf "$TMP/$FILE" -C "$STAGE" --no-same-owner || fail "解压失败"
  for exe in node/bin/node herdr-core/herdr-core tokendance-collector/tokendance-collector; do
    [ ! -f "$STAGE/$exe" ] || chmod 755 "$STAGE/$exe"
  done
  [ -x "$STAGE/node/bin/node" ] && [ -f "$STAGE/client-node/nexbot-node.js" ] || fail "安装包内容不完整"
  [ "$MODE" = user ] || chown -R "$TARGET_USER:$TARGET_GROUP" "$STAGE"
  rm -rf "$BASE/versions/$VERSION"
  mv "$STAGE" "$BASE/versions/$VERSION"
  as_target ln -sfn "versions/$VERSION" "$BASE/current"
  # Terminals an older version started may still use its files, so the two previous versions stay.
  ( cd "$BASE/versions" && ls -1t | grep -Fvx "$VERSION" | sed -n '3,$p' | while read -r old; do rm -rf "./$old"; done )
  say "已安装 $VERSION"
fi

as_target sh -c 'umask 022; cat > "$1.tmp" && chmod 755 "$1.tmp" && mv "$1.tmp" "$1"' sh "$BIN/nexbot-node" <<'NEXEOF'
#!/bin/sh
base=$(dirname "$0")/../share/nexbot-node/current
exec "$base/node/bin/node" "$base/client-node/nexbot-node.js" "$@"
NEXEOF

if [ -n "$PROXY" ]; then
  write_as_target "$CONF/env" <<NEXEOF
HTTPS_PROXY=$PROXY
HTTP_PROXY=$PROXY
https_proxy=$PROXY
http_proxy=$PROXY
NO_PROXY=localhost,127.0.0.1,::1
no_proxy=localhost,127.0.0.1,::1
NEXEOF
fi

if as_target "$BIN/nexbot-node" status --quiet; then
  [ -z "$CODE" ] || say "这台机器已配对，忽略配对码"
elif [ -n "$CODE" ]; then
  if [ -n "$NAME" ]; then as_target "$BIN/nexbot-node" pair --core "$CORE" --code "$CODE" --name "$NAME"
  else as_target "$BIN/nexbot-node" pair --core "$CORE" --code "$CODE"; fi
else
  fail "这台机器还没有配对：请在 NexBot 或 NexAgent 里让 AI 把它接入"
fi

if [ -d /run/systemd/system ] && command -v systemctl >/dev/null 2>&1; then
  if [ "$MODE" = system ]; then
    UNIT=nexbot-node-$TARGET_USER.service
    cat > "/etc/systemd/system/$UNIT" <<NEXEOF
[Unit]
Description=NexBot Linux node ($TARGET_USER)
${unitBody}
User=$TARGET_USER
WorkingDirectory=$TARGET_HOME

[Install]
WantedBy=multi-user.target
NEXEOF
    systemctl daemon-reload
    systemctl enable "$UNIT" >/dev/null 2>&1 || true
    systemctl restart "$UNIT" || fail "服务启动失败，查看日志：journalctl -u $UNIT"
    SCOPE=system
  else
    UNIT=nexbot-node.service
    mkdir -p "$TARGET_HOME/.config/systemd/user"
    cat > "$TARGET_HOME/.config/systemd/user/$UNIT" <<NEXEOF
[Unit]
Description=NexBot Linux node
${unitBody}

[Install]
WantedBy=default.target
NEXEOF
    loginctl enable-linger "$TARGET_USER" >/dev/null 2>&1 || true
    systemctl --user daemon-reload && systemctl --user enable "$UNIT" >/dev/null 2>&1 && systemctl --user restart "$UNIT" \\
      || fail "无法启动用户服务，可改用 root 安装（在命令的 sh 前加 sudo）"
    case "$(loginctl show-user "$TARGET_USER" -p Linger 2>/dev/null || true)" in
      Linger=yes) ;;
      *) say "注意：退出登录后节点会停止。请执行：sudo loginctl enable-linger $TARGET_USER" ;;
    esac
    SCOPE=user
  fi
  printf '{"scope":"%s","unit":"%s"}\\n' "$SCOPE" "$UNIT" | write_as_target "$BASE/service.json"
  sleep 3
  as_target "$BIN/nexbot-node" status || true
else
  printf '{"scope":"none"}\\n' | write_as_target "$BASE/service.json"
  say "没有检测到 systemd，请让这条命令常驻运行：$BIN/nexbot-node run"
fi
say "常用命令：$BIN/nexbot-node status | logout"
`;
}
