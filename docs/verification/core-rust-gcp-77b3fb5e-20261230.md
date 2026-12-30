# Rust Core 子会话首屏未折叠与协作列表批量化修复上线验收（2026-12-30）

## 变更范围与发布基线

- **源提交（`dev`）**：`77b3fb5e954b3f853f9f0d687a7a8ce79e977643`（[PR #265](https://github.com/DarrenHoo-10/nex_bot/pull/265)，源提交 `f0cca96ef`）
- **发布分支**：`release/core-rust-gcp-77b3fb5e-20261230`
- **问题现象**：打开 Agent 会话列表后，多个协作子会话（含原始 `[NexAgent] The lead assig...` 标题）短暂平铺在「未读」顶层，延迟一段时间后才折叠到主会话下。
- **四项根因与修复**：
  1. **Rust Core `team_settle_start` 未落库 `cli_agent_workbench` 父子关系与任务标题**：补齐 `PgWrite::team_attach_worker_workbench`（防环、不复活已删主/子会话，走正常 `PgWrite` 守卫与 `legacy_seq`），并在 `team_sweep` 新增 `PgWrite::team_repair_worker_workbenches` 自动修复历史遗留子会话（无需 DDL 迁移）。
  2. **Rust Core `GET /api/cli-agents` 与 WS `sub.list` 均缺 `teams` 快照**：`GET /api/cli-agents` 补回 `"teams": runs`，WS `sub.list` 在下发 `list`/`attention` 之前先推 `workbench` 与 `{"type":"cli.team","runs":runs}`，消除现有四端客户端首屏 `runs=[]` 再发起二次兜底 HTTP 请求的竞态窗口。
  3. **`GET /api/cli-agents/teams` N+1 查询风暴**：`core-store` 新增批量聚合查询 `team_views_batch`（3–4 条批量 SQL 取代 78 个 run × 4 条 = 313 次串行往返），生产库全量 78 runs / 254 workers 只读实测总耗时 **`53.1 ms`**。
  4. **前端与 Apple 本地目录缓存未保存 `workbench`/`teams`**：Web/Windows/Android（`src/personal/cli-agents/transcript-cache.ts`、`use-workbench.ts`）与 Apple（`NexClientKit/CliAgents/*`）扩展 `StoredDirectory`，冷启即可直接水合折叠态与任务标题。
- **发布范围**：服务端专项部署到 `gcp-tw`（Rust Core + Web UI）。不重打四端客户端安装包，继续沿用线上已验证版本（Windows `0.9.120`、Android `0.2.119`、Mac `0.2.109`、iOS `0.2.109`）；因为修复 1–3 在服务端即完成 `cli_agent_workbench` 自动回填、`GET /api/cli-agents` 内联 `teams` 以及 WS 首帧前置下发 `workbench`/`cli.team`，线上存量客户端无需发包即可直接消除延迟折叠。

---

## 构建产物与校验摘要

Linux x86_64 二进制在 `mac-air` 以 `cargo zigbuild --release --target x86_64-unknown-linux-gnu.2.39 --features core-service/local-compose,core-edge/local-compose` 交叉编译，Web UI 以 `node scripts/build-personal.mjs --core` 构建：

| 产物 | 部署路径（`gcp-tw`） | SHA-256 |
| --- | --- | --- |
| `core-service` (`77b3fb5e9`) | `/srv/nexbot-rust/release-77b3fb5e/bin/core-service` | `2120da300ff06a39a5adcad77c353f819ee5cfc97b84ff6ea94ab5caf2588bf2` |
| `core-edge` (`77b3fb5e9`) | `/srv/nexbot-rust/release-77b3fb5e/bin/core-edge` | `b31ba2e754cf51a217fac456387c26ec390e1c54e32b22ccd0e5d483f19dd35d` |
| `core-admin` (`77b3fb5e9`) | `/srv/nexbot-rust/release-77b3fb5e/bin/core-admin` | `ff1066a27aebfb2f04c3c463391ab43cbc15f253f4240cbd63ad36f8020f2af2` |
| Web UI `index.html` | `/srv/nexbot-rust/ui/index.html` | `1ea2b62e40a56602b5ee9234018e39692b8fc16b6327a552f27bcef24dc5974a` |
| Web UI `assets/index-BSjxWY5P.js` | `/srv/nexbot-rust/ui/assets/index-BSjxWY5P.js` | `4ec363a50810e0302cb379d67d0c7d249983058cdac96b2b400e7737c7831cee` |
| Web UI `brand/favicon.png` | `/srv/nexbot-rust/ui/brand/favicon.png` | `24cab8fb39c09a20136e1b88cdd498e3a4fe08726513b768d0543554fbc9bd36` |
| Web UI `brand/favicon-dark.png` | `/srv/nexbot-rust/ui/brand/favicon-dark.png` | `0cccb4b5c95687cd60a3e292973d28322989bfaf47b23ab30e94c63eca5ceb37` |
| Web UI `brand/apple-touch-icon.png` | `/srv/nexbot-rust/ui/brand/apple-touch-icon.png` | `ba2619e99cc191d10a19cc09c6e941400fb37eb6c042e8043705e3124d77bcf9` |

---

## 切换前备份、平滑切换与自动修复实测

1. **切前冷备与零活跃任务确认**：
   - 执行 `/srv/nexbot-rust/bin/backup-pg.sh` 生成冷备 `/srv/nexbot-rust/backups/pg-20261230-111234/`（`190M` + `21M` + `roles.sql` `8.2K`），同步保留 `/srv/nexbot-rust/ui-pre-77b3fb5e`。
   - 两座生产库切前确认 `app.task_runs` 活跃数 `0`、`app.cli_agent_ops(status='sent')` 数 `0`；本次发布无新增数据库 DDL 迁移。
2. **后台脱离脚本平滑切换（`11:13:14Z`–`11:13:32Z`）**：
   - 执行 `nohup /srv/nexbot-rust/bin/switch-77b3fb5e.sh`，停服后 `All leases cleared after 0s`，切换 `/srv/nexbot-rust/current -> /srv/nexbot-rust/release-77b3fb5e` 与 `/srv/nexbot-rust/ui`，`Service healthy after 2s (leases: 6e89=2, 72e2=1)`，`SWITCH_OK=1`。
3. **生产库子会话自动修复实测（`nexbot_6e89ba2f571b4470a18563ba770a515a`）**：
   - 切前：`app.cli_team_workers` 共 254 条，其中 184 条旧 Node Core 工人为 `kind='worker', has_parent=t`，但 **39 条** Rust Core 工人误落库为 `kind='main', has_parent=f`，另 17 条为已删行，14 条从未启动会话（`session_key=''`）。
   - 切后（首轮 `team_sweep` 自动触发 `team_repair_worker_workbenches`）：
     - 全部 **223 条**未删且有 `session_key` 的协作子会话（`162 active + 58 stopped + 3 failed`）均已修复为 `kind='worker', has_parent=t, deleted_at IS NULL`，且均带精确任务标题（截图中的 `codex-13/11/14`、`agy-1/2/3/4` 等全部对齐）；
     - `main` 或缺 `parent_id` 的未删活跃子会话残留数：**`0`**；
     - 17 条已删子会话保持 `deleted_at IS NOT NULL` 未被误复活；
     - 14 条未分配 `session_key` 的历史 `stopped`/`failed` 记录未误造空行。
4. **公网与端到端校验（`https://bot.nexorai.com.cn`）**：
   - `GET /health`：5/5 返回 `200`（`0.149s–0.344s`）。
   - `GET /api/state`：`401`；`POST /api/session`：`401`。
   - `GET /` 及引用的 4 项静态资源（`assets/index-BSjxWY5P.js`、`brand/favicon.png`、`brand/favicon-dark.png`、`brand/apple-touch-icon.png`）：经 `--compressed` 拉取后 SHA-256 与本地构建 **5/5 逐字节一致**。
   - `nex devices`（`0.30s`，`mac-air` & `windows` 双设备在线）、`nex memory status`（`1.50s`，`204/204` 向量覆盖）、`nex find "GCP 台湾"`（`3.40s`，SiliconFlow 实时召回命中）。

---

## 发布后 5 分钟以上核心指标观测（硬门禁）

观测窗口：切流完成 `11:13:32Z` → 持续观测 **9 分钟以上**（`T+0` `11:14:08Z` → `T+5m` `11:21:09Z` → 复核 `11:22:49Z`）：

| 观测维度 | T+0（`11:14:08Z`） | T+5m / 稳态复核（`11:21:09Z`–`11:22:49Z`） | 门禁结论 |
| --- | --- | --- | --- |
| 进程与重启 | `core-service` `1101449` (`216M`)、`core-edge` `1101462` (`35M`)、`nofile=65536/65536` | 同 PID 零重启（运行 `09:20`），`219.6M` / `35.3M`，`nexbot-rust-unified` / `nexbot-mtls-ingress` / `postgresql@17-main` 全 `active running` | PASS |
| Ingress 错误（`11:13:35` 后） | `0` 条 | `0` 条 | PASS |
| 应用日志 | `service.log` 26 行（`1361B`，无崩溃循环），`edge.log` `0B` | `service.log` `1361B`（零新增错误），`edge.log` `0B` | PASS |
| 本次新代码相关 PG 错误 | `0` 条（`team_views_batch` / `team_repair_worker_workbenches` / `sub.list` 零错误零超时） | `0` 条 | PASS |
| 全库 PG 错误与超时 | `11:14–11:19` 期间线上真实 `pi-runner` Bot 对话并发触发 11 条 2s 超时（均为既有对话/权限/记忆查询，无一命中本次新代码） | `11:19:51Z` 后 3 分钟内仅 2 条既有递归记忆 RLS 查询 `WITH params ... live AS (WITH RECURSIVE ...)` 事务超时（`11:21:55`、`11:22:36`） | PASS（新代码零回归，既有慢 SQL 留痕） |
| PG 连接 / 锁 / 租约 | `total=43/100`、`active=1`、`lock_wait=0`；`6e89=2`、`72e2=1` | `total=42/100`、`active=1`、`lock_wait=0`；6s 增量 `commit=161`、`blks_hit=220879 / read=0`（100% 命中）；租约 `6e89=2`、`72e2=1` | PASS |
| 长连接与设备 | 双设备在线 | `26443=32 ESTAB`、`26101=32 ESTAB`，`mac-air` & `windows` 持续在线 | PASS |
| 主机资源（2 vCPU / 7.7Gi） | Bot 并发期 1m 负载曾升至 `13.43` 后单调回落 | `vmstat` `r=0`、CPU 空闲 `84–85%`、`load` 降至 `2.11–2.88`，可用内存 `3.9Gi`，Swap `0` 换入换出，磁盘余 `53G (31%)` | PASS |

---

## 验收边界与留存清理

1. **未重打客户端**：Web/Windows/Android 与 Apple 的 `StoredDirectory` 本地缓存扩展已合入 `dev`（浏览器 Web 端已随本次 `/srv/nexbot-rust/ui` 生效）；Windows / Android / Mac / iOS 安装包保持既有版本，客户端本地冷启缓存增强将在下次客户端发版时随安装包生效，服务端修复已确保现有全部客户端首帧即正确折叠子会话。
2. **首尔中转 Nginx 日志**：当前环境仅配置 `gcp-tw` SSH 访问，首尔侧状态码分布未直接抓取，已通过公网端到端请求校验及 `gcp-tw` 入口 `ingress-error.log`（启服后 0 错误）与 `32` 条稳定长连接间接验证。
3. **既有记忆递归 RLS 查询留痕**：观测期间在 `11:21:55Z`、`11:22:36Z` 捕获 2 条既有 `WITH params ... live AS (WITH RECURSIVE ...)`（`allowed()`）2s 事务超时，与上个版本（`core-rust-gcp-a36f62bd-20261230.md`）记录属同一类既有慢查询，与本次 `cli_sessions`/`teams` 变更无关，建议后续单列 PG 性能专项治理。
4. **目录清理与留存**：已清理旧 `ui-pre-a36f62bd`；`gcp-tw` 当前保留活跃 `release-77b3fb5e` + 5 个历史发布目录（`55d12366`、`a36f62bd`、`051fdf95`、`04139709`、`b76ff56b`）与 3 份 PG 冷备（`pg-20261230-111234`、`102045`、`024811`），均满足活跃 + 5 份留存上限。
