# 图片预览交互优化、「我的」去顶标题与 0.9.93 发布验收（Core / Windows / Android · 2026-12-14）

## 发布源

- 主分支构建提交：`084cc9a22e004a7c11115c6a697a305a7134cc5e`（远端 `origin/main`，包含 `9d931205` 移动端 NexAgent 目录顶栏堆叠与底部栏间距修复、`a80fe9e5` 全端图片预览长按菜单与底部居中切图、`1c3f1502` 全端「我的」页去顶部标题，以及 `084cc9a2` Windows `0.9.93` 与 Android `0.2.92` 版本号升级）。
- 本次按用户明确指定仅发布 **Core / Web UI、Windows 与 Android**；Mac 与 iPhone 保持最新已验证的 [`0.2.85`（`nexbot-v0.9.92-preview.1`）](https://github.com/DarrenHoo-10/nex_bot/releases/tag/nexbot-v0.9.92-preview.1)。
- 推送前静默静态检查通过：`pnpm lint`（0 警告 0 错误）、`pnpm typecheck`、`pnpm i18n:check`（10 种语言目录有效）。
- 发布标签：`nexbot-v0.9.93-preview.1`。

## Core 与 Web UI 部署

- 使用 `node scripts/build-personal.mjs --core` 构建服务端与前端静态资源（47 个静态资源），首页 `index.html` SHA-256 为 `46063b8da092903183711cb6834e5ba0fcc1d6634846609ac926ce6e997fe117`；增量包 `core-084cc9a2.tgz` SHA-256 为 `fc3c4d0eaa788b643ce94f80527426a6613f4b6d0847ee8ca27f476fce9a69b8`。
- 预演：本次无新增数据库迁移（结构版本维持 `95 -> 95`）；在 Mac Air 独立候选服务完成合成数据校验（`/health` 200、未鉴权 401、WebSocket 鉴权 401/403/101、47 个静态资源与新增 `image-lightbox-pager` / `image-lightbox-sheet` / `me-window-bar` 样式核验），并在全部 9 个工作区的 SQLite `.backup` 副本上完成启停与旧版回退预演（完整性 `ok`、外键错误 `0`）。
- 生产切换：确认 9 个工作区均无活跃任务后，通过 Mac Air 上独立 `nohup` 进程私密备份 `data`、`config` 与 `run-core.py` 并逐字节核验，切换 `launchd` 服务 `gui/<uid>/cn.nexorai.nexbot-core` 至 `main-084cc9a2-20261214`；全部 9 个工作区 12 组业务数据哈希与备份完全一致，记忆插件地址校验通过，未触发自动回退。
- 公网复核：分别从 Mac Air 与 Windows 核验 `https://bot.nexorai.com.cn` 首页 HTML 与全部 47 个静态资源与本地构建逐字节一致，`/health` 返回 200，14 个未鉴权受保护接口均返回 401。

## 安装包核验

| 平台 | 版本 | 文件 | 字节 | SHA-256 | 状态 |
| --- | --- | --- | ---: | --- | --- |
| Windows x64 | 0.9.93 | `NexBot-0.9.93-x64-Client-Setup.exe` | 128,553,679 | `c18d472e6456747932499b2feb8ed4206040a63c0ed5a39b58fe6946355cbd12` | 本次发布 |
| Android | 0.2.92（292） | `nexbot-0.2.92-debug.apk` | 17,153,399 | `4128dd5758f2786fc3d393025ca6db1a6d31d8bbb1ca9795cad9b44502e4bf8a` | 本次发布 |
| Mac arm64 | 0.2.85（88） | `NexBot-0.2.85-mac-arm64.dmg` | 101,733,067 | `893f814fd01d18afe05f2ab5665e274a98f0c4769fe1e2b87086fafc4e1ed42c` | 沿用 `0.9.92` |
| iPhone | 0.2.85（88） | `NexBot-0.2.85-ios-unsigned.ipa` | 18,864,965 | `97f7637c594a00e192bd4c2b6d0e55483b6e2ad7147508958742286ada3d5691` | 沿用 `0.9.92` |

- **Windows**：`pnpm package:client:win` 产出 `NexBot-0.9.93-x64-Client-Setup.exe`；对打包目录 `win-unpacked\NexBot Client.exe` 运行 `node scripts/smoke-shell-login.mjs --exe=... --account-workspaces`，全部 24 项隔离登录、本机控制、设置与多账号工作区隔离检查通过。`Get-AuthenticodeSignature` 确认 Setup 尚无发布者签名（`NotSigned`）。
- **Android**：使用 JDK 17（`azul-17.0.9`）与 Android SDK 36 执行 `./gradlew --no-daemon :app:assembleDebug`；`aapt2` 确认包名 `com.nexorai.nexbot.debug`、版本 `0.2.92`（`versionCode=292`），`apksigner` 确认测试签名证书 SHA-256 为 `af012179efbcda655934c0a2400ad76a8ac32ac81598b4f4f3bd633b9073cb4b`（与已发布的 `0.2.91` 一致）。

## 分发与官网核验

- **GitHub 预发布**：已创建 [`nexbot-v0.9.93-preview.1`](https://github.com/DarrenHoo-10/nex_bot/releases/tag/nexbot-v0.9.93-preview.1) 并指向提交 `084cc9a22e004a7c11115c6a697a305a7134cc5e`，上传 Windows / Android 安装包、`SHA256SUMS.txt` 与 `SOURCE_COMMIT.txt` 共 4 个附件，核对全部远端附件大小与 SHA-256 摘要均与本地一致。
- **OSS 镜像与更新清单**：私密备份旧版清单至 `~/nexbot/backups/manifest-0993-pre.json`，先执行 `publish-client-update.mjs --dry-run` 预演确认仅更新 `windows-setup`（`0.9.93`）与 `android`（`0.2.92`）、完整保留 Mac / iOS（`0.2.85`）及历史 Windows 便携版（`0.9.51`），随后正式上传并读回校验通过。等待 Core 刷新清单缓存后验证：
  - `/api/client/update?platform=windows&version=0.9.92&format=nsis` 返回 `0.9.93`，当前版本 `0.9.93` 返回无更新；实际下载安装包字节（`128,553,679`）与 SHA-256 一致。
  - `/api/client/update?platform=android&version=0.2.91` 返回 `0.2.92`，当前版本 `0.2.92` 返回无更新；实际下载安装包字节（`17,153,399`）与 SHA-256 一致。
  - Mac / iOS 更新接口保持返回 `0.2.85`（`nexbot-v0.9.92-preview.1`），当前版本 `0.2.85` 返回无更新。
- **官网与 README 核验**：在独立无头 Chrome 中打开 `https://bot.nexorai.com.cn/#platforms` 并对照 `/api/client/downloads` 核验四端卡片显示版本（`0.9.93` / `0.2.92` / `0.2.85` / `0.2.85`）、实际下载链接、安装说明、签名提示与发布说明链接（`nexbot-v0.9.93-preview.1`）；`README.md` 已同步更新 Windows / Android 下载链接与校验文件链接，并保留 Mac / iPhone 的 `0.2.85` 链接。

## 验证边界

未在全新 Windows 系统完整执行 NSIS 安装向导，未在 Android 真机执行覆盖安装；本次按需求未重新构建与发布 Mac 与 iOS 端。
