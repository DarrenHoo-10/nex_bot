#!/bin/bash
# 打包 NexComputer.app（基于 SwiftPM 编译并组装/签名 App Bundle）。
# 用法：scripts/bundle.sh [--release|--debug] <输出目录>
# 环境变量：
#   NEXCOMP_SIGN_IDENTITY  指定 codesign 签名身份（推荐，避免重编译后重新授权）
#   NEXCOMP_KEYCHAIN       可选，指定签名身份所在钥匙串路径
set -euo pipefail

usage() {
  echo "用法: $0 [--release|--debug] <输出目录>" >&2
  exit 2
}

CONFIG="release"
OUT_DIR=""

while [ "$#" -gt 0 ]; do
  case "$1" in
    --release) CONFIG="release"; shift ;;
    --debug) CONFIG="debug"; shift ;;
    -h|--help) usage ;;
    -*)
      echo "未知选项: $1" >&2
      usage
      ;;
    *)
      if [ -n "$OUT_DIR" ]; then
        echo "多余参数: $1" >&2
        usage
      fi
      OUT_DIR="$1"
      shift
      ;;
  esac
done

[ -n "$OUT_DIR" ] || usage

mkdir -p "$OUT_DIR"
OUT_DIR=$(cd "$OUT_DIR" && pwd)

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

swift build -c "$CONFIG" --product nex-computer
BIN_DIR=$(swift build -c "$CONFIG" --show-bin-path)

APP="$OUT_DIR/NexComputer.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS"

cp "$ROOT/Resources/Info.plist" "$APP/Contents/Info.plist"
cp "$BIN_DIR/nex-computer" "$APP/Contents/MacOS/nex-computer"
chmod 755 "$APP/Contents/MacOS/nex-computer"

if [ -n "${NEXCOMP_SIGN_IDENTITY:-}" ]; then
  SIGN_ARGS=(--force --identifier cn.nexorai.nexbot.computer -s "$NEXCOMP_SIGN_IDENTITY")
  if [ -n "${NEXCOMP_KEYCHAIN:-}" ]; then
    SIGN_ARGS+=(--keychain "$NEXCOMP_KEYCHAIN")
  fi
  codesign "${SIGN_ARGS[@]}" "$APP"
else
  codesign --force --identifier cn.nexorai.nexbot.computer -s - "$APP"
  echo "警告：ad-hoc 签名每次重编译都要重新授权（设置 NEXCOMP_SIGN_IDENTITY 可使用固定签名证书）。" >&2
fi

echo "已打包: $APP"
