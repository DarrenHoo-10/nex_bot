# NexAgent 实时流式解码 TPS（P50 / 均值 / P99）、引用渲染与统计看板优化 · 0.9.70 四端、生产 Core 与 TokenDance 联合发布记录（2026-11-29）

构建来源提交：
- **NexBot**：已推送到 `main` 的 `f19e68eb990feff51f422d8db9f21d4d109e4969`（生产 Core / Web UI、Windows、Android、Mac 与 iPhone 全部严格构建自同一提交）。[GitHub 预览版](https://github.com/DarrenHoo-10/nex_bot/releases/tag/nexbot-v0.9.70-preview.1) · [官网下载](https://bot.nexorai.com.cn/#platforms)
- **TokenDance**：已推送到 `main` 的 `733e2c76a47b2241a934035a3b412e622dbb620b`（线上版本 `/opt/token-dance/releases/20261129T140823Z-main-733e2c7`）。

## 安装包清单

| 平台 | 版本 | 文件名 | 大小（字节） | SHA-256 |
| --- | --- | --- | ---: | --- |
| Windows x64 | `0.9.70` | `NexBot-0.9.70-x64-Client-Setup.exe` | 153,937,738 | `aa8ee7f375e4bec84b673e892c5f8423a86db1d7671945d50ddeb8db26da0c7b` |
| Android 8.0+ | `0.2.68 (268)` | `nexbot-0.2.68-debug.apk` | 44,290,005 | `de143a7b983f4e3ab5b0bedf5b190c688e97979a664533df133f0a34bbfec2bd` |
| Mac（Apple 芯片） | `0.2.63 (65)` | `NexBot-0.2.63-mac-arm64.dmg` | 145,721,418 | `a2b7a90a512d060810d61c34a38d8ddc67ee564e05cb724a66e996fa87a1bac0` |
| iPhone（iOS 17+，未签名） | `0.2.63 (65)` | `NexBot-0.2.63-ios-unsigned.ipa` | 41,820,356 | `f067be9d53accf62dbd968957fcfde4b5e4fd47a5d7b4fed2f214b6e8e95e67a` |

## 发布范围（自 0.9.69 / 0.2.67 / 0.2.62 以来）

- **TokenDance 服务端与采集引擎（`733e2c76`）**：
  - 协议 v2 新增正交事件 `model_timing_recorded` 与 `activity.decode_duration_ms` / `activity.ttft_ms`（仅更新 TPS/TTFT 分布，不重复计入 Token/费用/请求数）。
  - 新增迁移 `0023_tps_distribution.sql`：在 `telemetry_model_metrics` 增加单一业务 JSON 列 `tps_distribution_json` 并同步 `bound_telemetry_model_metrics` 视图。
  - Go 服务端新增 60 桶可合并直方图（`TPSDistribution`），所有 Nex 统计接口返回默认中位数 `value`/`p50` 及 `mean`/`p99`。
  - Rust 采集器新增 `NexbotTimingStrategy` 监听 `~/.nexbot/stream-metrics/*.jsonl`，`ZcodeStrategy` 动态提取原生 `first_token_at` / `completed_at` / `duration_ms` / `time_to_first_token_ms`，本地聚合优先使用 `decode_duration_ms`。
- **NexBot 执行器、Core 与全端 UI（`f19e68eb`）**：
  - 电脑端内置无感本地环回 SSE 观测器（`stream-observer.ts`）并串联现有代理与 `NO_PROXY`，拦截 Claude Code / Codex（API 通道）并直连 AGY / ZCode 增量流，经 `bridge.ts` → `hub.ts`（纯内存态无 SQLite 写放大）向全端实时推送解码 TPS / TTFT。
  - 输入框 TPS 维持原有外观不变，移除历史跨块估算与修复未减 `baselineTokens` 问题：流式生成时显示真实实时解码 TPS，空闲时展示已验证中位数 P50。
  - 统计页（Web `StatsDashboard.tsx` / `StatsTrajectoryCharts.tsx` 与 Apple `AgentStatsView.swift`）新增 TPS 中位数（P50）主值、`均值 / 中位 / P99` 分布栏、TPS 趋势图 P50–P99 区间带与 P99 虚线、模型效率表与 Agent 卡片分位展示。
  - 同期包含：热力图置顶与纯 Token 色阶视觉升级、趋势图仅悬浮/拖动时显示点位提示、顶栏画布统一与上下文 3D 试管卡片整理、皮肤选择器对齐与「Claude 玩宠」命名、Claude `<!-- reply -->` 与 Antigravity `@[Quote]`（`<ADDITIONAL_METADATA>` 还原）毛玻璃引用卡片全端兼容。

## 构建与校验证据

1. **TokenDance 测试与首尔生产部署（`733e2c76`）**：
   - 本地运行全部 Go 单测（`domain`、`worker`、`migrate`、`protocol`、`protocol/v2`、`httpapi`、`analytics`、`auth`、`device` 全部 PASS，含 `TestEligibleStreamingTPS` 与 `TestTPSDistributionQuantilesAndMerge`）及 Rust 测试（`collector-service` 261、`protocol` 5、`uploader` 12，共 278 项 0 失败）。
   - 首尔生产发布前通过 `token-dance-checkproviders`（对象存储与 SMTP TLS/认证通过，未发送邮件），完成全库备份 `/var/backups/token-dance/20261129-140835/database.sql`（772 MB），`token-dance-migrate` 成功应用迁移 `0023`，原子切换 `/opt/token-dance/current` 并重启 `token-dance-api` 与 `token-dance-worker`（未修改或重启 nginx）；本机 `127.0.0.1:8130/readyz` 与公网 `https://www.nexorai.com.cn/token-dance/readyz` 均返回 HTTP 200 `ready`。
   - TokenDance GitHub Actions：`server-ci`（run `46270960721`）、`web-ci`（`46270960708`）、`secret-scan`（`46270960682`）与 `cross-platform-packaging` 的 macOS x64/arm64、Windows 及 `windows-tests` 均通过；`release-manifest` 存在 MySQL 集成测试 `runner_test.go:193` 旧硬编码迁移数（期望 20、实得 22），`linux-collector-tests` 存在既有预存失败项 `platform::tests::protocol_identity_matches_rustc_target`。
2. **NexBot 静态检查与 CI（`f19e68eb`）**：
   - 推送前合并树全部通过 `oxlint --deny-warnings .`（0 warning / 0 error，1770 文件）、`tsc -b`、`tsc -p tsconfig.server.json` 与 `node scripts/generate-locale.mjs --check`（10 种语言 3,686 条目有效）。
   - GitHub Actions：`Docker image`（run `46271462489`）通过；`CI`（run `46271462621`）`typecheck + lint` 通过，`core tests` 发布文档提交时仍在运行，`Kotlin tests + Android fixtures` 仅含既有的无关失败项。
3. **生产 Core 与 Web UI 部署（`mac-air`，Schema 64）**：
   - 基于 `f19e68eb` 构建 `core`/`ui` 覆盖包并暂存至 `~/nexbot/releases/main-f19e68eb-20261129`。
   - `verify-candidate.mjs` 在隔离候选 Core 核验 `/health` 200、6 项未鉴权接口 401、WebSocket 鉴权、16 项静态资源逐字节匹配（含 `na-kpi-tps-dist`），并对全部 6 个生产工作区数据库 `.backup` 副本完成启动预演（全部 `integrity=ok`、`fkErrors=0`、业务表内容哈希 100% 一致）。
   - 脱离进程 `deploy-core.py` 备份至 `~/nexbot/backups/main-f19e68eb-20261129-pre` 并校验备份哈希后完成切换重启（`EXIT_CODE=0`）；全部 6 个工作区业务数据哈希前后一致，本机与公网 `https://bot.nexorai.com.cn` 全部 16 项静态资源逐字节匹配。
4. **Windows `0.9.70`**：以本地 Cargo 编译并缓存 `tokendance-collector.exe`（`733e2c76`），执行 `pnpm package:client:win` 生成 `NexBot-0.9.70-x64-Client-Setup.exe`；对 `win-unpacked/NexBot Client.exe` 运行 `node scripts/smoke-shell-login.mjs --exe=...`，全部 20/20 项冒烟用例通过。
5. **Android `0.2.68 (268)`**：本机 JDK 17（`azul-17.0.9`）+ Android SDK 36 执行 `./gradlew --no-daemon :app:assembleDebug`；`aapt2` 核验 `com.nexorai.nexbot.debug` `0.2.68 (268)`（`targetSdkVersion=36`）；`apksigner verify --print-certs` 验证通过，证书 SHA-256 `af012179efbcda655934c0a2400ad76a8ac32ac81598b4f4f3bd633b9073cb4b` 与历次发布一致。
6. **Mac / iPhone `0.2.63 (65)`**：在 `mac-air` 全新临时目录克隆 `f19e68eb`，执行 `corepack pnpm install --frozen-lockfile`、`node scripts/build-nexbot-icons.mjs`、`NexClientKit` `swift test`、创建独立模拟器 `NexBot-Release-0263-f19e68eb` 执行 `RENDER_TESTS=false bash apps/apple/scripts/release-preview.sh`。核验 DMG（`com.nexbot.mac` `0.2.63 (65)`、`codesign --verify --deep --strict`、可执行 `Executor/node`、`SKILL.md` 与 `hooks.json`）与 IPA（`com.nexbot.ios` `0.2.63 (65)`、无 `_CodeSignature`）；确认临时目录与独立模拟器均已清理删除。
7. **GitHub 预发布、OSS 镜像、在线更新与主页核验**：
   - 备份原 OSS 清单至 `~/nexbot/backups/main-f19e68eb-20261129-pre/client-manifest.json`，经 `mirror-oss.py`（先 `--dry-run` 再 `--apply`）上传全部 4 个安装包并校验 SHA-256，更新共享清单 `nexbot-v0.9.70-preview.1`。
   - 创建并核对 GitHub 预发布 `nexbot-v0.9.70-preview.1`（目标提交 `f19e68eb`）全部 6 个附件的大小与 SHA-256 摘要，与本地产物完全一致。
   - 本机执行 `verify-live-updates.mjs` 核验公网 `https://bot.nexorai.com.cn`：`/health` 200、6 个未鉴权接口 401；`/api/client/downloads` 与主页 [HomePage.tsx](../../src/personal/HomePage.tsx) 及 [README.md](../../README.md) 版本与下载链接完全一致；`/api/client/update` 对旧版本（`0.9.69` / `0.2.67` / `0.2.62` / `0.2.62`）正确下发新版，当前版本均返回 `available: false`；完整下载全部 4 个下发安装包，字节数与 SHA-256 均与上表完全一致。

## 验证限制

- 未在真实物理 Android 手机、iPhone 或全新 Windows 机器上做人工安装与 GUI 交互点检。
- Apple 构建使用 `RENDER_TESTS=false` 跳过 UI 渲染截图测试。
- Windows 安装包尚无商业代码签名，Mac DMG 为临时签名未公证，Android APK 使用调试签名。
- 新的流式解码 TPS 中位数/均值/P99 分位值将在客户端升级并采集带 `decode_duration_ms` 的新对话流后逐步累积填充；历史无直方图桶的时间段自动回退展示原有口径。
