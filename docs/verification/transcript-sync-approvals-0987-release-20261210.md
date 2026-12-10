# NexAgent 规范 `(epoch, seq, removeIds)` 消息同步重构与串行逐步审批 · 0.9.87 四端发布记录（2026-12-10）

2026 年 12 月 10 日（北京时间）发布。Core、网页、GitHub 预发布及四端安装包全部来自已推送至 `main` 的同一提交 `893f17c547765bd1816d3f98e9ea53c4a143d434`。[发布页](https://github.com/DarrenHoo-10/nex_bot/releases/tag/nexbot-v0.9.87-preview.1) · [官网下载](https://bot.nexorai.com.cn/#platforms)

| 平台 | 版本 | 安装包 | SHA-256 |
| --- | --- | --- | --- |
| Windows x64 | 0.9.87 | `NexBot-0.9.87-x64-Client-Setup.exe`（154,177,631 字节） | `bb9b402d…6cab` |
| Android 8.0+ | 0.2.86（286） | `nexbot-0.2.86-debug.apk`（44,434,290 字节） | `89a4849a…489c` |
| Mac（Apple 芯片） | 0.2.80（83） | `NexBot-0.2.80-mac-arm64.dmg`（129,833,656 字节） | `2ee1752e…8407` |
| iPhone | 0.2.80（83） | `NexBot-0.2.80-ios-unsigned.ipa`（44,213,189 字节）/ `NexBot-0.2.80-ios-signed.ipa`（52,648,141 字节） | `f3424252…cecf` / `49281aa2…3fd0` |

本版包含（自 `0.9.86` / `46b53643` 以来）：

- **NexAgent 消息线彻底根治：规范 `(epoch, seq, removeIds)` 事件流同步架构（`d9acc4b6`、`893f17c5`）：**
  - 共享协议与客户端模型新增单调正整数 `seq`、代际 `epoch` 与原子删除列表 `removeIds`，Web 与 Apple 客户端订阅携带 `sync: 2` 声明能力。
  - 四套运行工具全部按原生单调序号生成确定性 `seq`：Antigravity（`step_index`）、ZCode（`message.sequence`，同时解除 `page()` 误截断为 40 条并新增 `lastSequence` / `readAfter`）、Claude / Codex JSONL（文件字节偏移且 `tool_result` 保持原 `tool_use` 的 `seq`）、Codex App DB（`COALESCE(rollout_ordinal, rowid)`）；Antigravity `CANCELED` 规划响应正确映射为失败工具并补发 `aborted` 中断标记，消除中断后永久卡在 `...`。
  - Device Bridge 废除 200 条文本回看与盲 `reset: true` 覆盖，替换为水位线账本与增量 `SessionStreamDiff`（`session-ledger.ts`）：实时临时 overlay 严格锚定在发送前水位线 `baseUnit` 槽位，实时态收敛到落盘态通过同 `epoch` 的原子 `removeIds + items` 完成，彻底根除首条消息瞬移末尾与后续轮次被截断。
  - Core SQLite 新增 **Migration 88**（`cli_agent_items` 增加 `seq`、`epoch` 列及 `(session_key, seq, ts)` 索引）；Hub 缓存读写严格按 `(seq, ts, rowid)` 排序，拒绝过期 `epoch` 并支持区间重叠更新；Stream 对 `sync: 2` 客户端直通 `removeIds`、对旧客户端自动降级为权威 `reset: true` 快照。
  - Web / Windows / Android（`transcript.ts`、`TranscriptView.tsx`）与 Mac / iOS（`CliAgentLogic.swift`、`CliAgentsModel.swift`）同步接入规范 `(epoch, seq, removeIds)` 归约器。
- **全端审批与提问卡片重做（跨 Harness 去重 + 串行队列 + 逐步问答）：**
  - 合并 Antigravity `Optional free-form answer to: ...` 伴随自由文本字段并正确路由自定义输入，隐藏严格枚举的冗余「其他」项，按 `toolCallId` / `elicitationId` 去重。
  - 修复 Claude Hook 全工具权限、Codex Daemon `(home, rpcId)`、Codex 提问与 ScreenPrompts 跨通道重复弹卡（答题后 2.5s 冷却与互斥）。
  - 四端待审卡片改为严格串行队列（一次仅展示一张，带 `待审 1 / N` 徽标），多题卡片单选后自动进入下一题并保留「上一题」按钮随时回改。

## 静态检查与 CI

- 提交推送前静态检查（`pnpm lint`、`pnpm typecheck`、`pnpm i18n:check`）全部通过；15 组（323 项）核心变更回归测试在本地隔离环境全部通过。
- [CI 运行 48360278528](https://github.com/DarrenHoo-10/nex_bot/actions/runs/48360278528)（`893f17c5`）：`typecheck + lint`、`Kotlin tests + Android fixtures` 及全部服务端核心测试通过；仅 `src/personal/cli-agents/stream.test.ts` 中 3 处旧断言未包含新增的 `sync: 2` 字段，已在随后的验证记录提交中同步修正并通过本地验证。

## Core（`main-893f17c5-20261210`，Schema 87 → 88）

- Mac Air 全新克隆构建；隔离候选 Core QA 全部 6 项检查通过（含 Migration 88 的 `cli_agent_items.seq` 与 `epoch` 列校验）。
- 8 个生产工作区数据库的 `.backup` 副本在无网沙箱内完成 Migration 87 → 88 迁移与旧版二进制（`main-46b53643-20261209`）重开回滚演练（`oldBinaryCompatible: true`，`foreignKeyErrors: 0`，`connectorSettingsUnchanged: true`）。
- 等待活跃任务归零后通过 detached 进程切流：切换前逐字节私密备份并校验（`main-893f17c5-20261210-pre`，`backupVerified: true`），切换后 8 个工作区全部升级至 Schema 88 且 12 组业务数据哈希零变化（`businessHashesUnchanged: true`），公网首页与 17 个静态资源逐字节一致（`htmlIdentical: true`），`/health` 200，14 个受保护接口匿名访问 401。

## 客户端

- **Windows：** 从最终发布的 `NexBot-0.9.87-x64-Client-Setup.exe` 切出 7z 负载（偏移 186,407，共 153,991,224 字节），核对 `NexBot Client.exe` 版本为 `0.9.87`（ProductVersion `0.9.87.0`）；切出的客户端在隔离目录通过 `node scripts/smoke-shell-login.mjs --account-workspaces` 全部 24 项检查。
- **Android：** `aapt2 dump badging` 确认 `com.nexorai.nexbot.debug`、`versionCode=286`、`versionName=0.2.86`、`targetSdkVersion=36`；`apksigner verify` 确认签名证书 SHA-256 为 `af012179…cb4b`，与已发布的 `0.2.85` 一致。
- **Mac / iPhone：** 在 Mac Air 临时全新克隆 `893f17c5` 构建，预览构建（含 Swift 单元测试）使用专用模拟器且构建后已删除，全部临时构建目录已清理。正式 Mac DMG 与 `NexBot.app` 通过 Developer ID 签名、Apple 公证（`Accepted`）、stapler 与 Gatekeeper 校验，内置 Node 与 `tokendance-collector` 均为 `arm64` 且带 hardened runtime 与时间戳签名；正式 iOS IPA 通过 Apple Distribution 签名、`appstore` 渠道校验，已上传 App Store Connect（Build 83，Delivery UUID `3a190d88-ee11-4b5a-b1bf-24bab048ef18`，处理状态 `VALID`），已分配至公开 TestFlight 组并提交外部测试审核（`WAITING_FOR_BETA_REVIEW`）。

## 发布与线上核对

- GitHub 预发布 `nexbot-v0.9.87-preview.1` 指向 `893f17c5`（发布时间 `2026-12-09T17:43:24Z`），7 个上传资产字节数与 SHA-256 与本地一致。
- OSS 镜像与客户端更新清单：发布前将 `0.9.86` 清单私密备份至 `~/nexbot/backups/client-manifest-0987-893f17c5-pre/manifest.json`（5,943 字节，`709ddd88…cc08`）；先 `--dry-run` 演练再发布，线上清单与演练结果一致。
- 公网 `/api/client/update` 与 `/api/client/downloads`：四端旧版本（`0.9.86` / `0.2.85` / `0.2.79`）均返回新版本，当前版本不再收到更新；从公网实际下载的四个安装包字节数与 SHA-256 全部匹配清单。
- 官网首页（Mac Air 无头 Chrome 访问 `https://bot.nexorai.com.cn/#platforms`）：四个平台卡片的版本号、文件名、下载链接、Mac「Apple 已公证」说明、iPhone App Store + 国区 TestFlight 链接及 `nexbot-v0.9.87-preview.1` 发布说明链接均与线上产物一致。
- `README.md` 下载表、版本说明与校验文件链接已在 `54ec6644` 中同步更新并核对一致。

## 未验证

- 未在实体 Android / iPhone 手机或独立 Windows 虚拟机上执行手动覆盖安装。
- TestFlight 外部测试审核结果待 Apple 审核完成。
