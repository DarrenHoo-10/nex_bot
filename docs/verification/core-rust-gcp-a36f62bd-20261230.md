# Rust Core 并发细化、21 项 PG17 迁移与 SiliconFlow / TokenDance 上线验收（2026-12-30）

## 变更范围与发布基线

- **源提交（`dev`）**：`a36f62bd7656ea6c916c8b1b23f0fbe9c6a492fb`（包含 [PR #259](https://github.com/DarrenHoo-10/nex_bot/pull/259) 租约优雅释放与启动重试、[PR #261](https://github.com/DarrenHoo-10/nex_bot/pull/261) Codex 审批/问题卡闭环与桌面桥修复、[PR #262](https://github.com/DarrenHoo-10/nex_bot/pull/262) 工作区并发细化及迁移 `1010–1039`）
- **发布分支**：`release/core-rust-gcp-a36f62bd-20261230`
- **发布期热修提交**：`55d12366ac28674f601c3cf29127068624ceb229`（`perf(core-rust): pre-aggregate topic evidence in library_visible_materials`，将线上观测发现的 `library_visible_materials` 相关子查询慢 SQL 从 `693.2 ms` 优化至 `105.1 ms`）
- **发布范围（用户确认）**：仅部署 `gcp-tw` 服务端（Rust Core + Web UI + PG17 迁移 `1010–1039` + 生效 TokenDance 额度接口与 SiliconFlow 云端 Embedding/Rerank）。四端客户端安装包未重打，继续沿用当前线上已验证版本（Windows `0.9.120`、Android `0.2.119`、Mac `0.2.109`、iOS `0.2.109`）；`mac-air` 老 Node Core 未改动。

---

## 构建产物与校验摘要

所有二进制均在 `mac-air` 使用 `cargo zigbuild --release --target x86_64-unknown-linux-gnu.2.39 --features core-service/local-compose,core-edge/local-compose`（Plain 模式）交叉编译并校验 `ldd` 零缺失库，Web UI 由 `node scripts/build-personal.mjs --core` 构建：

| 产物 | 部署路径（`gcp-tw`） | SHA-256 |
| --- | --- | --- |
| `core-service` (`55d12366a`) | `/srv/nexbot-rust/release-55d12366/bin/core-service` | `5e829bce6c91f69715cd511c0e88e68dc3abb61fc8df0e98ec8a4248fb99ee9e` |
| `core-edge` (`55d12366a`) | `/srv/nexbot-rust/release-55d12366/bin/core-edge` | `016bb98b39034713072ac7f0e4e91ac8d67db95101277829a75c2cb9b4fdc115` |
| `core-admin` (`55d12366a`) | `/srv/nexbot-rust/release-55d12366/bin/core-admin` | `abc4c6015b7d2a3b950fe9ce5c2c5b74f809227aaa84938fe6a5537213417f3d` |
| Web UI `index.html` | `/srv/nexbot-rust/ui/index.html` | `0a8873c292b8b0ced3aa13469a0ec36e06ae24d05b7d4852e27058feeeef275e` |
| Web UI `assets/index-B5FIZ1in.js` | `/srv/nexbot-rust/ui/assets/index-B5FIZ1in.js` | `4ba2d8a56258161891ecd66a5b154872d7956e59598823e6de6a6384728dea17` |
| Web UI `brand/favicon.png` | `/srv/nexbot-rust/ui/brand/favicon.png` | `74df98e14985914a128173b95e03dc7b021fd2bd47f82a2d2925ca2743e3eb34` |
| Web UI `brand/favicon-dark.png` | `/srv/nexbot-rust/ui/brand/favicon-dark.png` | `f09b2805c37ce328d9f10b178d91cfddd66b83779e9452c464b37866ebff2e2e` |
| Web UI `brand/apple-touch-icon.png` | `/srv/nexbot-rust/ui/brand/apple-touch-icon.png` | `ba2619e99cc191d10a19cc09c6e941400fb37eb6c042e8043705e3124d77bcf9` |

---

## PG17 迁移演练、备份与双阶段切换

1. **全量克隆演练**：
   - 将两套生产库 `nexbot_6e89ba2f571b4470a18563ba770a515a`（794 MB）与 `nexbot_72e29a06e5614934bf880568f8fc67f0`（67 MB）分别克隆为临时库 `rehearsal_6e89` / `rehearsal_72e2`。
   - 21 个新迁移文件（`1010`–`1039`）按序单事务应用全部通过（耗时 18s / 6s），三角色权限（`nex_workspace`、`nex_edge`、`nex_runtime_shared`）及 `SELECT control.attach_bot_scope();` 均校验通过；演练后已删除两座临时库及 `/tmp/rehearsal-a36f62bd`。
2. **切前冷备与零活跃任务确认**：
   - 执行 `/srv/nexbot-rust/bin/backup-pg.sh` 生成冷备 `/srv/nexbot-rust/backups/pg-20261230-102045/`（`213M` + `21M` + `roles.sql` `8.2K`），同步备份 `/srv/nexbot-rust/backups/cfg-pre-a36f62bd` 与 `/srv/nexbot-rust/ui-pre-a36f62bd`。
   - 两库切换前均确认 `app.task_runs` 活跃数 `0`、`app.cli_agent_ops(status='sent')` 数 `0`。
3. **首次切换（`a36f62bd`，`10:22:45Z`–`10:23:24Z`）**：
   - 后台脱离脚本 `switch-a36f62bd.sh` 完成停服、旧租约自然到期（11s）、双库 21 项迁移 + `attach_bot_scope()` + 全库 `ANALYZE`（`6e89` 8s、`72e2` 4s）、`_sqlx_migrations` 记录 `21 applied (1010..1039, all_ok=true)` 及启服。
4. **二次平滑切换（`55d12366`，`10:36:57Z`–`10:37:18Z`）**：
   - 修复线上观测抓出的 `library_visible_materials` 慢查询后，通过后台脱离脚本 `switch-55d12366.sh` 无迁移切换。
   - **实测验证 PR #259 优雅释放租约**：`systemctl stop` 停服后 `All leases cleared after 0s`（不再等待 30s TTL），新版本 3 秒就绪（总中断约 4 秒），双库 3 把租约（`6e89=2`、`72e2=1`）立即恢复。
5. **数据完整性核对（切前 vs T+5m）**：
   - `nexbot_6e89ba2f571b4470a18563ba770a515a`：`bots=17`、`messages=1261`、`conversations=586`、`cli_sessions=1344`、`devices=29`、`workspace_memories=208`、`chat_attachments=77`（切前切后完全一致）。
   - `nexbot_72e29a06e5614934bf880568f8fc67f0`：`cli_sessions=809`、`devices=1`（切前切后完全一致）。

---

## 发布期发现与即时修复记录

1. **本地健康检查缺少 `Host` 头触发假阳性回滚**：
   - `switch-a36f62bd.sh` 首次探测 `http://127.0.0.1:26101/api/state` 未携带 `Host: bot.nexorai.com.cn`，返回 `403`（带上 `Host` 头或走公网即返回 `401`），导致脚本把软链与 `ui` 目录回滚（运行进程仍是 `a36f62bd`）。已将软链与 `/srv/nexbot-rust/ui` 切回正确版本，并在 `switch-a36f62bd.sh` / `switch-55d12366.sh` 补齐 `-H "Host: bot.nexorai.com.cn"`。
2. **线上观测捕获 `library_visible_materials` 撞穿 2 秒 `statement_timeout` 并就地根治（`55d12366a`）**：
   - **现象**：`a36f62bd` 切流后，旧版 `051fdf95` 的全局 `workflow:` 锁风暴已彻底清零，但在真实流量观测中 `nexbot_6e89...` 每约 20–30 秒仍反复触发 `library_visible_materials` 的 2s `statement_timeout`，并发时拖高 2 vCPU 负载至 `3.28` 并连带导致其他查询超时。
   - **根因（实测 `EXPLAIN (ANALYZE, BUFFERS)`）**：单条查询无 RLS 耗时 `693.2 ms`，其中 `562 ms`（81%）集中在外层两个相关子查询——优化器把 `CTE valid`（实际 677 行）低估为 3 行，对 252 行输出重复扫表并快排 `valid` 共 **504 次**，另加 `current_material` 嵌套反连接 `57 ms`。
   - **修复与验证**：在 `crates/core-store/src/domains/memory/read.rs` 将三个相关子查询与反连接改为单次预聚合 CTE `topic_evidence` + `covered_evidence`。同库只读实测执行时间由 **`693.2 ms` → `105.1 ms`（提速 6.6×）**，全量 252 行输出 `diff_cnt = 0`（逐字节一致）；提交推送 `55d12366a` 重编上线后，6 分半稳态观测内 `library_visible_materials` 超时完全清零。

---

## 配置生效与公网逐字节校验

- **TokenDance 与 SiliconFlow 生效确认**（检查运行中 `core-service` PID `1097160` 的 `/proc/1097160/environ`，密钥已脱敏）：
  - `NEX_TOKENDANCE_API_BASE_URL=https://www.nexorai.com.cn/token-dance`、`NEX_TOKENDANCE_INTERNAL_SECRET=[REDACTED]`
  - `NEX_EMBEDDINGS_BASE_URL=https://api.siliconflow.cn/v1`（`Qwen/Qwen3-Embedding-0.6B`，1024 维）
  - `NEX_RERANK_BASE_URL=https://api.siliconflow.cn/v1`（`BAAI/bge-reranker-v2-m3`，`cohere`）
- **公网端点（`https://bot.nexorai.com.cn`）**：
  - `GET /health`：5/5 返回 `200`（`0.146s–0.232s`，`attachmentStorage="oss"`、`accountWorkspaces=true`）。
  - `GET /api/state`：`401`；`POST /api/session`（`{}`）：`401`。
  - `GET /` 及 `index.html` 引用的全部 4 个静态资源（`assets/index-B5FIZ1in.js`、`brand/favicon.png`、`brand/favicon-dark.png`、`brand/apple-touch-icon.png`）：经 `--compressed` 拉取后 SHA-256 与本地构建产物 **5/5 逐字节一致**。
  - `GET /api/client/downloads`：`windows=0.9.120`、`android=0.2.119`、`mac=0.2.109`、`ios=0.2.109`。
- **真实 CLI 端到端业务校验**：
  - `nex devices`（`0.41s`）：`mac-air` 与 `windows` 双设备持续在线。
  - `nex memory status`（`0.49s`）：`活跃记忆 204 条（历史取代 4 条）`、`向量覆盖 204/204（待嵌入 0 条）`，模型显示 `Qwen/Qwen3-Embedding-0.6B` / `BAAI/bge-reranker-v2-m3`。
  - `nex find "GCP 台湾"`（`2.65s`）：实时经 SiliconFlow 云端 Embedding + Rerank 返回 5 条高相关记忆命中。

---

## 发布后 5 分钟核心指标观测（硬门禁）

观测对象：`/srv/nexbot-rust/release-55d12366`（切流完成 `10:37:18Z`），持续观测超过 6 分钟（`T+0` `10:38:17Z` → `T+5m` `10:44:07Z`–`10:44:35Z`）：

| 观测维度 | T+0（`10:38:17Z`） | T+5m（`10:44:07Z`–`10:44:35Z`） | 门禁结论 |
| --- | --- | --- | --- |
| 进程与重启 | `core-service` `1097160` (`229M`)、`core-edge` `1097166` (`34M`)、`nofile=65536/65536` | 同 PID 零重启，`242M` / `35M`，4 项 systemd 服务全 `active` | PASS |
| Ingress 错误（`10:37:18` 后） | `0` 条（`nginx` `nofile=65536/65536`） | `0` 条 | PASS |
| 应用日志 | `service.log` 12 行（`644B`，均启服 10s 内瞬态），`edge.log` `0B` | `service.log` 13 行（`708B`，6 分钟仅增 1 行并自愈），`edge.log` `0B` | PASS |
| PG 超时与错误 | `10:37` 启服瞬时 36 条；`10:38` 仅 1 条（`10:38:09`） | `library_visible_materials` **0 次超时**；`10:38:15` 后仅 `10:42:10–10:42:31` 出现 4 条瞬态（3 条 `personal_connectors` 锁超时 + 1 条 `WITH visible` 事务超时），此后归零 | PASS |
| PG 连接 / 锁 / 6s 增量 | `44/100`，`active=1`，`lock_wait=0`；`commit=124`，`blks_hit=78212 / read=3` | `47/100`，`active=1`，`lock_wait=0`；`commit=102`，`blks_hit=105564 / read=0`（100% 命中），租约 `2 + 1` | PASS |
| 长连接与设备在线 | `26443=39`、`26101=38`，双设备在线 | `26443=32`、`26101=31`，`mac-air` & `windows` 持续在线 | PASS |
| 主机资源（2 vCPU / 7.7Gi） | `load 7.73, 4.46, 3.59`（重启刚结束），`vmstat id=86%`，可用内存 `4.3Gi`，磁盘余 `54G (31%)` | **`load 1.04, 2.03, 2.74`**，`vmstat id=88–89%`，可用内存 `4.0Gi`，Swap `0` 换入换出，磁盘余 `54G (31%)` | PASS |

---

## 验收边界与留存清理

1. **未重打客户端**：按用户确认范围，本次仅发布服务端到 `gcp-tw`；PR #261 桌面桥代码改动与 `src/personal/components/AssistantActions.tsx` 需待下次客户端发版打包后才会在 Windows / Android 安装包内生效（浏览器 Web 端已随本次 `/srv/nexbot-rust/ui` 生效）。
2. **首尔中转 Nginx 日志**：当前环境仅配置 `gcp-tw` SSH 访问，首尔侧状态码分布未直接登录抓取，已通过公网端到端请求与 `gcp-tw` 入口 `ingress-error.log`（启服后 0 错误）及长连接稳定性间接验证。
3. **`10:42` 瞬态事务超时留痕**：`10:42:31` 出现 1 次 `WITH visible AS (WITH RECURSIVE ...)` 2s 事务超时与 3 次 `personal_connectors` 锁超时，无持续复发，留待后续性能专项按需跟进。
4. **目录留存**：`gcp-tw` 当前保留 `release-55d12366` + 4 个历史发布目录（共 5 个，符合活跃 + 5 份上限），冷备保留 `pg-20261230-102045` 与 `pg-20261230-024811`，临时演练库与 `/tmp/rehearsal-a36f62bd` 已清理完毕。
