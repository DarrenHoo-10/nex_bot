# NexAgent 设置侧栏、工作树命名、设备/配额优化与记忆 v2 · 0.9.82 四端发布

2026 年 12 月 7 日（北京时间）发布。Core、网页和四端安装包均来自已推送至 `main` 的提交 `f8867107`。[发布页](https://github.com/DarrenHoo-10/nex_bot/releases/tag/nexbot-v0.9.82-preview.1) · [官网下载](https://bot.nexorai.com.cn/#platforms)

本版包含（自 `0.9.81` / `9585ebdd` 以来）：

- **NexAgent 设置导航对齐（`630b72c4`）：**
  - Windows / Web 在 NexAgent 界面点击「设置」（账号菜单或时间线模型设置）时不再卸载 `CliAgentsWorkspace`，左侧保留 NexAgent 会话列表、皮肤、可拖拽栏宽与实时连接；在设置页状态下点击左侧任意会话、`新建会话` 或 `时间线` 直接退出设置并切到目标视图，点击顶部「返回 NexAgent」回到原页面。
  - Android 窄屏下设置页全屏显示，硬件返回键由 `AgentDesktop` 统一接管，按「设置详情 → 设置列表 → 返回 NexAgent」逐级回退，不再误触发最小化。
  - macOS 继续使用独立设置窗口保持主窗口 NexAgent 侧栏不变；iOS 修复从时间线页跳转「设置摘要模型」时布尔导航与路径导航混用导致的栈冲突。
- **工作树自定义命名与最近使用排序（`186a0781`）：** 新建工作树支持自定义名称（留空自动生成 `工作树-xxxxxx`），创建后自动写入常用工作树；「常用工作树」不再绑定目录选择器，仅展示自定义命名工作树并按 `last_used_at DESC` 倒序排列（后端 + Web + Apple）。
- **设备页优化、取消本机控制暂停与 macOS 内存口径修复（`9ba49a93`、`530e8fbd`、`186a0781`）：** 设备列表改为每张卡片独占一行、固定排序并隐藏离线设备；取消「暂停本机控制」（登录即启用本机控制，退出登录停止）；修复 macOS 内存占用计算口径（基于 `/usr/bin/vm_stat` 扣除可回收文件缓存，与活动监视器一致）；修复设备名中 Windows 后紧跟版本号（如 `Win11`）的平台识别。
- **配额浮层与 Git 卡片 UI 优化（`186a0781`）：** 配额浮层进度条改为等宽对齐，重置倒计时仅在鼠标悬浮/键盘聚焦时显示；Git 工作区卡片首行展示当前会话所属设备名称与在线/离线状态（Web + Apple）。
- **NexAgent 稳定性修复（`7436e391`、`91e226c2`）：** 修复 Claude Code 启动确认/跳过权限弹窗卡住、本地媒体下载与消息时序错位；会话摘要单次调用超时从 30 秒提升到 60 秒。
- **记忆 v2 第 1–3 步（`de477be4`、`e2caff00`、`4a2bfc52`、`44b0d595`、`2b53636b`、`d4d39e00`、`ef2e49e9`）：** 记忆归类与受限类别/群聊隔离、存量记忆一次性重新归类与主题去重、记忆健康检查与待办告警、NexAgent 决定入记忆以及 Hindsight 只读桥接。
- **文档清理（`9105ca29`）：** 清理未引用的演示录屏与截图并压缩原生端大图。

## 发布前检查与 CI

- **静态检查：** `pnpm lint`（0 warning / 0 error）、`pnpm typecheck`、`pnpm i18n:check` 全部通过。
- **CI：** 发布提交 `f8867107` 的 [CI 运行 47671368830](https://github.com/DarrenHoo-10/nex_bot/actions/runs/47671368830) 全部通过（`typecheck + lint`、`core tests`、`Kotlin tests + Android fixtures` 均绿灯，包含新增的 NexAgent 设置导航、工作树命名排序、设备遥测与记忆 v2 测试）。

## Core 与数据库迁移（80 → 84）

- **迁移演练：** 6 个生产工作区数据库分别以只读方式生成 SQLite `.backup` 副本，在 `sandbox-exec` 禁止联网的环境下用 `main-f8867107-20261207` 启动，全部平滑升级至 Schema 84（新增表 `cli_memory_state`、`memory_alerts`、`topic_pairs_judged`，`assistant_memories` / `assistant_topics` 新增列），`integrity_check` 均为 `ok`，`foreign_key_check` 错误为 0，原有列、连接器设置和待办日期不变；再用上一版 Core（`main-9585ebdd-20261206`）重新打开全部 6 个已迁移副本验证回滚兼容，完整性与外键检查均通过。
- **隔离候选 Core 验收：** 在空合成工作区上通过全部 6 项检查：匿名 401（5 项）、工作树命名增删、时间线小时视图、文件接口校验、Schema 84 记忆 v2 新表/新列以及 `/api/state` 正常。
- **生产切换：** 在 6 个工作区均空闲时通过 Mac Air 上的 `nohup` 脱离进程完成切换。停服后创建并逐字节校验私有备份 `~/nexbot/backups/main-f8867107-20261207-pre`。切换后 6 个工作区均位于 Schema 84，每工作区 12 组业务数据哈希、记忆插件配置值与 `config` 目录哈希与备份完全一致；本机与公网首页及全部 17 个静态资源逐字节一致；`/health` 返回 200，14 个匿名受保护接口返回 401。从 Windows 经公网复测 `/health` 200、匿名 `/api/state` 401。

## 安装包

| 平台 | 版本 | 大小 / SHA-256 | 核验结果 |
| --- | --- | --- | --- |
| Windows x64 | `0.9.82` | `154150339` / `573877a83bdf5c8ed97bc47d9198977485aa3c47b8675bb0909c1078f23bfeca` | 在推送提交 `f8867107` 的干净工作树构建；内置 `herdr-core 0.1.21`、`tokendance-collector` 与新版执行器（含 `vm_stat` 口径修复）及 34 个客户端 UI 资源；打包客户端通过 `smoke-shell-login.mjs --account-workspaces` 全部 24 项多工作区隔离检查。安装程序暂未做 Authenticode 签名。 |
| Android | `0.2.81`（281） | `44420690` / `170adab6042ea9ac25ac72d54db8434a3c2abd1bfb0100ad31e9dbf1df7e3411` | `aapt2` 与 `apksigner` 校验通过（v2 签名，证书 SHA-256 `af012179efbcda655934c0a2400ad76a8ac32ac81598b4f4f3bd633b9073cb4b` 与 `0.2.80` 完全一致）；包内 29 个网页资源与构建产物逐字节一致。 |
| Mac（Apple 芯片） | `0.2.75`（78） | `129949960` / `09c0e3bf39f220f85f18ec03e5a07f41bc5549d88cdedf08dd7eac21467dca27` | 在 Mac 全新克隆构建；`NexBot.app`（含内置 `node` 与 `tokendance-collector`）和 DMG 均通过 Developer ID 签名、两次 Apple 公证（`Accepted`）、stapler 票据和 Gatekeeper（`spctl`）验证。 |
| iPhone | `0.2.75`（78） | 正式包 `52313228` / `ef45232aea8b544e7f8792f9d05a54faae6d06309e180c6796bc59af3f12d17e`；侧载包 `44008171` / `f99cd8d307039aa6a341315e6998bb5ba757f04d3fe1503c6cfc584356e397ad` | 正式 IPA 通过 Apple Distribution 签名、描述文件与 `appstore` 分发渠道检查并上传至 App Store Connect（Delivery UUID `a86eb480-a140-49c4-850d-a1d4c300378f`）；Apple 已处理为 `VALID`，已开放内测、关联公开链接组并提交外测审核（`WAITING_FOR_BETA_REVIEW`），已写入中文测试内容。专用构建模拟器及全部临时构建目录已清理。 |

## 分发与官网核验

- **GitHub：** Pre-release `nexbot-v0.9.82-preview.1` 指向 `f886710799c1b3f2df912d232b5c811ba2f7bcb8`，于 `2026-12-06T16:56:39Z`（北京时间 `2026-12-07 00:56:39`）发布；5 份安装包、`SHA256SUMS.txt`、`SOURCE_COMMIT.txt` 共 7 份资产的大小与 SHA-256 均与本地一致。
- **OSS 更新清单：** 写入前已私下备份旧清单 `nexbot-v0.9.81-preview.1`（`4288` 字节，SHA-256 `757b312512132b7482831fa4316482fd0651133a2d0529a40e4531cd28fe049d`）至 `~/nexbot/backups/client-manifest-0982-f8867107-pre/manifest.json`；`--dry-run` 预演通过后上传四端安装包并逐一读回核对 SHA-256，保留 Mac 公证标记、iPhone App Store 链接与 TestFlight 邀请链接。
- **公网更新与下载：** 经 `https://bot.nexorai.com.cn` 验证：Windows `0.9.81 → 0.9.82`、Android `0.2.80 → 0.2.81`、Mac `0.2.74 → 0.2.75`、iOS `0.2.74 → 0.2.75` 均返回新版本，当前版本均返回 `available: false`；四端实际下载后的字节数与 SHA-256 全部与清单一致。
- **官网首页与 README：** 在无头 Chrome 全新配置中核对 `https://bot.nexorai.com.cn/#platforms` 全部 4 张客户端卡片的版本号、下载链接、Mac「Apple 已公证」提示、iPhone「App Store 下载」与大陆区 TestFlight 链接及 `nexbot-v0.9.82-preview.1` 发布说明链接均准确无误；`README.md` 已在发版提交 `f8867107` 同步更新。

## 未验证

- 未在实体 Android / iPhone 手机或独立 Windows 虚拟机上手动点击覆盖安装向导。
- 记忆 v2 的存量记忆重新归类（`classes-v1` / `dedupe-v1`）与记忆健康告警将在生产 Core 后台周期内逐步执行，未在本次发布窗口等待全量后台整理结束。
