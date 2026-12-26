# Android 0.2.117 增量预览版发布验收（2026-12-26）

从已推送的 `dev` 提交 `bb6d31cb5` 切出 `release/android-v0.2.117`，升级 Android 版本至 `0.2.117 (317)` 并基于已推送提交 `8b0ebf2b751d1f048722f00bbd1c9803f45f2b69` 构建与发布。[GitHub 预览版与校验文件](https://github.com/DarrenHoo-10/nex_bot/releases/tag/nexbot-v0.9.118-preview.2)。Windows（`0.9.118`）、Mac（`0.2.108`）、iPhone（`0.2.108`）与 Linux 节点（`0.1.4`）均沿用各自最新已验证版本；Core 与 Web UI 已于同日 `release-core-7f2acece-20261226` 部署上线。

## 发布内容

- 统一邮箱优先登录（含密码显隐切换）、手机短信验证码切换、Google / Apple 浏览器登录与「去注册」/隐私政策入口（`6c091e75b`）。
- APK 内置 `src/personal/` 最新 Web 工作区与登录页产物（共 167 项资源，含 `assets/workspace/index.html`）。

## 安装包

| 平台 | 版本 | 文件 | 字节 | SHA-256 |
| --- | --- | --- | ---: | --- |
| Android 8.0+ | 0.2.117（317） | `nexbot-0.2.117-debug.apk` | 18,904,675 | `0c5dc9c812921ff5186da022e3d0f0cdcbcd1f996d825340145334f28d543d26` |

## 验收结果

1. **静态检查**：`release/android-v0.2.117` 推送前 pre-push 静态检查通过（`oxlint --deny-warnings .` 0 warnings / 0 errors、`tsc -b && tsc -p tsconfig.server.json`、`pnpm i18n:check`）。
2. **干净构建与产物校验**：在独立干净 worktree 检出 `8b0ebf2b751d1f048722f00bbd1c9803f45f2b69`，使用 JDK 17（Azul 17.0.9）与 Android SDK 36 执行 `:core:test :app:assembleDebug` 成功。
   - `aapt2 dump badging` 确认：`package='com.nexorai.nexbot.debug'`、`versionCode='317'`、`versionName='0.2.117'`、`minSdkVersion='26'`、`targetSdkVersion='36'`、`application-label='NexBot'`。
   - `apksigner verify --print-certs` 确认签名证书 SHA-256 为 `af012179efbcda655934c0a2400ad76a8ac32ac81598b4f4f3bd633b9073cb4b`，与已发布 `0.2.116` 完全一致，支持无损覆盖安装。
   - 校验 APK 内 `assets/workspace/` 共 167 个文件，`assets/workspace/index.html` 存在。
   - 排查 `:app:testDebugUnitTest`：`ScreenRenderTest` 中全部新增登录页用例通过，既有清理重试用例经隔离诊断确认点击「重试清理」实际立即生效（`attempts: 1 -> 2`、`hasPendingCleanupRetry: false`、`error: null`），超时系 Compose 虚拟时钟快进导致；`RepositoryTest` 中 3 项为历史纯 JVM 环境下 `android.util.Log.d` 未 mock 导致的既有失败。
3. **GitHub 分发**：创建预发布 `nexbot-v0.9.118-preview.2` 并上传 `nexbot-0.2.117-debug.apk`、`SHA256SUMS.txt`、`SOURCE_COMMIT.txt`，核对 GitHub 返回的大小（`18,904,675`）与摘要（`sha256:0c5dc9c8...`）与本地文件完全一致。
4. **OSS 镜像、应用内更新与官网主页**：
   - 在 Mac Air 私有备份旧清单至 `~/nexbot/backups/manifest-pre-android-02117-20261226.json`，执行 `scripts/publish-client-update.mjs --dry-run` 确认仅更新 `android` 条目并保留 `windows` / `windows-setup` / `mac` / `ios` / `linux-x64` 无损，随后正式上传回读校验并更新 `nexbot/releases/manifest.json`，清理 Mac 临时目录。
   - 待 Core 自动刷新清单后，公网核对 `https://bot.nexorai.com.cn/api/client/downloads`（官网主页数据源）：Android 显示 `0.2.117` 与新下载入口，Windows（`0.9.118`）、Mac（`0.2.108`）、iOS（`0.2.108`）保持原版无损。
   - 公网核对 `/api/client/update?platform=android&version=0.2.116` 返回 `available: true`、`version: "0.2.117"`；`version=0.2.117` 返回 `available: false`。
   - 实际从 `https://bot.nexorai.com.cn/api/client/installer/android/nexbot-0.2.117-debug.apk` 下载完整 APK，大小 `18,904,675` 字节、SHA-256 `0c5dc9c812921ff5186da022e3d0f0cdcbcd1f996d825340145334f28d543d26` 与清单完全一致。

## 验证边界

- 本次仅发布 Android 增量包，未重打 Windows / Mac / iOS 安装包。
- 未在实体 Android 手机上执行真机覆盖安装及完整登录/注册端到端操作；`RepositoryTest` 纯 JVM 环境下 3 项既有 `android.util.Log` 失败未在本轮修改。
