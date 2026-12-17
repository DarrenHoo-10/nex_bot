#!/bin/bash
# 编译、打包并安装 NexComputer.app 到 ~/Applications，并在 ~/.local/bin 建立命令软链。
# 仅安装二进制与 App，不会修改 Claude Code、Codex 或其他 agent 的配置文件。
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
TMP_DIR=$(mktemp -d "${TMPDIR:-/tmp}/nex-computer-install.XXXXXX")
STAGE_DIR=""
INSTALL_APP=""
BACKUP_APP=""
TMP_LINK=""
HAS_BACKUP=0
APP_INSTALLED_NEW=0
KEEP_STAGE_DIR=0
INSTALL_COMPLETE=0

rollback_app() {
  local had_backup="$HAS_BACKUP"
  local installed_new="$APP_INSTALLED_NEW"
  local failed_new=""
  if [ -n "$STAGE_DIR" ]; then
    failed_new="$STAGE_DIR/NexComputer.app.failed"
  fi

  if [ "$installed_new" -eq 1 ]; then
    if [ -e "$INSTALL_APP" ] || [ -L "$INSTALL_APP" ]; then
      if [ -n "$failed_new" ] && [ -d "$STAGE_DIR" ]; then
        if ! mv "$INSTALL_APP" "$failed_new" 2>/dev/null; then
          if [ "$had_backup" -eq 1 ]; then
            KEEP_STAGE_DIR=1
            echo "错误：回滚失败，无法移走新安装的 ${INSTALL_APP}；旧版本备份已保留在：${BACKUP_APP}" >&2
          else
            echo "错误：回滚失败，无法清理新安装的 ${INSTALL_APP}。" >&2
          fi
          return 1
        fi
      else
        if ! rm -rf "$INSTALL_APP" 2>/dev/null; then
          if [ "$had_backup" -eq 1 ]; then
            KEEP_STAGE_DIR=1
            echo "错误：回滚失败，无法清理新安装的 ${INSTALL_APP}；旧版本备份已保留在：${BACKUP_APP}" >&2
          else
            echo "错误：回滚失败，无法清理新安装的 ${INSTALL_APP}。" >&2
          fi
          return 1
        fi
      fi
    fi
    APP_INSTALLED_NEW=0
  fi

  if [ "$had_backup" -eq 1 ]; then
    if [ ! -e "$BACKUP_APP" ] && [ ! -L "$BACKUP_APP" ]; then
      KEEP_STAGE_DIR=1
      echo "错误：回滚失败，未找到旧版本备份：${BACKUP_APP}" >&2
      return 1
    fi
    if [ -e "$INSTALL_APP" ] || [ -L "$INSTALL_APP" ]; then
      KEEP_STAGE_DIR=1
      echo "错误：回滚失败，目标路径 ${INSTALL_APP} 已被占用；旧版本备份已保留在：${BACKUP_APP}" >&2
      return 1
    fi
    if ! mv "$BACKUP_APP" "$INSTALL_APP" 2>/dev/null; then
      KEEP_STAGE_DIR=1
      echo "错误：回滚失败，无法恢复旧版本到 ${INSTALL_APP}；旧版本备份已保留在：${BACKUP_APP}" >&2
      return 1
    fi
    HAS_BACKUP=0
  fi

  return 0
}

