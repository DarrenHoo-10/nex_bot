# Codex 分叉接管与目录信任卡片、iOS 发送可靠性及近期优化 · 0.9.83 四端发布

2026 年 12 月 7 日（北京时间）发布。Core、网页和四端安装包均来自已推送至 `main` 的提交 `6961baf6`。[发布页](https://github.com/DarrenHoo-10/nex_bot/releases/tag/nexbot-v0.9.83-preview.1) · [官网下载](https://bot.nexorai.com.cn/#platforms)

本版包含（自 `0.9.82` / `f8867107` 以来）：

- **Codex Desktop 队列放宽匹配与一键「分叉接管」（`0a88bb12`）：**
  - `CodexDesktopQueue` 放宽版本匹配（优先精确版本，否则匹配已安装的更高版本队列可执行文件），并扩展 Windows 安装路径识别（`OpenAI.Codex*` MSIX 与非 MSIX `%LOCALAPPDATA%` 目录）；所有 Codex 启动/分叉终端统一走首条输入保护。
  - 当会话运行在外部终端或 Codex Desktop 导致无法直接投递时，Web 与 Apple（iOS / macOS）在输入框下方提供一键「分叉接管」，将上下文分叉到 NexBot 托管终端并直接投递当前草稿与附件，同时明确阻塞原因提示文案。
- **Codex 首次目录信任与终端选择卡片（`0a88bb12`）：**
  - 扫描存活的 Codex 终端屏幕，将目录信任弹窗（如 `Do you trust the contents of this directory?`）与通用终端光标+底部确认栏选择弹窗转为 `kind: "question"`（`tool: "TerminalPrompt"`）交互卡片，展示原始问题与全部选项并通过光标+回车直接回复；Web 与 Apple 对 `TerminalPrompt` 隐藏「其他（自定义输入）」。
  - Windows 上优先调用原生 `codex.exe` 并自动解包 npm `codex.cmd` 包装脚本到内置 `codex.exe`。
- **iOS / macOS 网络错误细分、发送三态与草稿保护（`0a88bb12`）：**
  - `CoreError` 细分离线、无法连接服务、TLS 证书异常与结果待确认（超时/断连/408/504）；`ConversationStore` 引入 `.notSent` / `.uncertain` / `.acceptedSyncFailed` 三态与 `OptimisticMessage.accepted`。
  - 发送受理（202）后若后续刷新短暂失败，在 `WorkspaceStore.offline()` 重置中保留已受理的临时消息气泡，直至同步 `commit()` 观察到对应 `source_key` 才清除；iOS 与 macOS 提供行内重试（复用 `clientId` 防重复）与重新同步按钮；发送确认成功前不清空草稿，且在发送期间用户新输入的文字不会被清空覆盖（覆盖 iOS `ComposerView`、`PersonalGroupChat`、`FinanceTopicsView`、`JobViews`）。
- **只读 `nex todo` 与近期体验优化（`d484bdda`、`78dba274`、`74dda5c2`、`8ffd70e7` 等）：**
  - 新增只读 `nex todo` 命令与 MCP 工具供助手读取用户待办；拆分语音听写按住与免手扶底部栏、修复安卓长按断触并去掉连接中阻塞；优化新建会话排版、热力图单日统计跳转、移动端设备页宽度与待办页左侧返回导航，以及 Windows / Android / macOS 客户端自动更新稳定性。

## 发布前检查与 CI

- **静态检查：** `pnpm lint`（0 warning / 0 error）、`pnpm typecheck`、`pnpm i18n:check` 全部通过。
- **CI：** 发布提交 `6961baf6` 的 [CI 运行 47755001722](https://github.com/DarrenHoo-10/nex_bot/actions/runs/47755001722) 中 `typecheck + lint` 绿灯；`Kotlin tests + Android fixtures` 因 Maven Central 下载 `org.robolectric:nativeruntime-dist-compat:1.0.18` 返回临时 `429 Too Many Requests` 失败；`core tests` 2835/2837 通过，发现 2 处测试需同步（`bridge.test.ts:1590` 仍断言工作区信任弹窗为旧版 `"permission"`，以及 `74dda5c2` 引入的 `AgentDesktop.input.test.ts:1297` 未在测试中模拟 `desktop.platform = "android"`），已在发布后紧随本记录提交修复。

## Core 与数据库演练（Schema 84，无新迁移）

- **启动与回滚演练：** 7 个生产工作区数据库（主工作区 + 6 个账号工作区）分别以只读方式生成 SQLite `.backup` 副本，在 `sandbox-exec` 禁止联网环境下用 `main-6961baf6-20261207` 启动，全部保持 Schema 84（无新增表/列），`integrity_check` 均为 `ok`，`foreign_key_check` 错误为 0，连接器设置与待办日期不变；再用上一版 Core（`main-f8867107-20261207`）重新打开全部 7 个副本验证回滚兼容，完整性与外键检查均通过。
- **隔离候选 Core 验收：** 在空合成工作区上通过全部 6 项检查（5 个匿名 401 路由、工作树命名增删、时间线小时视图、文件接口校验、Schema 84 记忆 v2 表/列及 `/api/state` 正常）。
- **生产切换：** 在 7 个工作区均空闲时通过 Mac Air 上的 `nohup` 脱离进程完成切换。停服后创建并逐字节校验私有备份 `~/nexbot/backups/main-6961baf6-20261207-pre`。切换后 7 个工作区均位于 Schema 84，每工作区 12 组业务数据哈希、记忆插件配置值与 `config` 目录哈希与备份完全一致；本机与公网首页及全部 17 个静态资源逐字节一致；`/health` 返回 200，14 个匿名受保护接口返回 401。从 Windows 经公网复测 `/health` 200、匿名 `/api/state` 401。

## 安装包

| 平台 | 版本 | 大小 / SHA-256 | 核验结果 |
| --- | --- | --- | --- |
| Windows x64 | `0.9.83` | `154160078` / `c8e1103dd823922c45524683709f739411a03cb30edcdd18fa653e3723b14c9d` | 在推送提交 `6961baf6` 的干净工作树构建；内置 `herdr-core 0.1.21`、`tokendance-collector` 与新版执行器及客户端 UI 资源；打包客户端通过 `smoke-shell-login.mjs --account-workspaces` 全部 24 项多工作区隔离检查。安装程序暂未做 Authenticode 签名。 |
| Android | `0.2.82`（282） | `44424866` / `805bd7b521cac829b00a349de8b55ab27720e47f5cd3f7598ffab4e0a617ae5a` | `aapt2`（`versionName=0.2.82`、`versionCode=282`、`compileSdkVersion=36`）与 `apksigner` 校验通过（v2 签名，证书 SHA-256 `af012179efbcda655934c0a2400ad76a8ac32ac81598b4f4f3bd633b9073cb4b` 与 `0.2.81` 完全一致）；包内 29 个网页资源与构建产物逐字节一致。 |
| Mac（Apple 芯片） | `0.2.76`（79） | `130420479` / `c47d3347228fe4249cfb04b1689d75aa42e18ad77098c53d8d6fcdff53f33e3b` | 在 Mac 全新克隆构建并通过 `NexClientKit` 全部单元测试；`NexBot.app`（含内置 `node` 与 `tokendance-collector`）和 DMG 均通过 Developer ID 签名、两次 Apple 公证（`Accepted`）、stapler 票据和 Gatekeeper（`spctl`）验证。 |
| iPhone | `0.2.76`（79） | 正式包 `52475924` / `abd8835daafef113d9b8ccf5be8f6a696dce46ca9e74b9581f52c9e50a1944ac`；侧载包 `44097224` / `d2e1aeeff04342cfab6745195ef1e3176a1512123ee46c8aaa345eb4caaed764` | 正式 IPA 通过 Apple Distribution 签名、描述文件与 `appstore` 分发渠道检查并上传至 App Store Connect（Delivery UUID `7ac792e9-b2cc-48ac-aa8a-18f8284572fd`）；Apple 已处理为 `VALID`，已开放内测、关联公开测试组并提交外测审核（`WAITING_FOR_BETA_REVIEW`）。专用构建模拟器及全部临时构建目录已清理。 |

## 分发与官网核验

- **GitHub：** Pre-release `nexbot-v0.9.83-preview.1` 指向 `6961baf629a76efdec75888e15c48136b05103c8`，于 `2026-12-07T05:40:09Z`（北京时间 `2026-12-07 13:40:09`）发布；5 份安装包、`SHA256SUMS.txt`、`SOURCE_COMMIT.txt` 共 7 份资产的大小与 SHA-256 均与本地一致。
- **OSS 更新清单：** 写入前已私下备份旧清单 `nexbot-v0.9.82-preview.1`（`5648` 字节，SHA-256 `d3308582902617a1f74df85a6562e9b985d59ecfb12a9a2526ad44a98ab3a5f0`）至 `~/nexbot/backups/client-manifest-0983-6961baf6-pre/manifest.json`；`--dry-run` 预演通过后上传四端安装包并逐一读回核对 SHA-256，保留 Mac 公证标记、iPhone App Store 链接与 TestFlight 邀请链接。
- **公网更新与下载：** 经 `https://bot.nexorai.com.cn` 验证：Windows `0.9.82 → 0.9.83`、Android `0.2.81 → 0.2.82`、Mac `0.2.75 → 0.2.76`、iOS `0.2.75 → 0.2.76` 均返回新版本，当前版本均返回 `available: false`；四端实际下载后的字节数与 SHA-256 全部与清单一致。
- **官网首页与 README：** 在无头 Chrome 全新配置中核对 `https://bot.nexorai.com.cn/#platforms` 全部 4 张客户端卡片的版本号、下载链接、Mac「Apple 已公证」提示、iPhone「App Store 下载」与大陆区 TestFlight 链接及 `nexbot-v0.9.83-preview.1` 发布说明链接均准确无误；`README.md` 已在发版提交 `6961baf6` 同步更新。

## 未验证

- 未在实体 Android / iPhone 手机或独立 Windows 虚拟机上手动点击覆盖安装向导。
