#!/bin/bash
# 编译、打包并安装 NexComputer.app 到 ~/Applications，并在 ~/.local/bin 建立命令软链。
# 仅安装二进制与 App，不会修改 Claude Code、Codex 或其他 agent 的配置文件。
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
TMP_DIR=$(mktemp -d "${TMPDIR:-/tmp}/nex-computer-install.XXXXXX")
STAGE_DIR=""
INSTALL_APP=""
BACKUP_APP=""
cleanup() {
  if [ -n "$BACKUP_APP" ] && [ -e "$BACKUP_APP" ] && [ -n "$INSTALL_APP" ] && [ ! -e "$INSTALL_APP" ] && [ ! -L "$INSTALL_APP" ]; then
    mv "$BACKUP_APP" "$INSTALL_APP" 2>/dev/null || true
  fi
  [ -n "$TMP_DIR" ] && rm -rf "$TMP_DIR"
  [ -n "$STAGE_DIR" ] && rm -rf "$STAGE_DIR"
}
trap cleanup EXIT

probe_socket() {
  python3 - "$1" <<'PY'
import errno, os, socket, stat, sys

path = sys.argv[1]
try:
    st = os.lstat(path)
except FileNotFoundError:
    print("absent")
    sys.exit(0)
except OSError as e:
    print(f"error:{errno.errorcode.get(e.errno, e.errno)}")
    sys.exit(0)

if not stat.S_ISSOCK(st.st_mode):
    print("not_socket")
    sys.exit(0)

s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.settimeout(1.0)
try:
    s.connect(path)
    print("alive")
except OSError as e:
    if e.errno in (errno.ECONNREFUSED, errno.ENOENT):
        print("stale")
    else:
        print(f"error:{errno.errorcode.get(e.errno, e.errno)}")
finally:
    s.close()
PY
}

stop_old_daemon_and_verify() {
  local new_bin="$1"
  local sock="$2"
  local sock_state
  sock_state=$(probe_socket "$sock")

  case "$sock_state" in
    absent|stale)
      return 0
      ;;
    not_socket)
      echo "错误：默认 socket 路径不是 Unix socket（${sock}），无法确认状态，已保留现有安装。" >&2
      return 1
      ;;
    alive)
      ;;
    *)
      echo "错误：无法探测默认 socket 状态（${sock}，${sock_state}），已保留现有安装，请检查权限或手动停止旧守护进程后重试。" >&2
      return 1
      ;;
  esac

  local ping_json old_pid proc_cmd
  ping_json=$("$new_bin" ping --socket "$sock" --no-launch 2>/dev/null || true)
  old_pid=$(printf '%s' "$ping_json" | python3 -c 'import json, sys
try:
    d = json.load(sys.stdin)
    p = d.get("pid")
    if isinstance(p, int) and p > 0:
        print(p)
except Exception:
    pass' 2>/dev/null || true)

  if [ -z "$old_pid" ]; then
    sock_state=$(probe_socket "$sock")
    if [ "$sock_state" = "absent" ] || [ "$sock_state" = "stale" ]; then
      return 0
    fi
    echo "错误：默认 socket（${sock}）仍有服务监听（${sock_state}），但 ping 未返回有效 PID，无法确认旧守护进程已退出。已保留现有安装，请手动停止旧守护进程后重试。" >&2
    return 1
  fi

  proc_cmd=$(ps -p "$old_pid" -o command= 2>/dev/null || true)
  if [ -n "$proc_cmd" ]; then
    if ! printf '%s' "$proc_cmd" | grep -q 'NexComputer\.app/Contents/MacOS/nex-computer'; then
      echo "错误：默认 socket 对应进程 pid=${old_pid} 不属于 NexComputer.app（${proc_cmd}），拒绝自动停止。已保留现有安装，请手动停止该进程后重试。" >&2
      return 1
    fi
    echo "正在停止旧的 NexComputer 守护进程 (pid=${old_pid})..."
    if ! kill -TERM "$old_pid" 2>/dev/null; then
      if kill -0 "$old_pid" 2>/dev/null; then
        echo "错误：无法向旧守护进程 pid=${old_pid} 发送停止信号。已保留现有安装，请手动停止后重试。" >&2
        return 1
      fi
    fi
    for _ in $(seq 1 50); do
      kill -0 "$old_pid" 2>/dev/null || break
      sleep 0.1
    done
    if kill -0 "$old_pid" 2>/dev/null; then
      echo "错误：旧的 NexComputer 守护进程 (pid=${old_pid}) 在 5 秒内未退出。已保留现有安装，请等待在途任务结束或手动停止后重试。" >&2
      return 1
    fi
  elif kill -0 "$old_pid" 2>/dev/null; then
    echo "错误：无法读取进程 pid=${old_pid} 的命令信息，无法安全停止。已保留现有安装，请手动停止后重试。" >&2
    return 1
  fi

  # 二次确认默认 socket 不再由旧实例提供服务
  local post_state="alive"
  for _ in $(seq 1 20); do
    post_state=$(probe_socket "$sock")
    if [ "$post_state" = "absent" ] || [ "$post_state" = "stale" ]; then
      return 0
    fi
    sleep 0.1
  done

  echo "错误：旧守护进程 (pid=${old_pid}) 已退出，但默认 socket（${sock}）仍处于 ${post_state} 状态，无法确认旧实例已停止服务。已保留现有安装，请检查后重试。" >&2
  return 1
}

