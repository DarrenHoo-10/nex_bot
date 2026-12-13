# 三 Tab 主导航、NexAgent 审批独立弹窗与 0.9.92 四端发布验收（2026-12-13）

## 发布源

- 主分支构建提交：`da4844f2e2fbe2b1b381d5141cf37fe99b7d5d5c`（远端 `origin/main`，同步包含 `915e3d03` 三 Tab 主导航与 NexAgent 审批/提问独立弹窗、`e9647ac9` 版本与安装说明更新、`c9b82d16` README 更新、`e8604fd0` 顶栏居中修复、`78095c65` 与 `da4844f2` Apple 端 Swift 6 编译修复及冒烟脚本适配）。
- 推送前静默静态检查通过：`pnpm lint`（0 警告 0 错误）、`pnpm typecheck`、`pnpm i18n:check`（10 种语言目录有效）。
- 发布标签：`nexbot-v0.9.92-preview.1`。

## Core 与 Web UI 部署

- 使用 `node scripts/build-personal.mjs --core` 构建服务端与前端静态资源（47 个静态资源），首页 `index.html` SHA-256 为 `481b16e2dfd44376b8a4cb0444a830b05bb516ff8667a996911d9aff68a3e16b`。
- 预演：在 9 个工作区 SQLite `.backup` 副本上完成数据库结构迁移 `94 -> 95`（`workspace_memory_settings` 新增 `model_connection_id` 与 `fallback_connection_id` 可空列并回填）与旧版二进制回退重开预演，完整性检查均为 `ok`，外键错误为 `0`；随后在 `main-da4844f2-20261213` 上完成 `95 -> 95` 复演与独立候选服务合成数据校验（`/health` 200、未鉴权 401、WebSocket 鉴权 401/403/101、47 个静态资源一致）。
- 生产切换：静默确认 9 个工作区无活跃任务后，通过 Mac Air 上独立 `nohup` 进程私密备份 `data`、`config` 与 `run-core.py` 并逐字节核验，切换 `launchd` 服务 `gui/<uid>/cn.nexorai.nexbot-core` 至 `main-da4844f2-20261213`；全部 9 个工作区的 12 组业务数据哈希与备份完全一致，记忆插件地址校验通过，未触发自动回退。
- 公网复核：分别从 Mac Air 与 Windows 核验 `https://bot.nexorai.com.cn` 首页 HTML 与全部 47 个静态资源与本地构建逐字节一致，`/health` 返回 200，14 个未鉴权受保护接口均返回 401。

## 四端安装包核验

| 平台 | 版本 | 文件 | 字节 | SHA-256 |
| --- | --- | --- | ---: | --- |
| Windows x64 | 0.9.92 | `NexBot-0.9.92-x64-Client-Setup.exe` | 128,552,967 | `fcde44afa8343baff31a7841ffd5430e9dc2522b10c76a9aad31fc35d2bc48fd` |
| Android | 0.2.91（291） | `nexbot-0.2.91-debug.apk` | 17,343,324 | `2fe0e12bbb2a3df24c41b88a0a4b95589fa040de33a35353cf3aa72f1d184647` |
| Mac arm64 | 0.2.85（88） | `NexBot-0.2.85-mac-arm64.dmg` | 101,733,067 | `893f814fd01d18afe05f2ab5665e274a98f0c4769fe1e2b87086fafc4e1ed42c` |
| iPhone 侧载 | 0.2.85（88） | `NexBot-0.2.85-ios-unsigned.ipa` | 18,864,965 | `97f7637c594a00e192bd4c2b6d0e55483b6e2ad7147508958742286ada3d5691` |
| iPhone 分发 | 0.2.85（88） | `NexBot-0.2.85-ios-signed.ipa` | 27,388,704 | `6f880729c82c36a52b30bb6cfbd727ada5420310322840243c3414fc130aee94` |

- **Windows**：`pnpm package:client:win` 产出 `NexBot-0.9.92-x64-Client-Setup.exe`；对打包目录 `win-unpacked\NexBot Client.exe` 运行 `node scripts/smoke-shell-login.mjs --exe=... --account-workspaces`，全部 24 项隔离登录、本机控制、三 Tab 设置路径与多账号工作区隔离检查通过。Setup 尚无发布者签名。
- **Android**：使用 JDK 17（`azul-17.0.9`）与 Android SDK 36 执行 `./gradlew --no-daemon :app:assembleDebug`；`aapt2` 确认包名 `com.nexorai.nexbot.debug`、版本 `0.2.91`（`versionCode=291`），`apksigner` 确认测试签名证书 SHA-256 为 `af012179efbcda655934c0a2400ad76a8ac32ac81598b4f4f3bd633b9073cb4b`（与已发布的 `0.2.90` 一致）。
- **Mac / iOS**：在 Mac Air 独立临时目录全新克隆 `da4844f2`，按锁文件安装依赖并生成应用图标，使用新建专用模拟器完成 `release-preview.sh`（Mac Release、iOS 模拟器 Debug、iOS 真机 Release 与侧载 IPA）及 `release-signed.sh --no-upload`（Developer ID 签名与 Apple 公证 DMG、Apple Distribution 签名分发 IPA）。只读挂载 DMG 校验 `NexBot.app` 版本 `0.2.85`（88）、内嵌 `Executor/node`、`codesign --verify --deep --strict`、`xcrun stapler validate` 与 `spctl` 均通过；两份 IPA 均校验版本号 `0.2.85`（88）、Bundle ID `cn.nexorai.nexbot.ios` 与 `PrivacyInfo.xcprivacy`。专用模拟器与临时构建目录均已清理。

## 分发与官网核验

- **GitHub 预发布**：已创建 [`nexbot-v0.9.92-preview.1`](https://github.com/DarrenHoo-10/nex_bot/releases/tag/nexbot-v0.9.92-preview.1) 并指向提交 `da4844f2`，上传 5 个安装包、`SHA256SUMS.txt` 与 `SOURCE_COMMIT.txt` 共 7 个附件，核对全部远端附件大小与 SHA-256 摘要均与本地一致。
- **OSS 镜像与更新清单**：私密备份旧版清单至 `~/nexbot/backups/manifest-0992-pre.json`，先执行 `publish-client-update.mjs --dry-run` 预演核对，再正式上传四个更新包（保留历史 Windows 便携版 `0.9.51`）并逐个回读校验 SHA-256。
- **公网更新接口与下载核验**：通过 `https://bot.nexorai.com.cn/api/client/update` 验证旧版（Windows Setup `0.9.91`、Android `0.2.90`、Mac 与 iPhone `0.2.84`）均收到对应新版，当前版本均返回 `available: false`；完整下载接口返回的四个安装包，字节数与 SHA-256 全部一致。
- **官网与 README 核验**：在独立 Chrome 中打开 `https://bot.nexorai.com.cn` 并对照 `/api/client/downloads` 核验四端卡片显示版本（`0.9.92` / `0.2.91` / `0.2.85` / `0.2.85`）、下载链接与 GitHub 发布页链接；`README.md` 中的五项下载链接与发布说明链接已同步为 `nexbot-v0.9.92-preview.1`。
- **TestFlight**：构建 `88` 经 `xcrun altool --upload-package` 上传后 App Store Connect 处理返回 `VALID`，内部测试组状态 `IN_BETA_TESTING`，公开测试组已分配并提交外部审核（`WAITING_FOR_BETA_REVIEW`）。

## 验证边界

未在全新 Windows 系统完整执行 NSIS 安装向导，未在 Android 或 iPhone 真机执行覆盖安装，未运行 Apple 原生渲染 UI 测试，未提交 App Store 正式版审核。
