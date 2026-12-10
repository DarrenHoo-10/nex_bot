# 全端流式流畅度重构、后台保活防误断与 30 天登录态 · 0.9.85 四端发布记录（2026-12-09）

2026 年 12 月 9 日（北京时间）发布。GitHub 预发布、Mac/iPhone 安装包来自已推送至 `main` 的提交 `86b16810`；Core、网页与 Windows/Android 安装包来自前一提交 `a742a91f`（`86b16810` 仅改动 `apps/apple/NexBotMac/ChatMarkdown.swift` 1 行 Swift 6 `nonisolated` 标记，非 Apple 端代码与 `86b16810` 完全一致）。[发布页](https://github.com/DarrenHoo-10/nex_bot/releases/tag/nexbot-v0.9.85-preview.1) · [官网下载](https://bot.nexorai.com.cn/#platforms)

| 平台 | 版本 | 安装包 | SHA-256 |
| --- | --- | --- | --- |
| Windows x64 | 0.9.85 | `NexBot-0.9.85-x64-Client-Setup.exe`（154,172,512 字节） | `a4497344…69b3` |
| Android 8.0+ | 0.2.84（284） | `nexbot-0.2.84-debug.apk`（44,432,226 字节） | `0dba8933…6abb` |
| Mac（Apple 芯片） | 0.2.78（81） | `NexBot-0.2.78-mac-arm64.dmg`（129,304,718 字节） | `86dc9c96…883a` |
| iPhone | 0.2.78（81） | `NexBot-0.2.78-ios-unsigned.ipa`（44,155,613 字节）/ `NexBot-0.2.78-ios-signed.ipa`（52,554,175 字节） | `2c5869a4…7de1f` / `d776a0f9…98946` |

本版包含（自 `0.9.84` / `5356639d` 以来）：

- **全端对话与流式渲染流畅度重构（`37d165ac`、`64b5282c`、`99b03ccc`、`86b16810`）：** Core 与设备桥接改为按会话定向推送遥测与增量 diff；Web、Windows、Android、Mac 与 iOS 统一滚动跟随控制器，消除发消息重复回显、流式输出重排抖动、长文卡片首帧塌缩闪动、切会话闪旧内容及短暂断连清空。
- **后台保活防误断（`8d0ed3b7`）：** 后台定时器节流不再误断健康 WebSocket，切回前台立刻探活重连。
- **固定设备标识与 30 天登录态（`5f7e168d`）：** 同机器固定复用 `device_id`，登录态上限延长至 30 天并修复续期死循环。
- **飞书回复补投游标化（`1a5d4220`、`6bf60fbd`）：** 见 [飞书回复补投游标记录](core-feishu-reply-cursor-20261208.md)；回复补投改为按助手记录游标与索引查询，不再每秒遍历全部历史。
- **NexAgent 提问与审批卡片优化（`8b057f0c`、`e58668d1`）：** 一次提问只出一张卡片；审批卡片内容过长时省略截断并优化手机端字号与布局。

## 静态检查与 CI

- 提交推送前静态检查（`pnpm lint`、`pnpm typecheck`、`pnpm i18n:check`）通过。
- [CI 运行 48113384474](https://github.com/DarrenHoo-10/nex_bot/actions/runs/48113384474)（`a742a91f`）：`typecheck + lint`、`Kotlin tests + Android fixtures` 通过；`core tests` 在 `src/personal/AgentDesktop.input.test.ts` 第 475、914、952 行（滚动行为断言）失败 3 项，需后续按新滚动跟随控制器跟进修复。
- [CI 运行 48116248759](https://github.com/DarrenHoo-10/nex_bot/actions/runs/48116248759)（`86b16810`）：`typecheck + lint`、`Kotlin tests + Android fixtures` 通过；记录时 `core tests` 仍在运行中。

## Core（`main-a742a91f-20261209`，Schema 87，自 Schema 86 升级）

- Mac Air 全新克隆构建；隔离候选 Core QA 通过。
- 8 个生产工作区数据库的 `.backup` 副本完成迁移与回滚演练（`rollbackRehearsed: true`）。
- 切换前逐字节备份并校验（`backupVerified: true`）；切换后 12 组业务数据哈希不变（`businessHashesUnchanged: true`），公网首页与 17 个静态资源逐字节一致（`htmlIdentical: true`），`/health` 200，14 个受保护接口匿名访问 401。

## 客户端

- **Windows：** 从最终发布的 `NexBot-0.9.85-x64-Client-Setup.exe` 切出 7z 负载（偏移 186,384，共 153,986,128 字节），核对 `NexBot Client.exe` 版本为 `0.9.85.0`、`app.asar` 版本为 `0.9.85`；切出的客户端在隔离目录（独立 `HOME` / `APPDATA` / `LOCALAPPDATA` / `TEMP`）通过 `node scripts/smoke-shell-login.mjs --account-workspaces` 全部 24 项检查。
- **Android：** `aapt2 dump badging` 确认 `com.nexorai.nexbot.debug`、`versionCode=284`、`versionName=0.2.84`、`minSdk=26`、`targetSdk=36`；`apksigner verify` 确认 APK Signature Scheme v2 有效，签名证书 SHA-256 为 `af012179…cb4b`，与已发布的 `0.2.83` 一致。
- **Mac / iPhone：** 在 Mac Air 临时全新克隆 `86b16810` 构建，预览构建使用专用模拟器且构建后已删除，临时构建目录构建完成后已清理。正式 Mac DMG 与 `NexBot.app` 通过 Developer ID 签名、Apple 公证（`Accepted`）、stapler 与 Gatekeeper 校验，内置 Node 与 `tokendance-collector` 均为 `arm64` 且带 hardened runtime 与时间戳签名；正式 iOS IPA 通过 Apple Distribution 签名、`appstore` 渠道校验，已上传 App Store Connect（build 81，处理状态 `VALID`），已分配至公开 TestFlight 组并提交外部测试审核（记录时为 `WAITING_FOR_BETA_REVIEW`）。

## 发布与线上核对

- GitHub 预发布 `nexbot-v0.9.85-preview.1` 指向 `86b16810`（发布时间 `2026-12-08T17:43:19Z`），7 个上传资产字节数与 SHA-256 与本地一致。
- OSS 镜像与客户端更新清单：发布前将 `0.9.84` 清单私密备份至 `~/nexbot/backups/client-manifest-0985-a742a91f-pre/manifest.json`（5,248 字节，`f31d92c8…a17c`）；先演练再发布，线上清单与演练结果一致。
- 公网 `/api/client/update` 与 `/api/client/downloads`：四端旧版本（`0.9.84` / `0.2.83` / `0.2.77`）均返回新版本，当前版本不再收到更新；从公网实际下载的四个安装包字节数与 SHA-256 全部匹配清单。
- 官网首页（Mac Air 无头 Chrome 访问 `https://bot.nexorai.com.cn/#platforms`）：四个平台卡片的版本号、文件名、下载链接、Mac「Apple 已公证」说明、iPhone App Store + 国区 TestFlight 链接及 `nexbot-v0.9.85-preview.1` 发布说明链接均与线上产物一致。
- `README.md` 下载表、版本说明与校验文件链接已在 `a742a91f` 中同步更新并核对一致。

## 未验证

- 未在实体 Android / iPhone 设备或独立 Windows 虚拟机上执行手动覆盖安装。
- TestFlight 外部测试审核结果待 Apple 审核完成。
- `src/personal/AgentDesktop.input.test.ts` 的 3 项滚动用例在 `a742a91f` CI 中失败，需后续跟进修复；`86b16810` 的 CI `core tests` 在记录时仍在运行。