"$ROOT/scripts/bundle.sh" --release "$TMP_DIR"

NEW_BIN="$TMP_DIR/NexComputer.app/Contents/MacOS/nex-computer"
SOCK="$HOME/Library/Caches/nex-computer/nex-computer.sock"

stop_old_daemon_and_verify "$NEW_BIN" "$SOCK"

INSTALL_DIR="$HOME/Applications"
INSTALL_APP="$INSTALL_DIR/NexComputer.app"
mkdir -p "$INSTALL_DIR"

# 先暂存到目标同目录（同文件系统），再通过 rename 替换并支持失败回滚，避免中途失败破坏现有安装。
STAGE_DIR=$(mktemp -d "$INSTALL_DIR/.NexComputer.install.XXXXXX")
STAGED_APP="$STAGE_DIR/NexComputer.app"
BACKUP_APP="$STAGE_DIR/NexComputer.app.prev"

ditto "$TMP_DIR/NexComputer.app" "$STAGED_APP"

if [ -e "$INSTALL_APP" ] || [ -L "$INSTALL_APP" ]; then
  mv "$INSTALL_APP" "$BACKUP_APP"
  if ! mv "$STAGED_APP" "$INSTALL_APP"; then
    mv "$BACKUP_APP" "$INSTALL_APP" 2>/dev/null || true
    echo "错误：替换 $INSTALL_APP 失败，已回滚保留原有安装。" >&2
    exit 1
  fi
else
  mv "$STAGED_APP" "$INSTALL_APP"
fi

BACKUP_APP=""
rm -rf "$STAGE_DIR"
STAGE_DIR=""

BIN_DIR="$HOME/.local/bin"
mkdir -p "$BIN_DIR"
TMP_LINK="$BIN_DIR/.nex-computer.link.$$"
ln -sfn "$INSTALL_APP/Contents/MacOS/nex-computer" "$TMP_LINK"
mv -f "$TMP_LINK" "$BIN_DIR/nex-computer"

echo ""
echo "安装完成："
echo "  App: $INSTALL_APP"
echo "  CLI: $BIN_DIR/nex-computer"

case ":${PATH:-}:" in
  *":$BIN_DIR:"*) ;;
  *)
    echo ""
    echo "提示：$BIN_DIR 不在当前 PATH 中，请将其加入 shell 配置（例如 export PATH=\"\$HOME/.local/bin:\$PATH\"）。"
    ;;
esac

cat <<EOF

下一步（按需手动执行，本脚本不会修改任何 agent 配置）：

1. 检查状态与授权：
   $BIN_DIR/nex-computer doctor
   # 如需弹出系统授权提示：
   $BIN_DIR/nex-computer call check_permissions '{"prompt":true}'

2. 在 Claude Code 中注册 MCP：
   claude mcp add nex-computer -- ~/.local/bin/nex-computer mcp

3. 在 Codex 中注册 MCP（将以下片段加入 ~/.codex/config.toml）：
   [mcp_servers.nex-computer]
   command = "$BIN_DIR/nex-computer"
   args = ["mcp"]

4. 安装 Skill（按你使用的 agent 任选目录复制或软链）：
   # Claude Code
   mkdir -p ~/.claude/skills/mac-computer
   cp "$ROOT/skill/SKILL.md" ~/.claude/skills/mac-computer/SKILL.md

   # Codex / 通用 Agent Skills
   mkdir -p ~/.agents/skills/mac-computer
   cp "$ROOT/skill/SKILL.md" ~/.agents/skills/mac-computer/SKILL.md
EOF
