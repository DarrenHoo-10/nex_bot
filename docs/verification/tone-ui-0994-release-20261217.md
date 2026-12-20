# Tone 界面改版、统一记忆与 0.9.94 四端发布验收（2026-12-17）

## 发布源

- 主分支构建提交：`26aca010c05d5ed62220332969593c7b0c658261`（远端 `origin/main`）。相对已发布的 `0.9.93`（`084cc9a2`）新增：
  - Web 与 Apple 的 Tone 视觉改版两轮，包括侧栏 Bot / Agent 切换、计划卡、提问卡、参考资料卡与操作画面，以及 MiSans 与 Inter 字体；
  - 统一记忆池与 LLM Wiki 知识库（迁移 96）；
  - 待办附件（迁移 97）；
  - 主 Bot 与 Agent 会话关联、Agent 区关注与调度（迁移 98、99）；
  - 手机号、Google、Apple 注册登录代码；
  - 四端版本号升级。
- 四端一起发布：Windows `0.9.94`、Android `0.2.93`（293）、Mac 与 iPhone `0.2.87`（91）。
- 推送前只跑了 pre-push 静态检查（lint、类型检查、多语言目录）。推送后 CI 的失败已在 `ce3e43ce` 修复。仍未通过的 `tool-catalog` 预算、bridge、session-ledger 等用例在合并前的 main 上同样失败。
- 发布标签：`nexbot-v0.9.94-preview.1`。

## Core 与 Web UI 部署

- 构建与增量包：
  - 在 Mac Air 上用 `node scripts/build-personal.mjs --core` 构建，共 110 个静态资源；
  - 首页 `index.html` 的 SHA-256 为 `c39e3f0246c8da654e746e8848fc006270b5be76d3484dc7473de2f9e9cb276f`；
  - 增量包 `core-26aca010.tgz` 的 SHA-256 为 `580ee15603198f50c7cc4d6afdbda0e194351310ef99e113a22361c4a3bc0f56`。
- 候选服务：在独立候选 Core 上用合成数据检查，结构版本为 99，结果如下：
  - `/health` 返回 200；
  - 未登录访问 `/api/state`、`/api/memory/items`、`/api/memory/library/books` 均返回 401；
  - 主工作区 `workspaceAdmin` 为 true，次工作区为 false；
  - `POST /api/memory/items/create` 新建项目记忆后，`?project=` 能列出该条；
  - `POST /api/memory/library/create-book` 能新建知识库；
  - 110 个静态资源逐字节一致；
  - WebSocket 鉴权依次返回 401、403、101。
- 迁移预演：在全部 10 个工作区（`data/core.db` 与 9 个 `account-workspaces`）的 SQLite `.backup` 副本上启动新版，结果如下：
  - 结构版本从 95 升到 99，完整性 `ok`，外键错误为 0；
  - 每个库新增 15 张表（`workspace_memories`、FTS5 `workspace_memory_search` 及 5 张影子表、`workspace_memory_versions`、`kb_books`、`kb_links`、`todo_attachments`、`bot_projects`、`bot_cli_sessions`、`bot_cli_dispatches`、`cli_session_attention`）；
  - 旧版二进制仍能打开迁移后的库，连接器设置未变；
  - `task_recall` 的减少来自启动时的常规裁剪，0.9.93 的预演也有同样现象。
- 生产切换：
  - 第一次尝试一直停在空闲检查：另一个账号工作区有一条排队消息（`cli_agent_outbox`，`delivery='queue'`），属于已停止的会话，从 12-16 排队至今。
  - 线上未作任何改动（没有生成备份，Core 进程未变）。按用户决定，只按 id 精确豁免这一条且仅在其仍为 `queue`/`pending` 时豁免，其他检查不变，然后重新部署。
  - 部署由 `nohup` 独立进程执行：私密备份 `data`、`config` 与 `run-core.py` 并逐字节核对，然后把 `launchd` 服务 `gui/<uid>/cn.nexorai.nexbot-core` 切到 `main-26aca010-20261217`。
  - 10 个工作区的 13 组业务数据（含 `memory_vectors` 与 outbox）哈希与备份完全一致。那条排队消息原样保留。记忆插件地址一致，未触发自动回退。
- 公网复核：分别从 Mac Air 与 Windows 核对 `https://bot.nexorai.com.cn`，结果如下：
  - 首页 HTML 与 110 个静态资源与本地构建逐字节一致；
  - `/health` 返回 200；
  - 16 个未登录的受保护接口均返回 401。
