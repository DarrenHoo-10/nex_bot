# NexAgent 全引擎思考动效、实时命令流光、NexBot 蓝精灵与真 CLI 分支 · 0.9.89 四端发布记录

本次全量发布源自已推送到 `main` 的 `455c8d9a3f67d146d46a574608ea3cb03bcf4809`（其中 Core/Web、Windows 与 Android 由同源 `f2bd442a24779dff8394127cf3f5d5a9d6e2bea3` 构建，`455c8d9a` 仅补充 `apps/apple/Shared/AgentSessionDetail.swift` 2 行 Swift 编译透传，不影响其他三端字节产物）。主要变更包含：NexAgent 暖石极简皮肤、长按语音实时居中编辑、时间线管理员门控、四引擎专属思考动效（Claude 12 射线余烬呼吸、Codex 经典 ChatGPT 60° 步进、Antigravity Gemini 四色星钻 90° 步进并修复 React 19 SVG 裁剪蓝方块、NexAgent 绿精灵眨眼）与样式 1 实时命令柔光扫字、NexBot 蓝精灵思考动效，以及回复底部行内图文操作栏（`复制` / `分支`）与真 CLI 会话原生 Fork。[预发布](https://github.com/DarrenHoo-10/nex_bot/releases/tag/nexbot-v0.9.89-preview.1) · [官网下载](https://bot.nexorai.com.cn/#platforms)

| 平台 | 版本 | 安装包 | 字节数 | SHA-256 |
| --- | --- | --- | ---: | --- |
| Windows x64 | 0.9.89 | `NexBot-0.9.89-x64-Client-Setup.exe` | 154,183,014 | `66040156…06658` |
| Android | 0.2.88（288） | `nexbot-0.2.88-debug.apk` | 44,442,882 | `36a5f9cb…5dabc` |
| Mac | 0.2.82（85） | `NexBot-0.2.82-mac-arm64.dmg` | 129,105,840 | `8ee491e4…6a550` |
| iPhone | 0.2.82（85） | `NexBot-0.2.82-ios-unsigned.ipa` | 44,337,472 | `62e9dd64…5d217` |
| iPhone 分发归档 | 0.2.82（85） | `NexBot-0.2.82-ios-signed.ipa` | 52,794,035 | `2eb13285…29f0e` |

## 源码与安装包

- 推送前 Lint（0 warning / 0 error）、TypeScript 类型检查和多语言校验（10 种语言、3,686 条英文词条）全部通过。
- 发布提交 CI（`48850974362`）静态检查与 Android Kotlin 测试全部通过；`core tests` 2,932/2,934 通过，发现 2 项测试断言需同步（`HarnessMark.test.ts` 对已移除 `<clipPath>` 的旧断言与 `CliAgentsWorkspace.test.ts` 对 `LiveWorkingCommand` 异步切换的时序假设），已随本记录提交修复并触发 CI 复核。
- **Windows**：由 `pnpm package:client:win` 构建，核验 `NexBot Client.exe` 内嵌版本为 `0.9.89` / `0.9.89.0`，实包通过 `smoke-shell-login.mjs` 全部 20 项隔离登录与账号工作区烟雾检查。Setup 尚无发布者签名。
- **Android**：在 JDK 17（`azul-17.0.9`）和 Android SDK 36 上执行 `./gradlew --no-daemon :app:assembleDebug`，`aapt2` 核对包名 `com.nexorai.nexbot.debug`、`versionName=0.2.88`、`versionCode=288`、`compileSdkVersion=36`，`apksigner` 验证通过且调试证书 SHA-256 `af012179…cb4b` 与历次已发布版本一致，可直接覆盖安装。
- **Apple**：在 Mac Air 独立临时克隆（`/tmp/nexbot-release-0989`，构建后已清理）执行：创建专用模拟器完成 `release-preview.sh`（macOS / iOS 模拟器 / 无签名侧载 IPA）后立即销毁该模拟器；随后执行 `release-signed.sh` 完成 macOS Developer ID 签名、Apple 公证（`source=Notarized Developer ID`）与 `stapler validate` 校验，核验 DMG 内 `NexBot.app` 版本 `0.2.82 (85)`、`codesign --verify --deep --strict` 及内嵌执行器；使用 Xcode 27.2（`iphoneos27.2` SDK）完成 iOS `0.2.82 (85)` Apple Distribution 签名归档、正式 IPA 导出与 App Store Connect 上传。

## 生产 Core 与 Web

- `main-f2bd442a-20261212` 由 detached `nohup` 进程在 Mac Air 无活跃任务时完成备份与切换，8 个工作区全部通过 SQLite `pragma quick_check` 与业务数据哈希一致性核对。
- 本机独立校验公网 `https://bot.nexorai.com.cn`：首页 HTML 与全部 17 个静态资源与本地构建产物逐字节一致，`/health` 返回 200，`/api/state`、`/api/cli-agents` 与 WebSocket `/api/cli-agents/stream` 匿名访问均返回 401。

## 发布与线上更新

- GitHub 预发布 `nexbot-v0.9.89-preview.1` 指向 `455c8d9a3f67d146d46a574608ea3cb03bcf4809`，7 个资产（5 个安装包 + `SHA256SUMS.txt` + `SOURCE_COMMIT.txt`）的字节数与 SHA-256 全部与本地文件核对一致。
- OSS 原清单（`nexbot-v0.9.88-preview.1`）已私密备份至 `~/nexbot/backups/manifest-0989-pre.json`，干跑核对后完成四端安装包上传、回读 SHA-256 校验与清单更新（保留旧版 Windows 便携更新条目，带 `--mac-notarized` 与 App Store / TestFlight 链接）。
- 公网 `/api/client/downloads` 与 `/api/client/update` 核验通过：四端上一版本（`0.9.88` / `0.2.87` / `0.2.81` / `0.2.81`）均返回对应新版本，当前版本均返回 `available: false`；从公网实际下载全部四个安装包，字节数与 SHA-256 均与清单逐字节匹配。
- 官网首页 `#platforms` 直接消费 `/api/client/downloads`（已核对返回四端新版本、Mac 公证标记与 iPhone 商店/TestFlight 链接），`README.md` 下载表与侧载链接已同步。

## 验证范围

- 未在实体 Android 手机、实体 iPhone 或独立 Windows 虚拟机上手动执行覆盖安装；iPhone TestFlight 外部测试版本待 Apple 审核。

## 后续热修复补充（Core & Web · `f5046deb`）

- 包含 `b1073a36`（清除旧版三点高权重背景规则，修复 Codex/Antigravity/ZCode 思考图标透出纯色底块）、`ece346d1`（四端 Gemini 改为单向顺时针 360° 步进旋转）与 `f5046deb`（四端 Codex 改为单向顺时针 60° 步进、Windows Electron 主窗口放行 `clipboard-sanitized-write` 及 Web `copyText` 增加 `execCommand("copy")` 兜底修复「复制失败」）。
- 已在 Mac Air 部署 `main-f5046deb-20261212`：8 个工作区业务哈希全部一致；公网 `https://bot.nexorai.com.cn` 首页与全部 17 项静态资源逐字节匹配，`/health` 200，`/api/state`、`/api/cli-agents` 与 WS `/api/cli-agents/stream` 匿名均返回 401。Windows 端与 Web 端刷新即生效。
- 限制：Android 离线 APK、Windows 离线安装包与 Apple 原生客户端尚未重打 `0.9.90` 随包更新（本次仅热更 Core & Web 端）。
