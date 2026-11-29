# NexAgent 统一用量统计看板（TPS / 缓存命中率 / 配额监控）与多皮肤视觉升级 · 0.9.68 四端、生产 Core 与 TokenDance 联合发布记录（2026-11-29）

构建来源提交：
- **NexBot**：已推送到 `main` 的 `7197fff14c8ddd4da229e7c1201ed7c401f9416f`（生产 Core / Web UI、Windows、Android、Mac 与 iPhone 全部严格构建自同一提交）。[GitHub 预览版](https://github.com/DarrenHoo-10/nex_bot/releases/tag/nexbot-v0.9.68-preview.1) · [官网下载](https://bot.nexorai.com.cn/#platforms)
- **TokenDance**：已推送到 `main` 的 `3e544539557a6243a60fbb28306972e7385b317d`（线上版本 `/opt/token-dance/releases/20261129T041438Z-main-3e54453`）。

## 安装包清单

| 平台 | 版本 | 文件名 | 大小（字节） | SHA-256 |
| --- | --- | --- | ---: | --- |
| Windows x64 | `0.9.68` | `NexBot-0.9.68-x64-Client-Setup.exe` | 149,312,488 | `b7e64d39cef919dffcade01c131cb8efc8dca7ca43f17141178faf4b7b790880` |
| Android 8.0+ | `0.2.66 (266)` | `nexbot-0.2.66-debug.apk` | 44,242,409 | `4db0883ffb5c0a4777267ca48e8a6ebfe178c522b59008f1882007a30d29c1aa` |
| Mac（Apple 芯片） | `0.2.61 (63)` | `NexBot-0.2.61-mac-arm64.dmg` | 118,617,338 | `601739e4cea0ec67c593d14d5242b232c9fd0d7455d04852dbe40acdeb9cf859` |
| iPhone（iOS 17+，未签名） | `0.2.61 (63)` | `NexBot-0.2.61-ios-unsigned.ipa` | 40,971,938 | `d33fcc6d45944ba63e1d1df38f3c611e00292555102b500a4c5c9ba6d3d32737` |

## 发布范围（自 0.9.67 / 0.2.65 / 0.2.60 以来）

- **TokenDance 服务端与采集引擎（`3e54453`）**：
  - 新增数据库迁移 `0022_nex_integration_tps_quotas.sql`：`users.nex_user_id` 唯一索引接入 Nex 统一账号系统；模型聚合表补齐配对 `tps_eligible_output_tokens` / `tps_eligible_duration_ms` / `tps_pair_known_count`；新增 `device_quota_snapshots` 表与线性配额消耗速率 / 耗尽 ETA 预测计算。
  - 新增 HMAC-SHA256 S2S 内部接口 `/api/internal/nex/{summary,calendar,hourly-distribution,filter-options,breakdowns/*,trends/tokens,skills,quotas,collector-bootstrap}` 以及采集端 Antigravity 全量适配器、TPS 上报、配额探针、归属让权机制与无头 v3 sidecar 入口。
  - 线上完成历史账号 `nex_user_id` 刷数：`darrenadmin`（`914495f05b92a43b136a0cfa71dc463e` ↔ `usr_67ddfc63e2606f5be1d3f84d82` / `darrenhoomessi`）与 `guoguilin`（`205f1f7c6876fef2701342141890e50a` ↔ `usr_670411b145998b117ffb07a590` / `dancer_uss9`）。
- **NexBot Core & Web / Windows / Android / Mac / iPhone 全端（`7197fff1`）**：
  - Core 新增 `/api/cli-agents/stats/{overview,models,skills,quotas}` BFF 代理与 30 秒缓存、设备 `installationId` 关联与 sidecar 采集器集成。
  - NexAgent 全端新增统一统计看板（`StatsDashboard.tsx` / `AgentStatsView.swift`）：支持 `今日` / `7 天` / `30 天` / `90 天` 与按设备筛选，突出输出速度 (TPS) 与缓存命中率、活跃热力图、24 小时分布、模型与 Agent 趋势/效率表、配额消耗与耗尽预测、Skill 排行。
  - NexAgent 全端视觉升级与 4 套明暗双态皮肤（`prism` 棱镜黑曜默认、`studio` 翡翠工作室、`amber` 暖金工坊、`cobalt` 深海钴蓝，持久化于 `nexagent.skin`），在侧栏目录工具栏一键切换。

## 构建与校验证据

1. **TokenDance 测试、生产部署与刷数验证（首尔）**：
   - 基于 `origin/main` 合并树运行全部 Go 测试（`migrate`、`httpapi`、`worker`、`domain`、`analytics`、`auth`、`device` 全部 PASS）与 Rust 测试（`collector-service` 261、`protocol` 5、`uploader` 12，共 278 项 0 失败）。
   - 生产发布前通过 `token-dance-checkproviders` 并完成全库备份 `/var/backups/token-dance/20261129-041614/database.sql`（804,035,383 字节），`token-dance-migrate` 成功应用迁移 `0022`，切换 `/opt/token-dance/current` 并重启 `token-dance-api` 与 `token-dance-worker`（未重启或修改 nginx），本机 `127.0.0.1:8130/readyz` 与公网 `https://www.nexorai.com.cn/token-dance/readyz` 均返回 200。
   - 在首尔与 Mac Air 配置共享 32 字节 HMAC S2S 密钥；刷数后从 Mac Air 实发签名请求验证：`darrenadmin` 30 天返回 HTTP 200（`totalTokens=8,610,718,686`，`cacheHitRate=0.982`），`guoguilin` 返回 HTTP 200。
2. **NexBot 静态检查与 CI**：
   - 推送前合并树全部通过 `pnpm lint`（0 warning / 0 error）、`pnpm typecheck`、`pnpm check:contrast` 与 `pnpm i18n:check`（10 种语言 3,686 条目有效）。
   - GitHub Actions：`Docker image`（run `46224433021`）通过；`CI`（run `46224432985`）`typecheck + lint` 通过，`core tests` 在发布记录提交时仍在运行中（`Kotlin tests + Android fixtures` 仅存在既有预存的 `ChatScreenTest.kt` 失败，本次未改动 Kotlin 源码）。
3. **生产 Core 与 Web UI 部署（`mac-air`，Schema 62）**：
   - 基于 `7197fff1` 构建 `core`/`ui` 覆盖包并暂存至 `~/nexbot/releases/main-7197fff1-20261129`。
   - `verify-candidate.mjs` 在隔离候选 Core 核验 `/health` 200、未鉴权 `/api/state`/`/api/cli-agents`/`/api/cli-agents/teams`/`/api/cli-agents/team-settings`/`/api/cli-agents/stats/overview` 均 401、鉴权 `/api/cli-agents/stats/overview` 200、WebSocket 鉴权、16 项静态资源逐字节匹配（含 `na-stats-head`），并对全部 6 个生产工作区数据库 `.backup` 副本完成启动预演（全部 `integrity=ok`、`fkErrors=0`、业务与工作台表内容哈希 100% 一致）。
   - 脱离进程 `deploy-core.py` 备份至 `~/nexbot/backups/main-7197fff1-20261129-pre` 并核验备份哈希后完成切换重启（`EXIT_CODE=0`）；全部 6 个工作区业务数据哈希前后一致，本机与公网 `https://bot.nexorai.com.cn` 全部 16 项静态资源逐字节匹配。
4. **Windows `0.9.68`**：本机 `pnpm package:client:win` 构建 `NexBot-0.9.68-x64-Client-Setup.exe`；对 `win-unpacked/NexBot Client.exe` 运行 `node scripts/smoke-shell-login.mjs --exe=...`，全部 20/20 项冒烟用例通过。
5. **Android `0.2.66 (266)`**：本机 JDK 17（`azul-17.0.9`）+ Android SDK 36 执行 `./gradlew --no-daemon :app:assembleDebug`；`aapt2` 核验 `com.nexorai.nexbot.debug` `0.2.66 (266)`（`minSdkVersion=26`、`targetSdkVersion=36`）；`apksigner verify --print-certs` 验证通过，证书 SHA-256 `af012179efbcda655934c0a2400ad76a8ac32ac81598b4f4f3bd633b9073cb4b` 与历次发布一致。
6. **Mac / iPhone `0.2.61 (63)`**：在 `mac-air` 全新临时目录克隆 `7197fff1`，执行 `corepack pnpm install --frozen-lockfile`、`node scripts/build-nexbot-icons.mjs`、`NexClientKit` `swift test`、创建独立模拟器 `NexBot-Release-0261-7197fff1` 执行 `RENDER_TESTS=false bash apps/apple/scripts/release-preview.sh`。核验 DMG（`com.nexbot.mac` `0.2.61 (63)`、`codesign --verify --deep --strict`、可执行 `Executor/node`、`SKILL.md` 与 `hooks.json`）与 IPA（`com.nexbot.ios` `0.2.61 (63)`、无 `_CodeSignature`）；确认构建后临时目录与独立模拟器均已清理删除。
7. **GitHub 预发布、OSS 镜像、在线更新与主页核验**：
   - 创建并核对 GitHub 预发布 `nexbot-v0.9.68-preview.1` 全部 6 个附件的大小与 SHA-256 摘要，与本地产物完全一致。
   - 备份原 OSS 清单至 `~/nexbot/backups/main-7197fff1-20261129-pre/client-manifest.json`，经 `mirror-oss.py`（先 `--dry-run` 再 `--apply`）上传全部 4 个安装包并校验 SHA-256，更新共享清单。
   - 本机执行 `verify-live-updates.mjs` 核验公网 `https://bot.nexorai.com.cn`：`/health` 200、5 个未鉴权接口 401；`/api/client/downloads` 与主页 [HomePage.tsx](../../src/personal/HomePage.tsx) 及 [README.md](../../README.md) 版本与下载链接完全一致；`/api/client/update` 对旧版本（`0.9.67` / `0.2.65` / `0.2.60` / `0.2.60`）正确下发新版，当前版本均返回 `available: false`；完整下载全部 4 个下发安装包，字节数与 SHA-256 均与上表完全一致。

## 验证限制

- 未在真实物理 Android 手机、iPhone 或全新 Windows 机器上做人工安装与 GUI 交互点检。
- Apple 构建使用 `RENDER_TESTS=false` 跳过 UI 渲染截图测试。
- Windows 安装包尚无商业代码签名，Mac DMG 为临时签名未公证，Android APK 使用调试签名。
- 历史数据中 TPS 字段将在采集器升级并上报带 `duration_ms` 的新请求后开始逐步填充。