- 注册登录：生产环境未配置 `NEX_CORE_USER_SERVICE_SECRET`，`loginMethods` 只返回 `password`。用户中心尚未部署对应版本（`/v1/nexbot/providers` 返回 404），所以线上登录方式不变。

## 安装包核验

| 平台 | 版本 | 文件 | 字节 | SHA-256 |
| --- | --- | --- | ---: | --- |
| Windows x64 | 0.9.94 | `NexBot-0.9.94-x64-Client-Setup.exe` | 133,394,663 | `057c942bb6b3f782bcb49f0396974fa5d4d75b9344ac3af3a902c2f0129ec128` |
| Android | 0.2.93（293） | `nexbot-0.2.93-debug.apk` | 22,100,622 | `53b8e4ca368c4117539fec1296e7d176a925588f83c6a231d5ca32e51c100676` |
| Mac arm64 | 0.2.87（91） | `NexBot-0.2.87-mac-arm64.dmg` | 118,362,134 | `9c803dfec9bc726bc13681f1d88e531daf0b6bd7bca864f1ef15236928264c3d` |
| iPhone（签名） | 0.2.87（91） | `NexBot-0.2.87-ios-signed.ipa` | 45,041,924 | `b9f84d33aa4dd2cfa3f09c28baf60f0852f11a3c0cda374cacd0b7f75de5e2fb` |
| iPhone（无签名） | 0.2.87（91） | `NexBot-0.2.87-ios-unsigned.ipa` | 35,293,807 | `d9485e81d78c4323c78f14db6bb878be43673366e4e57f746bdef59614a967cd` |

- **Windows**：
  - `pnpm package:client:win` 产出 Setup，安装包内 798 个载荷文件与 `win-unpacked` 逐个一致。
  - 对从安装包解出的 `NexBot Client.exe` 运行 `node scripts/smoke-shell-login.mjs --exe=... --account-workspaces`，24 项隔离登录、本机控制、设置与多账号工作区检查全部通过。冒烟脚本已改用新版侧栏的 `.side-switch` 与 `.workspace-account-settings`，随本记录提交。
  - `Get-AuthenticodeSignature` 显示 Setup 尚无发布者签名（`NotSigned`）。
- **Android**：
  - 用 JDK 17 与 Android SDK 36 执行 `./gradlew --no-daemon :app:assembleDebug`。
  - 包名为 `com.nexorai.nexbot.debug`，版本 `0.2.93`（`versionCode=293`），APK v2 签名有效。
  - 签名证书 SHA-256 为 `af012179efbcda655934c0a2400ad76a8ac32ac81598b4f4f3bd633b9073cb4b`，与已发布的 `0.2.92` 相同。
  - 内置 121 个网页资源与本次构建一致，并包含 `tone-layer`、内置字体、计划卡、参考资料卡、提问卡与 Agent 画面的样式；旧 `data-na-skin` 已移除。
- **Mac 与 iPhone 预览构建**：
  - 在 Mac Air 上全新克隆推送后的提交，执行 `corepack pnpm install --frozen-lockfile` 与 `node scripts/build-nexbot-icons.mjs`。
  - 用 `scripts/fetch-apple-fonts.mjs` 取字体：MiSans VF 来自小米官方压缩包，Inter 4.1 来自 rsms/inter 发布页，两者都按固定 SHA-256 校验。
  - 用专用模拟器（`xcrun simctl create`，构建后已删除）执行 `release-preview.sh`。
  - 校验结果：
    - 两端版本都是 `0.2.87`（91），包 ID 为 `cn.nexorai.nexbot.mac` / `.ios`；
    - 可执行文件与构建产物逐字节一致；
    - 二进制里有 `AskCardsView`、`MessageReferencesView`、`AppAppearance` 等界面标记，Mac 另有 `SidebarModeSwitch`、`ToneRequestKeyMonitor`；
    - 包内 `MiSansVF.ttf`、`InterVariable.ttf`、`Inter-OFL.txt` 与取到的文件逐字节一致；
    - Mac 内置采集器修订号为 `e0c52325917e3d855e42223babaec8c6d1178ed7-1a7381c1d2c5db10`。
