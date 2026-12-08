# 全端语音交互重构、安卓麦克风权限、会话权限持久化与空队列误暂停修复 · 0.9.86 四端发布记录（2026-12-09）

2026 年 12 月 9 日（北京时间）发布。Core、网页、GitHub 预发布及四端安装包全部来自已推送至 `main` 的同一提交 `46b536437257b9edd60dd3235a6561d1600795f7`。[发布页](https://github.com/DarrenHoo-10/nex_bot/releases/tag/nexbot-v0.9.86-preview.1) · [官网下载](https://bot.nexorai.com.cn/#platforms)

| 平台 | 版本 | 安装包 | SHA-256 |
| --- | --- | --- | --- |
| Windows x64 | 0.9.86 | `NexBot-0.9.86-x64-Client-Setup.exe`（154,172,912 字节） | `c657b507…b37a` |
| Android 8.0+ | 0.2.85（285） | `nexbot-0.2.85-debug.apk`（44,432,326 字节） | `bbe1f013…2e64` |
| Mac（Apple 芯片） | 0.2.79（82） | `NexBot-0.2.79-mac-arm64.dmg`（129,306,902 字节） | `9d9c69e5…8d7c` |
| iPhone | 0.2.79（82） | `NexBot-0.2.79-ios-unsigned.ipa`（44,199,469 字节）/ `NexBot-0.2.79-ios-signed.ipa`（52,622,308 字节） | `0d07253a…877e` / `eb2872cd…7155` |

本版包含（自 `0.9.85` / `86b16810` 以来）：

- **全端按住语音交互重构 & Android 麦克风权限修复（`1e1722d4`）：**
  - Web、Windows、Android、Mac 与 iOS 统一为按住弹出全屏深色面板：呼吸光球响应音量，识别出文字后过渡为大号圆角气泡；底部弧形按压区支持左滑取消、右滑编辑（填入输入框），默认松手直接发送；移除轻点免手扶模式。
  - 移动端空闲且未聚焦输入框展示「可按住 转文字」按压条（轻点聚焦输入、按住开始听写）；桌面端在 NexBot 助手与 NexAgent 统一右侧麦克风入口。
  - Android 原生桥接新增 `ensureMicrophone`，在调用 `getUserMedia` 前主动申请 `RECORD_AUDIO` 权限并在永久拒绝时跳转系统应用设置，修复 `onPermissionRequest` / `ON_STOP` 竞态与 URL 匹配问题。
- **NexAgent 会话权限持久化、防中途降级、新建会话记忆与空队列误暂停修复（`2250077c`）：**
  - Core 在 `CliSessionView` 暴露会话最近一次生效的 `permissions`（启动时从 `cli_agent_ops` 自动回填，无需数据库迁移），Web / Windows / Android / Mac / iOS 创建会话后立即可在 `+ → 权限模式` 正确回显。
  - `continueSession` 与 `forkFrom` 在未显式传 `permissions` 时自动回填/继承原会话权限，ZCode 重挂时合并原配置，修复「一开始完全访问，会话恢复后退回询问模式」的问题。
  - Web / Windows / Android 与 Mac / iOS 新建会话页按运行工具持久化记住上次选择的权限模式。
  - `CliAgentWorkbench.stop()` 在中断结束后若队列为空立即清理 `stopped` 暂停标记，撤回最后一条排队消息及 Core 启动时同步清理遗留的空队列 `stopped` 暂停状态，修复正常运行中排队误现「队列已暂停（已停止）」的问题。

## 静态检查与 CI

- 提交推送前静态检查（`pnpm lint`、`pnpm typecheck`、`pnpm i18n:check`）全部通过。
- [CI 运行 48135809868](https://github.com/DarrenHoo-10/nex_bot/actions/runs/48135809868)（`46b53643`）：`typecheck + lint`、`Kotlin tests + Android fixtures` 通过；记录时 `core tests` 仍在运行中。

## Core（`main-46b53643-20261209`，Schema 87，无新增迁移）

- Mac Air 全新克隆构建；隔离候选 Core QA 全部 6 项检查通过。
- 8 个生产工作区数据库的 `.backup` 副本完成启动与回滚演练（`rollbackRehearsed: true`，Schema 87 → 87，仅按预期清理空队列的 `cli_agent_queue_state` 残留暂停状态，业务表零异常变更）。
- 首次切流时在拉取公网资源期间遭遇后台 NexAgent 日摘要更新 `memory_documents`，自动回滚机制正常恢复旧版；调整为就绪后立即校验业务数据哈希并等待活跃任务结束后再次切流成功：切换前逐字节备份并校验（`main-46b53643-20261209-pre-r2`，`backupVerified: true`），切换后 8 个工作区 12 组业务数据哈希不变（`businessHashesUnchanged: true`），公网首页与 17 个静态资源逐字节一致（`htmlIdentical: true`），`/health` 200，14 个受保护接口匿名访问 401。

## 客户端

- **Windows：** 从最终发布的 `NexBot-0.9.86-x64-Client-Setup.exe` 切出 7z 负载（偏移 186,405，共 153,986,507 字节），核对 `NexBot Client.exe` 版本为 `0.9.86.0`、`app.asar` 版本为 `0.9.86`；切出的客户端在隔离目录（独立 `HOME` / `APPDATA` / `LOCALAPPDATA` / `TEMP`）通过 `node scripts/smoke-shell-login.mjs --account-workspaces` 全部 24 项检查。
- **Android：** `aapt2 dump badging` 确认 `com.nexorai.nexbot.debug`、`versionCode=285`、`versionName=0.2.85`、`minSdk=26`、`targetSdk=36`；`apksigner verify` 确认签名证书 SHA-256 为 `af012179…cb4b`，与已发布的 `0.2.84` 一致。
- **Mac / iPhone：** 在 Mac Air 临时全新克隆 `46b53643` 构建，预览构建使用专用模拟器且构建后已删除，全部临时构建目录已清理。正式 Mac DMG 与 `NexBot.app` 通过 Developer ID 签名、Apple 公证（`Accepted`）、stapler 与 Gatekeeper 校验，内置 Node 与 `tokendance-collector` 均为 `arm64` 且带 hardened runtime 与时间戳签名；正式 iOS IPA 通过 Apple Distribution 签名、`appstore` 渠道校验，已上传 App Store Connect（Build 82，处理状态 `VALID`），已分配至公开 TestFlight 组并提交外部测试审核（`WAITING_FOR_BETA_REVIEW`）。

## 发布与线上核对

- GitHub 预发布 `nexbot-v0.9.86-preview.1` 指向 `46b53643`（发布时间 `2026-12-08T19:15:05Z`），7 个上传资产字节数与 SHA-256 与本地一致。
- OSS 镜像与客户端更新清单：发布前将 `0.9.85` 清单私密备份至 `~/nexbot/backups/client-manifest-0986-46b53643-pre/manifest.json`（5,228 字节，`2fa4577c…eeb2`）；先 `--dry-run` 演练再发布，线上清单与演练结果一致。
- 公网 `/api/client/update` 与 `/api/client/downloads`：四端旧版本（`0.9.85` / `0.2.84` / `0.2.78`）均返回新版本，当前版本不再收到更新；从公网实际下载的四个安装包字节数与 SHA-256 全部匹配清单。
- 官网首页（Mac Air 无头 Chrome 访问 `https://bot.nexorai.com.cn/#platforms`）：四个平台卡片的版本号、文件名、下载链接、Mac「Apple 已公证」说明、iPhone App Store + 国区 TestFlight 链接及 `nexbot-v0.9.86-preview.1` 发布说明链接均与线上产物一致。
- `README.md` 下载表、版本说明与校验文件链接已在 `46b53643` 中同步更新并核对一致。

## 未验证

- 未在实体 Android / iPhone 手机或独立 Windows 虚拟机上执行手动覆盖安装。
- TestFlight 外部测试审核结果待 Apple 审核完成。
- `46b53643` 的 GitHub CI `core tests` 在记录时仍在运行，待结束后复核。
