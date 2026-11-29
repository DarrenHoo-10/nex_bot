# 助手自定义头像（≤ 10 MB）、飞书群回复方式与引用上下文优化 · 0.9.69 四端与生产 Core 发布记录（2026-11-29）

构建来源提交：
- **生产 Core / Web UI**：已推送到 `main` 的 `e8553c7d0d3d3cf2214ef56d4631ac8c10334f5e`（线上版本 `~/nexbot/releases/main-e8553c7d-20261129`）。
- **四端客户端发布提交**：已推送到 `main` 的 `b15504db86d8ace81dafe637a55390012afff40e`（在 `e8553c7d` 基础上仅追加 3 处 Apple Swift 6 编译修复，Core / Web UI / Windows / Android 源码逐字节一致）。[GitHub 预览版](https://github.com/DarrenHoo-10/nex_bot/releases/tag/nexbot-v0.9.69-preview.1) · [官网下载](https://bot.nexorai.com.cn/#platforms)

## 安装包清单

| 平台 | 版本 | 文件名 | 大小（字节） | SHA-256 |
| --- | --- | --- | ---: | --- |
| Windows x64 | `0.9.69` | `NexBot-0.9.69-x64-Client-Setup.exe` | 153,917,515 | `9dc6266a477c4bec4f4261dc1cbdd40c1647c24bb52ac1cf7ecb73f40102c93b` |
| Android 8.0+ | `0.2.67 (267)` | `nexbot-0.2.67-debug.apk` | 44,285,017 | `992054591643102cf47a510d0067c298acd4092f1682d2ae0cf1dbda78684426` |
| Mac（Apple 芯片） | `0.2.62 (64)` | `NexBot-0.2.62-mac-arm64.dmg` | 145,947,859 | `634a018a49a6f67f2f0079d5df5ea9b6690e39f7a0a0a167825a8634087b2c1c` |
| iPhone（iOS 17+，未签名） | `0.2.62 (64)` | `NexBot-0.2.62-ios-unsigned.ipa` | 41,756,422 | `ce34d9b75dd7d0e50616b9ecd533adef5449bbe0b9e3085e218bb02544921e90` |

## 发布范围（自 0.9.68 / 0.2.66 / 0.2.61 以来）

- **助手自定义头像（≤ 10 MB，全端同步）**：
  - 共享契约新增 `{ kind: "custom", id }` 类型与 PNG / JPG / WebP / GIF 魔数校验（拒绝 SVG 等非目标格式）。
  - Core 新增 Schema 迁移 `64`（`bot_custom_avatars` 加密存储表）、`POST /api/bots/avatars`（10 MB 校验）、`GET/HEAD /api/bots/avatars/:id`（鉴权读取与长期不可变私有缓存）、未引用草稿头像与切换/删除孤立头像清理，以及飞书应用头像自动同步。
  - Web（含 Windows 桌面端）、Android（WebView 放行与按账号磁盘缓存）、Mac 与 iPhone（环境注入 `WorkspaceStore` 降采样圆形渲染、macOS 文件选择、iOS 相册选择自动转换 HEIC 与文件选择）全端同步支持在更换头像与新建助手中上传自定义头像。
- **飞书群聊回复方式与引用上下文**：
  - 飞书群配置移除冗余的「会话方式」，新增 `feishu_group_settings.reply_in_thread`（默认 `0` 直接回复，开启后开话题回复），Web / Windows / Android 与 Apple 全端同步更新。
  - 修复群聊引用他人消息 @ 助手时误在原消息开话题的问题，自动注入引用消息正文并在系统提示词与飞书技能说明中引导按需拉取群聊/话题前后消息作为上下文。
- **同步合入主分支近期改动与 Apple Swift 6 编译修复**：
  - 包含桌面端 `tokendance-collector`（固定提交 `3e544539`）、`cua-driver 0.68`（Pi 插件体系 / Computer Use 能力）、全端视频收发播放与翻译持久化（Schema `63`）。
  - 修复 `CliAgentsClient.swift`、`ChatMarkdownBlocks.swift`、`AgentStatsView.swift` 与 `VideoMediaSupport.swift` 的 Swift 6 编译问题。

## 构建与校验证据

1. **静态检查与 CI**：
   - 合并推送前 `main` 合并树全部通过 `pnpm lint`（0 warning / 0 error，1769 文件）、`pnpm typecheck` 与 `pnpm i18n:check`（10 种语言 3,686 条目有效）。
   - GitHub Actions（`e8553c7d`）：`Docker image`（run `46246864005`）通过；`CI`（run `46246864025`）中 `typecheck + lint` 以及本次涉及的全部单测（`appearance.test.ts`、`feishu.test.ts`、`delivery.test.ts`、`FeishuCard.test.ts`、`WorkspaceTransportTest`）均通过；`CI` 仅存在既有无关失败项（`ChatScreenTest.kt:76` 与 `message-timeline.test.ts:83`）。
2. **生产 Core 与 Web UI 部署（`mac-air`，Schema 62 → 64）**：
   - 基于 `e8553c7d` 构建 `core`/`ui` 覆盖包并暂存至 `~/nexbot/releases/main-e8553c7d-20261129`。
   - `verify-candidate.mjs` 在隔离候选 Core 验证 `/health` 200、未鉴权 `/api/bots/avatars/*` 等接口 401、自定义头像上传/鉴权读取/防 SVG 校验与 16 项静态资源逐字节匹配（含 `custom-avatar-upload-btn`），并对全部 6 个生产工作区数据库 `.backup` 副本完成迁移预演（全部 `62 → 64`、`feishu_group_settings.reply_in_thread=true`、`integrity=ok`、`fkErrors=0`、业务表哈希 100% 一致）。
   - 脱离进程 `deploy-core.py` 备份至 `~/nexbot/backups/main-e8553c7d-20261129-pre` 并校验备份哈希后完成切换重启（`EXIT_CODE=0`）；6 个工作区业务数据哈希前后一致，本机与公网 `https://bot.nexorai.com.cn` 全部 16 项静态资源逐字节匹配。
3. **Windows `0.9.69`**：本机预构建并缓存 `tokendance-collector.exe`（`3e544539`），运行 `pnpm package:client:win` 生成 `NexBot-0.9.69-x64-Client-Setup.exe`；对 `win-unpacked/NexBot Client.exe` 运行 `node scripts/smoke-shell-login.mjs --exe=...`，全部 20/20 项冒烟用例通过。
4. **Android `0.2.67 (267)`**：本机 JDK 17（`azul-17.0.9`）+ Android SDK 36 执行 `./gradlew --no-daemon :app:assembleDebug`；`aapt2` 核验 `com.nexorai.nexbot.debug` `0.2.67 (267)`（`minSdkVersion=26`、`targetSdkVersion=36`）；`apksigner verify --print-certs` 验证通过，证书 SHA-256 `af012179efbcda655934c0a2400ad76a8ac32ac81598b4f4f3bd633b9073cb4b` 与历次发布一致。
5. **Mac / iPhone `0.2.62 (64)`**：在 `mac-air` 全新临时目录克隆 `b15504db`，执行 `corepack pnpm install --frozen-lockfile`、`node scripts/build-nexbot-icons.mjs`、`NexClientKit` `swift test`、创建独立模拟器 `NexBot-Release-0262-b15504db` 执行 `RENDER_TESTS=false bash apps/apple/scripts/release-preview.sh`。核验 DMG（`com.nexbot.mac` `0.2.62 (64)`、`codesign --verify --deep --strict`、可执行 `Executor/node`、`SKILL.md` 与 `hooks.json`）与 IPA（`com.nexbot.ios` `0.2.62 (64)`、无 `_CodeSignature`）；确认临时目录与独立模拟器均已清理删除。
6. **GitHub 预发布、OSS 镜像、在线更新与主页核验**：
   - 创建 GitHub 预发布 `nexbot-v0.9.69-preview.1`（目标提交 `b15504db`），核对全部 6 个附件的大小与 SHA-256 摘要，与本地完全一致。
   - 备份原 OSS 清单至 `~/nexbot/backups/main-e8553c7d-20261129-pre/client-manifest.json`，经 `mirror-oss.py`（先 `--dry-run` 再 `--apply`）上传全部 4 个安装包并校验 SHA-256，更新共享清单。
   - 执行 `verify-live-updates.mjs` 核验公网 `https://bot.nexorai.com.cn`：`/health` 200、6 个未鉴权接口 401；`/api/client/downloads` 与主页 [HomePage.tsx](../../src/personal/HomePage.tsx) 及 [README.md](../../README.md) 版本与下载链接一致；`/api/client/update` 对旧版本（`0.9.68` / `0.2.66` / `0.2.61` / `0.2.61`）正确下发新版，当前版本均返回 `available: false`；完整下载全部 4 个下发安装包，字节数与 SHA-256 均与上表完全一致。

## 验证限制

- 未在物理 Android 手机、iPhone 或全新 Windows 机器上做人工安装与 GUI 交互点检。
- Apple 构建使用 `RENDER_TESTS=false` 跳过 UI 渲染截图测试。
- Windows 安装包尚无商业代码签名，Mac DMG 为临时签名未公证，Android APK 使用调试签名。