install_cli_link() {
  local bin_dir="$1"
  local cli_link="$2"
  local cli_target="$3"

  if ! mkdir -p "$bin_dir"; then
    echo "错误：无法创建 CLI 目录 ${bin_dir}。" >&2
    return 1
  fi

  # 真实目录不可被软链替换，中止并保留原内容。
  if [ -d "$cli_link" ] && [ ! -L "$cli_link" ]; then
    echo "错误：CLI 入口路径 ${cli_link} 是一个目录，已保留原内容并中止安装。请手动移走或删除该目录后重试。" >&2
    return 1
  fi

  TMP_LINK="$bin_dir/.nex-computer.link.$$"
  if ! ln -sfn "$cli_target" "$TMP_LINK"; then
    echo "错误：无法创建临时 CLI 软链 ${TMP_LINK}。" >&2
    TMP_LINK=""
    return 1
  fi

  # macOS 的 mv -h 在目标是指向目录的软链时直接替换软链本身，不会钻入目标目录。
  if ! mv -h -f "$TMP_LINK" "$cli_link"; then
    echo "错误：替换 CLI 入口 ${cli_link} 失败。" >&2
    rm -f "$TMP_LINK" 2>/dev/null || true
    TMP_LINK=""
    return 1
  fi
  TMP_LINK=""

  local actual_target
  actual_target=$(readlink "$cli_link" 2>/dev/null || true)
  if [ ! -L "$cli_link" ] || [ "$actual_target" != "$cli_target" ] || [ ! -f "$cli_link" ] || [ ! -x "$cli_link" ]; then
    echo "错误：CLI 入口校验失败，${cli_link} 不是指向预期可执行文件 ${cli_target} 的有效软链。" >&2
    return 1
  fi
  return 0
}

cleanup() {
  if [ "$INSTALL_COMPLETE" -eq 0 ] && [ "$KEEP_STAGE_DIR" -eq 0 ]; then
    if [ "$HAS_BACKUP" -eq 1 ] || [ "$APP_INSTALLED_NEW" -eq 1 ]; then
      rollback_app || true
    fi
  fi
  if [ -n "$TMP_LINK" ] && { [ -e "$TMP_LINK" ] || [ -L "$TMP_LINK" ]; }; then
    rm -f "$TMP_LINK" 2>/dev/null || true
  fi
  if [ -n "$TMP_DIR" ] && [ -d "$TMP_DIR" ]; then
    rm -rf "$TMP_DIR" 2>/dev/null || true
  fi
  if [ -n "$STAGE_DIR" ] && [ -d "$STAGE_DIR" ]; then
    if [ "$KEEP_STAGE_DIR" -eq 0 ] && { [ -z "$BACKUP_APP" ] || { [ ! -e "$BACKUP_APP" ] && [ ! -L "$BACKUP_APP" ]; }; }; then
      rm -rf "$STAGE_DIR" 2>/dev/null || true
    fi
  fi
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
  if ! mv "$INSTALL_APP" "$BACKUP_APP"; then
    echo "错误：备份原有安装 ${INSTALL_APP} 失败，已保留原有安装。" >&2
    exit 1
  fi
  HAS_BACKUP=1
  if [ -e "$INSTALL_APP" ] || [ -L "$INSTALL_APP" ]; then
    echo "错误：目标路径 ${INSTALL_APP} 在备份后仍被占用，中止替换。" >&2
    if rollback_app; then
      echo "已回滚保留原有安装。" >&2
    fi
    exit 1
  fi
  if ! mv -h "$STAGED_APP" "$INSTALL_APP"; then
    echo "错误：替换 ${INSTALL_APP} 失败。" >&2
    if rollback_app; then
      echo "已回滚保留原有安装。" >&2
    fi
    exit 1
  fi
  APP_INSTALLED_NEW=1
else
  if ! mv -h "$STAGED_APP" "$INSTALL_APP"; then
    echo "错误：安装 ${INSTALL_APP} 失败。" >&2
    exit 1
  fi
  APP_INSTALLED_NEW=1
fi

BIN_DIR="$HOME/.local/bin"
CLI_LINK="$BIN_DIR/nex-computer"
if ! install_cli_link "$BIN_DIR" "$CLI_LINK" "$INSTALL_APP/Contents/MacOS/nex-computer"; then
  had_backup_before_rollback="$HAS_BACKUP"
  if rollback_app; then
    if [ "$had_backup_before_rollback" -eq 1 ]; then
      echo "错误：CLI 入口安装失败，已回滚恢复原有应用安装。" >&2
    else
      echo "错误：CLI 入口安装失败，已清理新安装的应用。" >&2
    fi
  fi
  exit 1
fi

# 应用与 CLI 入口均安装并校验成功后，才删除旧版本备份与暂存目录。
INSTALL_COMPLETE=1
HAS_BACKUP=0
BACKUP_APP=""
rm -rf "$STAGE_DIR"
STAGE_DIR=""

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
