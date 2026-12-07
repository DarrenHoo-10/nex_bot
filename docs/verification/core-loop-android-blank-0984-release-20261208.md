# Core 记忆索引空转、Android 白屏与 Windows 更新后重启 · 0.9.84 四端发布记录（2026-12-08）

2026 年 12 月 8 日（北京时间）发布。Core、网页和四端安装包均来自已推送至 `main` 的提交 `5356639d`。[发布页](https://github.com/DarrenHoo-10/nex_bot/releases/tag/nexbot-v0.9.84-preview.1) · [官网下载](https://bot.nexorai.com.cn/#platforms)

| 平台 | 版本 | 安装包 | SHA-256 |
| --- | --- | --- | --- |
| Windows x64 | 0.9.84 | `NexBot-0.9.84-x64-Client-Setup.exe`（154,167,013 字节） | `acee5d57…b754` |
| Android 8.0+ | 0.2.83（283） | `nexbot-0.2.83-debug.apk`（44,425,610 字节） | `f56604f0…dd30` |
| Mac（Apple 芯片） | 0.2.77（80） | `NexBot-0.2.77-mac-arm64.dmg`（128,409,086 字节） | `7946aacf…c127` |
| iPhone | 0.2.77（80） | `NexBot-0.2.77-ios-unsigned.ipa`（44,115,487 字节）/ `ios-signed.ipa` | `afcd2ed4…56e1` |

本版包含（自 `0.9.83` / `6961baf6` 以来）：

- **Core 记忆索引空转（`bccd9035`）：** 见 [Core 卡顿记录](core-topic-index-loop-20261208.md)；该修复已于同日先以 `main-bccd9035-20261208` 单独上线，本次随 `main-5356639d-20261208` 一并保留。
- **Android 白屏（`72320c5b`）：** 去掉 Android WebView 中把根节点到工作区设为 `height: 100%` 的规则（视口高度为 0 时页面被裁成白屏），恢复测得的 `--nex-vh`。
- **NexAgent 改名（`b55dcac8`）：** 只让被操作的那一份行进入编辑；会话菜单新增「重命名」。
- **Windows 更新后重启（`02c3c6e2`）：** 重试拉起客户端并增加看门狗，从 0.9.84 起的更新生效。
- **其他：** 记忆备用模型与迁移 86（`f6aac3c5`）、按需安装第 1 阶段（`003b4835`）、无界面 Linux 节点（`685250e0`、`96577ec2`、`a37b0e56`）、NexAgent 会话连接与消息投递修复（`99fc905a`、`2358c986`）。

## 静态检查与 CI

- 推送钩子 `pnpm lint`、`pnpm typecheck`、`pnpm i18n:check` 通过。
- [CI 运行 47884749321](https://github.com/DarrenHoo-10/nex_bot/actions/runs/47884749321)：`typecheck + lint`、`core tests` 首次即通过；`Kotlin tests + Android fixtures` 首次因 Robolectric 从 Maven Central 下载运行时失败（`MavenArtifactFetcher` IOException，5 个测试类初始化失败），重新运行后通过。
- 前一提交 `bccd9035` 的 CI 有 2 项失败（`app.test.ts` 默认策略迁移、`tool-catalog.test.ts` 常驻目录上限），来自 Linux 节点提交，已由 `a37b0e56` 修复，本次 CI 中均通过。

## Core（`main-5356639d-20261208`，Schema 86，无新迁移）

- Mac 上全新克隆构建；隔离候选 Core 6 项检查通过。
- 8 个生产工作区数据库的 `.backup` 副本在禁止联网的沙箱中由新版启动，完整性、外键、核心业务表不变，无新增表；上一版 `main-bccd9035-20261208` 能重新打开。
- 等 8 个工作区都无进行中的任务后停机，逐字节备份到 `~/nexbot/backups/main-5356639d-20261208-pre`；切换后 12 组业务数据哈希与配置不变，公网首页与 17 个静态资源逐字节一致，`/health` 200，14 个受保护接口匿名访问 401。

## 客户端

- **Windows：** 在干净工作树中构建，Electron 39.8.10（`electron-builder.client.yml` 固定）、herdr-core 0.1.21（摘要与 `prepare-herdr-core.mjs` 固定值一致）、按固定提交 `e0c52325` 构建的 TokenDance 采集器。从安装包切出的 7z 负载 707 个文件与 `win-unpacked` 逐字节一致；切出的客户端在隔离目录（独立的 HOME / APPDATA / LOCALAPPDATA / TEMP）中通过 `smoke-shell-login.mjs --account-workspaces` 全部 24 项。
- **Android：** `versionCode=283`，v2 签名证书与已发布的 `0.2.82` 一致（`af012179…cb4b`），29 个网页资源与构建产物逐字节一致；确认打包的 CSS 不再含 `data-android-webview` 规则，JS 含「重命名」入口。
- **Mac / iPhone：** 预览构建用专用模拟器，构建后已删除；Mac DMG 与 `NexBot.app` 通过 Developer ID 签名、Apple 公证、stapler 票据与 Gatekeeper；iPhone 正式 IPA 为 Apple Distribution 签名、App Store 渠道，已上传 App Store Connect（build 80，处理完成），已分配公开 TestFlight 组并提交外部测试审核（记录时为 `WAITING_FOR_BETA_REVIEW`）。

## 发布与线上核对

- GitHub 预发布 `nexbot-v0.9.84-preview.1` 指向 `5356639d`，7 个资源与本地文件一致。
- OSS 镜像与客户端更新清单：先演练再发布，发布前把 0.9.83 清单私密备份到 `~/nexbot/backups/client-manifest-0984-5356639d-pre`；发布后线上清单与演练结果一致。
- 公网 `/api/client/update`：四端旧版本（0.9.83 / 0.2.82 / 0.2.76）都收到新版本，新版本不再收到更新；从公网下载的四个安装包大小与 SHA-256 与清单一致。
- 官网首页（无头 Chrome）：四个平台卡片的文件名、版本与按钮正确，iPhone 卡片为 App Store 加国区 TestFlight，发布说明链接指向本版。
- README 下载表与摘要已在 `5356639d` 中更新。

## 未验证

- 未在实体 Android / iPhone 设备或独立 Windows 虚拟机上手动覆盖安装；Android 白屏修复未在真机确认。
- TestFlight 外部测试审核结果未知。
- Core 仍约每 12 秒卡 0.4 秒，原因未定位。
