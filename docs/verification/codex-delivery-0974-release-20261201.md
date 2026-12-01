# Codex 中断后续发与运行中引导 · 0.9.74 四端发布（2026-12-01）

[四端预览版](https://github.com/DarrenHoo-10/nex_bot/releases/tag/nexbot-v0.9.74-preview.1) · [构建提交](https://github.com/DarrenHoo-10/nex_bot/commit/dad716e7e75831f2fadbd950a7200e4b752dfb2b) · [构建 CI](https://github.com/DarrenHoo-10/nex_bot/actions/runs/46624145360) · [隔离用例与验收边界](codex-native-phone-queue.md)

修复提交 `39ebf64d` 将两条操作分开：中断后的普通消息在原生队列为空、原终端已空闲且输入框无草稿/审批时提交一次；运行中的引导只投递到仍在工作的原终端，并核对原轮次的回执。仅有入队回执时不当作已开始，也不会在等待超时后重发。Web、Windows、Android 与 Apple 原生界面同步更新队列提示。运行 Codex 的电脑需要升级桌面客户端。

## 安装包

四端及生产 Core 均构建自已推送到 `origin/main` 的 `dad716e7e75831f2fadbd950a7200e4b752dfb2b`。推送钩子通过 lint、类型检查和 10 份语言目录校验；没有在提交钩子中运行打包或测试。GitHub Actions `46624145360` 的 `typecheck + lint`、`core tests`、`Kotlin tests + Android fixtures` 和汇总检查 `CI` 全部通过。

| 平台 | 安装包 | 字节数 | SHA-256 |
| --- | --- | ---: | --- |
| Windows 0.9.74 | `NexBot-0.9.74-x64-Client-Setup.exe` | 154056402 | `36fec80d970930ad0e68cfa6d63a54e205f7722940dbb9c81fee2e4cfb1fa5ef` |
| Android 0.2.72（272） | `nexbot-0.2.72-debug.apk` | 44335221 | `b05a848853f55c968ca98d7dc2e81b39be644a6185a5ced42cf2c0eafbc0c8ad` |
| Mac 0.2.67（69） | `NexBot-0.2.67-mac-arm64.dmg` | 146471716 | `5a6f4fb67f358d9a91427d0c955665ba88f695d44b1ecd30ec1b8b37640db71a` |
| iPhone 0.2.67（69） | `NexBot-0.2.67-ios-unsigned.ipa` | 42474718 | `284cba186f9942ca6d91b3f2c3311538dcfbe9089d964c2058fdf4c57bd7e2d5` |

- **Windows：**从这份 Setup 解出的 705 个文件均与构建目录一致。以解出的 x64 客户端、临时 profile 和隔离 Core 运行 `smoke-shell-login.mjs`，20 项全过。Setup 和客户端均无 Authenticode 发布者签名。未在现用系统执行安装，未实测注册表、快捷方式或覆盖升级。
- **Android：**`aapt2` 核对包名 `com.nexorai.nexbot.debug` 与版本。`apksigner` 确认 v2 签名有效，证书 SHA-256 `af012179efbcda655934c0a2400ad76a8ac32ac81598b4f4f3bd633b9073cb4b` 与已发布的 0.2.70 APK 一致。28 个内置网页资源逐字节匹配。未在手机上覆盖安装。
- **Apple：**Mac Air 全新 clone，专属模拟器构建结束后删除。只读挂载 DMG，应用通过 `codesign --verify --deep --strict`；内置 Node、herdr-core 与 TokenDance 执行器为 arm64，设备桥包含本次修复。Mac 应用仅临时签名，未公证。IPA 包名 `com.nexbot.ios`、真机 arm64、最低 iOS 17，未签名符合预期。未在实体 iPhone 上安装，未运行 Apple 渲染测试。

## Codex 实际收发

使用这份 Windows Setup 内的 `client-node.js`、herdr-core、真实 Codex CLI 0.172.0 `--no-daemon`、临时用户目录、隔离 Core 和回环模拟模型。没有连接用户的真实 Codex 会话或模型账号。

- 在 390 × 844 的 Chrome 手机视口点击「发送」，中断后在原线程续发：一条用户消息、一次模型请求、一条回到页面的回复；重放相同请求 ID 不重复投递。
- 在未暂停的新会话中保持模型响应未结束，通过客户端入口引导。设备回执 `confirmed`、`started=false`，原消息和引导同一 thread、同一 turn；回复回到客户端消息历史。
- 保留没有首贴标签的旧终端及其中的本地草稿，仅重启执行器；中文多行消息经原生队列投递一次，电脑草稿保留。
- 另一次先经原生队列开始第一轮，点停止，再从移动页面续发：文字留在终端输入框，15 秒内模型没有收到请求。页面正确提示「Codex 尚未确认收件，请查看终端」，没有自动再发。因此不能保证每次续发都启动。
- **仍有限制：**工作台「停止」也会暂停其队列。即使随后在电脑终端开启新一轮，该队列仍是 `stopped` 时 Core 会拒绝引导（HTTP 409），不会静默恢复，也不会重放旧消息。这与本次修复的设备端误报只读不同。手机尺寸浏览器不等同于实体手机。

## Core 与网页

- 六个工作区分别做 SQLite `.backup`，在副本上演练 65 → 67、回退、再升级，并启动隔离候选 Core。原有表的数据哈希匹配，六份 `integrity_check` 均为 `ok`，外键错误均为零。
- 生产切换使用停服前私有备份和脱离 SSH 的部署进程。首次切换的就绪检查读到旧 PID，触发自动回滚；确认旧版公网资源恢复后修正检查器，第二次切换成功。两个备份均保留。
- 北京时间 18:27，Mac Air 的生产版本为 `main-dad716e7-20261201`。核对了六个工作区和启动后的 11 组业务数据；公网 `/health` 为 200，六个受保护接口匿名访问均为 401，公网首页 HTML 及全部 16 个静态资源与构建逐字节相同。

## 发布、更新通道与下载页

1. GitHub 预览版标签指向上述构建 SHA。四个安装包及 `SOURCE_COMMIT.txt`、`SHA256SUMS.txt` 共六项，发布前后均按 GitHub 返回的大小和 SHA-256 与本地比对一致。
2. 在 Core 主机私下保存了 0.9.72 的原始更新清单。在同一构建提交的 `publish-client-update.mjs --dry-run` 中核对四个新条目、不变的旧条目和本地摘要；随后才上传。四个镜像对象回读通过，写入后的清单与预演完全相同。
3. 公网更新 API 对旧版分别返回：Windows Setup `0.9.72 → 0.9.74`（`format=nsis`）、Android `0.2.70 → 0.2.72`、Mac 和 iPhone `0.2.65 → 0.2.67`；这四个当前版本均返回 `available: false`。从每个更新响应的 URL 实际下载，字节数及 SHA-256 均与上表一致。
4. 用全新浏览器配置加载已部署的公开首页，核对渲染后的四张下载卡：版本、安装说明、实际链接目标及预览版说明链接全部正确。README 下载表的五个链接也逐项与 GitHub 已发布资产匹配。
