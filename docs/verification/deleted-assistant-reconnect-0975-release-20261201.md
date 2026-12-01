# 删除助手后重连被锁 · 0.9.75 四端与生产 Core 发布（2026-12-01）

[四端预览版](https://github.com/DarrenHoo-10/nex_bot/releases/tag/nexbot-v0.9.75-preview.1) · [构建提交](https://github.com/DarrenHoo-10/nex_bot/commit/6663fa5cb90d948a0b4b3d32f92e2af38283826c) · [修复提交](https://github.com/DarrenHoo-10/nex_bot/commit/417d7f13)

## 问题与修复

客户端重连时会带上本地记住的助手：Web/Windows/Android 用 `nexbot.selectedAgent`，Apple 用 `selectedBotID`。它们据此请求 `GET /api/state` 和 `GET /api/events`。该助手被删除后，`server/personal-os/index.ts` 的全局守卫直接返回 404「助手不存在」。客户端拿不到助手列表，停在启动页，重新登录也恢复不了。若删除的是唯一助手，Web 端不会覆盖本地记录，问题每次都会复现。

修复只作用于这两个只读引导接口：所选助手已删除时，去掉 `bot`/`botId`/`conversationId` 再返回当前助手列表，客户端随即切换。其他接口显式访问已删除助手仍返回 404。登录校验和账号/工作区隔离不变，已删除数据不会恢复。服务端兼容所有已发布客户端。四端安装包只更新版本号。

## 回归测试

`server/personal-os/deleted-assistant-reconnect.test.ts` 使用临时目录、合成账号和回环假身份服务，共三项：

- 同一会话内，以及 Core 重启后用密码重新登录（即已被锁住的账号）。
- 删除全部助手，包括金融助手。
- 另一账号工作区内的删除；两个工作区互不影响。

修复后三项通过；对照修复前的 `index.ts`，测试返回 `expected 404 to be 200`。`assistant-lifecycle`、`secrets-p1`、`workspaces` 三个已有测试文件共 16 项通过。推送钩子的 lint、类型检查和 10 份语言目录校验通过。

另有一点：启动时客户端会请求 `/api/agents/finance`，若金融助手已删除，Core 会新建一个空的「金融助手」（新 ID，无旧数据）。这是既有行为，本次未改。

## 安装包

四端及生产 Core 均构建自已推送到 `origin/main` 的 `6663fa5cb90d948a0b4b3d32f92e2af38283826c`。

| 平台 | 安装包 | 字节数 | SHA-256 |
| --- | --- | ---: | --- |
| Windows 0.9.75 | `NexBot-0.9.75-x64-Client-Setup.exe` | 154056383 | `2797505490f53377c1491dbfaa7b8fd405ddfb2337213cdfa922769c231315dc` |
| Android 0.2.73（273） | `nexbot-0.2.73-debug.apk` | 44335229 | `0e7369fb3e1258fbd3ae069d46e24d2c241dd51737d62b4c798055b133249c0e` |
| Mac 0.2.68（70） | `NexBot-0.2.68-mac-arm64.dmg` | 146474480 | `3a1ff79537c1e802862d222268e4410c3e3d05c8d37c9e9d4aa384407790021d` |
| iPhone 0.2.68（70） | `NexBot-0.2.68-ios-unsigned.ipa` | 42474841 | `0dec2ae82acd3143de1656f26cf62a26952b8c8e37e8c2b62d03953aa61e92ec` |

- **Windows：**在干净工作树构建。TokenDance 采集器复用 0.9.74 用同一固定提交 `e0c52325` 构建的二进制，SHA-256 `ace72f8a…ebf76` 与该次记录一致。从 Setup 中解出内嵌 7z，705 个文件与 `win-unpacked` 逐字节一致。用解出的客户端、临时用户目录（HOME/APPDATA/LOCALAPPDATA/TEMP）和隔离 Core 运行 `smoke-shell-login.mjs`，20 项全过，结束后清理了临时目录里残留的 `herdr-core.exe`。安装包无 Authenticode 签名。未在现用系统安装，未实测安装向导、注册表或覆盖升级。
- **Android：**`aapt2` 显示包名 `com.nexorai.nexbot.debug`、版本 0.2.73（273）。`apksigner` 确认 v2 签名有效，证书 SHA-256 `af012179…cb4b` 与已发布的 0.2.72 一致。28 个内置网页资源与构建一致。未在手机上覆盖安装。
- **Apple：**Mac Air 全新 clone，`pnpm install --frozen-lockfile`、生成图标，专用模拟器 `nexbot-ship-0.2.68-6663fa5c` 构建后已删除。只读挂载 DMG：版本 0.2.68（70），`codesign --verify --deep --strict` 通过（临时签名，未公证），主程序为 x86_64/arm64，内置 Node 为 arm64。IPA 包名 `com.nexbot.ios`、arm64、最低 iOS 17，未签名。未运行 Apple 渲染测试或 Swift 测试，未在实体设备上安装。

## 生产 Core（Mac Air）

- 没有数据库迁移（仍为 67）。新版先在六个工作区的 SQLite `.backup` 副本上启动：`integrity_check` 均为 `ok`，外键错误为零，没有新增表。变化只来自启动时的常规维护（会话、同步事件；工作区 1 为运行中任务补了一条恢复记录）。
- 隔离候选 Core 只用合成数据：资源逐字节一致，匿名 401，WebSocket 拒绝，并复现了删除助手后的重连。`state`/`events` 返回 200，显式访问返回 404「助手不存在」。
- 部署脚本由脱离 SSH 的进程执行。它等到六个工作区都没有未结束任务后才停服（期间有两条真实任务在运行，约 7 分钟后结束）。停服后把数据和配置备份到 `~/nexbot/backups/main-6663fa5c-20261201-pre`，逐字节核对后切换到 `main-6663fa5c-20261201`。之后核对六个工作区 11 组业务数据哈希与切换前一致，配置未变，记忆插件地址不变。
- 公网 `/health` 为 200，6 个受保护接口匿名访问为 401，首页 HTML 与 16 个静态资源与构建逐字节相同（本机另行复核 HTML 哈希一致）。

## 发布、更新通道与下载页

1. GitHub 预览版先以草稿上传，六个资产按 GitHub 返回的大小和 SHA-256 与本地比对一致后才公开；标签指向构建提交。
2. 在 Core 主机私下保存了 0.9.74 的原始清单（`~/nexbot/backups/client-manifest-0975-6663fa5c-pre`）。`publish-client-update.mjs --dry-run` 核对四个新条目，其余条目不变，然后上传；四个镜像对象回读通过，写入后的清单与预演相同。
3. 公网更新 API：Windows `0.9.74 → 0.9.75`（`format=nsis`）、Android `0.2.72 → 0.2.73`、Mac 与 iPhone `0.2.67 → 0.2.68`；四个新版本均返回 `available: false`。从每个更新响应的 URL 下载，字节数和 SHA-256 与上表一致。
4. 用全新的无头 Chrome 配置渲染公开首页，四张下载卡的版本、安装说明和链接目标正确，发布说明链接指向本次标签。README 下载表与说明已同步更新。

## 未验证

没有用真实账号在生产环境复现「删除助手后登录」。该行为由回归测试和合成数据的候选 Core 覆盖。