- **正式签名构建**：
  - 第一次 iOS 归档失败：App ID 已开通 Sign In with Apple（注册登录需要），Apple 因此把原 App Store 描述文件「NexBot iOS App Store」标为 `INVALID`，Mac 本地的旧文件也不含 `com.apple.developer.applesignin`。
  - 先核对旧描述文件绑定的唯一一张 Apple Distribution 证书与 Mac 钥匙串中的签名身份相同。然后通过 App Store Connect API 以同名、同证书重建描述文件（新 UUID `a83d7fdd-8dd2-46c0-93ae-d8e28aa3f620`，`ACTIVE`，到期 2027-12-02），旧本地文件移入暂存目录备份，然后重跑。
  - Mac：`release-signed.sh --mac-only` 产出的 DMG 只含 arm64，已经过 Apple 公证（两份公证记录均为 `Accepted`）。应用与 DMG 都已装订票据，`spctl` 放行。应用、内置 node 与采集器都由 Developer ID Application 签名，带 hardened runtime 与时间戳。
  - iOS：`release-signed.sh --ios-only --no-upload` 产出 Apple Distribution 签名 IPA，渠道为 `appstore`，没有 `get-task-allow`，描述文件不含设备列表。build 91 已用 `altool` 上传到 App Store Connect。
  - 字体使用预览构建时取到的同一份文件，签名包内再次核对哈希一致。
- **体积**：MiSans VF 约 20 MB。Mac DMG 从 0.2.86 的 102 MB 增至 118 MB，无签名 IPA 从 18 MB 增至 35 MB。

## 分发与官网核验

- **TestFlight**：build 91 处理完成（`VALID`），内部测试状态为 `IN_BETA_TESTING`。已加入内部组与公开链接组，填写了中文更新说明，并提交外部测试审核，当前状态为 `WAITING_FOR_BETA_REVIEW`。
- **GitHub 预发布**：已创建 [`nexbot-v0.9.94-preview.1`](https://github.com/DarrenHoo-10/nex_bot/releases/tag/nexbot-v0.9.94-preview.1)，指向 `26aca010c05d5ed62220332969593c7b0c658261`。上传了 5 个安装包、`SHA256SUMS.txt` 与 `SOURCE_COMMIT.txt`，共 7 个附件。远端附件的大小与 GitHub SHA-256 摘要都与本地一致。
- **OSS 镜像与更新清单**：
  - 旧清单（`nexbot-apple-v0.2.86-preview.1`，3,034 字节）私密备份到 `~/nexbot/backups/client-manifest-0994-26aca010-pre/manifest.json`。
  - 先用 `publish-client-update.mjs --dry-run` 预演，确认只更新 `windows-setup`、`android`、`mac`、`ios` 四项，其他条目（含历史 Windows 便携版）原样保留。
  - 然后正式上传 4 个安装包并读回校验，线上清单与预演结果完全一致。
- **更新接口与下载**：分别从 Mac Air 与 Windows 核对，结果如下：
  - `/api/client/update` 对 Windows `0.9.93`（`format=nsis`）、Android `0.2.92`、Mac `0.2.86`、iOS `0.2.86` 都提供新版本，对 `0.9.94` / `0.2.93` / `0.2.87` 都返回无更新；
  - 实际下载的四个安装包，字节数与 SHA-256 与清单一致（Windows 与 Mac 从 OSS 下载，Android 与 iOS 经 Core 下载）。
- **官网与 README**：
  - 在独立无头 Chrome 中打开 `https://bot.nexorai.com.cn/#platforms`，对照 `/api/client/downloads` 核对四张平台卡片：版本分别为 `0.9.94` / `0.2.93` / `0.2.87` / `0.2.87`；下载链接、安装说明、签名提示正确；iPhone 的 TestFlight 与 App Store 两个入口正确；发布说明链接指向 `nexbot-v0.9.94-preview.1`。
  - `README.md` 的四端下载链接、校验文件与发布说明链接已改为同一个标签。

## 验证边界

- 未在全新 Windows 系统上走完整的 NSIS 安装向导，也未在 Android 或 iPhone 真机上做覆盖安装。Mac 与 iPhone 新界面只在编译与包内容层面核对过，未做真机交互验收。
- 手机号、Google、Apple 注册登录：Core 代码已上线，但生产未配置 `NEX_CORE_USER_SERVICE_SECRET`，用户中心也未部署对应版本，所以线上没有开放，也没有做真机验证。iOS 已带上 Sign In with Apple 权限，暂时不会显示入口。
- 推送前只做了静态检查。`swift test` 中 `CliAgentStreamTests.testPingAndSilenceTimeout`、`CliAgentsTests.testClassicRunningTurnPromotesOneReplyOrMovesItOutOfChat`、`CliAgentsTests.testHTTPStatusWordingWithoutServerText` 三项失败，合并前的 main（`e8920c00`）上同样失败。
- Mac 上还留着另一会话预备但从未部署的 `releases/main-6ab71643-20261216` 与 `staging-unified-memory-6ab71643`，本次未使用。
