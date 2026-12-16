#!/bin/bash
# 编译、打包并安装 NexComputer.app 到 ~/Applications，并在 ~/.local/bin 建立命令软链。
# 仅安装二进制与 App，不会修改 Claude Code、Codex 或其他 agent 的配置文件。
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
TMP_DIR=$(mktemp -d "${TMPDIR:-/tmp}/nex-computer-install.XXXXXX")
trap 'rm -rf "$TMP_DIR"' EXIT

"$ROOT/scripts/bundle.sh" --release "$TMP_DIR"

NEW_BIN="$TMP_DIR/NexComputer.app/Contents/MacOS/nex-computer"
SOCK="$HOME/Library/Caches/nex-computer/nex-computer.sock"

if [ -S "$SOCK" ]; then
  PING_JSON=$("$NEW_BIN" ping --no-launch 2>/dev/null || true)
  OLD_PID=$(printf '%s' "$PING_JSON" | python3 -c 'import json, sys
try:
    d = json.load(sys.stdin)
    p = d.get("pid")
    if isinstance(p, int) and p > 0:
        print(p)
except Exception:
    pass' 2>/dev/null || true)

  if [ -n "$OLD_PID" ]; then
    PROC_CMD=$(ps -p "$OLD_PID" -o command= 2>/dev/null || true)
    if printf '%s' "$PROC_CMD" | grep -q 'NexComputer\.app/Contents/MacOS/nex-computer'; then
      echo "正在停止旧的 NexComputer 守护进程 (pid=$OLD_PID)..."
      kill "$OLD_PID" 2>/dev/null || true
      for _ in $(seq 1 30); do
        kill -0 "$OLD_PID" 2>/dev/null || break
        sleep 0.1
      done
    else
      echo "提示：默认 socket 对应进程 pid=$OLD_PID 不属于 NexComputer.app，跳过停止。" >&2
    fi
  fi
fi

INSTALL_APP="$HOME/Applications/NexComputer.app"
mkdir -p "$HOME/Applications"
rm -rf "$INSTALL_APP"
mv "$TMP_DIR/NexComputer.app" "$INSTALL_APP"

BIN_DIR="$HOME/.local/bin"
mkdir -p "$BIN_DIR"
ln -sfn "$INSTALL_APP/Contents/MacOS/nex-computer" "$BIN_DIR/nex-computer"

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
