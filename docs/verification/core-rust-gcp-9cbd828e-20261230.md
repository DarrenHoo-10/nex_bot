# Rust Core 运行时执行链路优化、`control.allowed` 计划缓存与 6 项 PG17 迁移上线验收（2026-12-30）

## 变更范围与发布基线

- **源提交（`dev`）**：`9cbd828ee1a52ae6afdad4cd6605fa0bbcc916f7`（含 [PR #268](https://github.com/DarrenHoo-10/nex_bot/pull/268)–[PR #273](https://github.com/DarrenHoo-10/nex_bot/pull/273)，其中 Rust Core 核心变更来自 [PR #272](https://github.com/DarrenHoo-10/nex_bot/pull/272) 与 [PR #273](https://github.com/DarrenHoo-10/nex_bot/pull/273)）
- **发布分支**：`release/core-rust-gcp-9cbd828e-20261230`
- **解决的核心线上问题**：
  1. **Man 等助手高频误报「模型连接异常，请稍后重试。」**：此前 `PgWrite` 2 秒事务硬超时（以及 `runtime.tool` 失效 outbox 死循环）被统一兜底成模型连接错误。PR #272 重构了运行时完成态分类（`DatabaseBusy` / 执行器异常与模型错误解耦）、`runtime.tool` 取消态保留 `attempt_id`/`claim_epoch`、记忆后台分页扫描（迁移 `1042`/`1045`）、CLI 权限索引（`1043`）、`pi-runner` 单次预热与 `core_refs` 单查询聚合；PR #273 进一步补齐线上实测抓出的 3 处残余瓶颈：
     - 迁移 `1047_allowed_plpgsql.sql`：将 `control.allowed(uuid, text[])` 由 `LANGUAGE sql` 改为 `LANGUAGE plpgsql`（保持 `STABLE SECURITY DEFINER`、`search_path` 与全部角色授权不变），按连接复用 SPI 执行计划，避免多表查询 13–115 个 RLS `InitPlan` 反复冷重编译（单 `InitPlan` 耗时从 `2.4–6.8 ms` 降至 `0.033–0.156 ms`）。
     - `residents()` 空表短路（`core_refs.rs` / `settings.rs` / `editor.rs`）：在 `core_entries` 前置查询中零额外往返带出 `has_residents`，消除无常驻主题时在 2 秒写事务内空跑 `1,168 ms`（Planning `784 ms` + Execution `384 ms`）的递归查询。
     - `ModelPermitRequest` 与 `ToolIntent` 未提交 `CoreError::Busy` 重试（`core-service/src/domains/runtime/events.rs`）：对齐 `checkpoint`，提交前最多退避重试 2 次（`50ms`/`100ms`），`tx.commit()` 严格留在重试循环外。
  2. **Web UI 同步更新**：包含 PR #268（旧目录缓存守卫）、PR #270（子会话抑制未读红点）与 PR #271（Harness 升级、审批卡与退出异步化），随 `/srv/nexbot-rust/ui` 在浏览器 Web 端即时生效。
- **发布范围（用户确认）**：服务端专项部署到 `gcp-tw`（Rust Core + `pi-runner` + Web UI + 6 项 PG17 迁移 `1040`/`1042`/`1043`/`1045`/`1046`/`1047`）。本次未重打四端客户端安装包，Windows（`0.9.120`）、Android（`0.2.119`）、Mac（`0.2.109`）、iOS（`0.2.109`）沿用线上已验证版本。

---

## 构建产物与校验摘要

Linux x86_64 二进制在 `mac-air` 以 `cargo zigbuild --release --target x86_64-unknown-linux-gnu.2.39 --features core-service/local-compose,core-edge/local-compose` 交叉编译并校验 `ldd` 零缺失库，Web UI 以 `node scripts/build-personal.mjs --core` 构建：

| 产物 | 部署路径（`gcp-tw`） | SHA-256 |
| --- | --- | --- |
| `core-service` (`9cbd828ee`) | `/srv/nexbot-rust/release-9cbd828e/bin/core-service` | `6222aa04f3b9ab9a3f720d31c7715e9a31266d03d681c113f8c165bb290a07fb` |
| `core-edge` (`9cbd828ee`) | `/srv/nexbot-rust/release-9cbd828e/bin/core-edge` | `e8db57c73e0eb9effe70a664dc3ce38bd3c9f93850d74c62aea2c7da535e31f2` |
| `core-admin` (`9cbd828ee`) | `/srv/nexbot-rust/release-9cbd828e/bin/core-admin` | `ec20e5a563d3308df51ad32cf097bf4d0bfe4ac491d3493422d851cad607d74c` |
| Web UI `index.html` | `/srv/nexbot-rust/ui/index.html` | `597049b9cbad0187b950bb98b2b37406febda5d0a34b15981c72673a0a393ff7` |
| Web UI `assets/index-DBQtrphL.js` | `/srv/nexbot-rust/ui/assets/index-DBQtrphL.js` | `78190c6823775947af20da0545c2cec7726eb83bab9439680aa5101372749996` |
| Web UI `brand/favicon.png` | `/srv/nexbot-rust/ui/brand/favicon.png` | `24cab8fb39c09a20136e1b88cdd498e3a4fe08726513b768d0543554fbc9bd36` |
| Web UI `brand/favicon-dark.png` | `/srv/nexbot-rust/ui/brand/favicon-dark.png` | `0cccb4b5c95687cd60a3e292973d28322989bfaf47b23ab30e94c63eca5ceb37` |
| Web UI `brand/apple-touch-icon.png` | `/srv/nexbot-rust/ui/brand/apple-touch-icon.png` | `ba2619e99cc191d10a19cc09c6e941400fb37eb6c042e8043705e3124d77bcf9` |

---

## PG17 迁移演练、冷备与平滑切换

1. **双库克隆全量迁移演练**：
   - 将两座生产库克隆为 `rehearsal_6e89` / `rehearsal_72e2`，单事务依次应用 6 项迁移（`1040`、`1042`、`1043`、`1045`、`1046`、`1047`）+ `SELECT control.attach_bot_scope();` + `ANALYZE;` 全部通过（耗时 `4s` / `2s`）。
   - 在 `rehearsal_6e89` 上实测 `control.allowed` 全部 7 个角色 `EXECUTE` 授权完整保留，`nex_runtime_shared` 行为校验全通过（`runtime_ok=t`、`edge_denied=f`、`null_wid_denied=f`、`null_purp_denied=f`），`state_inbox` 执行时间由 `58.14 ms` 降至 **`9.37 ms`**，`origin.rs` `lineage()` 由 `25.75 ms` 降至 **`0.451 ms`**；演练后已清理两座临时库及 `/tmp/rehearsal-9cbd828e`。
2. **切前冷备与活跃任务核验**：
   - 执行 `/srv/nexbot-rust/bin/backup-pg.sh` 生成冷备 `/srv/nexbot-rust/backups/pg-20261230-163454/`（`198M` + `21M` + `roles.sql` `8.2K`），同步保留 `/srv/nexbot-rust/backups/cfg-pre-9cbd828e` 与 `/srv/nexbot-rust/ui-pre-9cbd828e`。
   - 确认无活跃 `pi-runner` 进程、两库 `model_in_flight=0`、`cli_ops_sent=0`（历史残留孤儿租约 `b9278dc9` 无在途调用，切后已由新版本自动恢复并成功完成）。
3. **后台脱离脚本平滑切换（`16:35:33Z`–`16:36:01Z`）**：
   - 执行 `nohup /srv/nexbot-rust/bin/switch-9cbd828e.sh`：停服后 `All 5 ports closed after 0.5s`、`All leases cleared after 0s`；两库 6 项迁移 + `attach_bot_scope()` + `ANALYZE` 分别耗时 `5s` / `2s`（`6e89` `_sqlx_migrations` `max=1047, total=230, all_ok=t`）；切换 `/srv/nexbot-rust/current -> /srv/nexbot-rust/release-9cbd828e` 与 `/srv/nexbot-rust/ui`，`PREFLIGHT_OK 9 23`，启服 `4s` 即健康（`leases: 6e89=2, 72e2=1`），`SWITCH_OK=1`。
4. **数据一致性与关键现场验证**：
   - `nexbot_6e89ba2f571b4470a18563ba770a515a` 切前/切后完全一致：`bots=17`、`messages=1274`、`conversations=605`、`cli_sessions=1370`、`devices=29`、`workspace_memories=208`。
   - `nexbot_72e29a06e5614934bf880568f8fc67f0` 切前/切后完全一致：`cli_sessions=809`、`devices=1`。
   - 此前死循环刷错 505 次的 `runtime.tool` 卡死行 `e9f019c5` 切流后立刻正常落为 `state='cancelled'`。
   - 恢复执行的真实多轮 Bot 任务 `b9278dc9`（部署专家）完成 3 轮模型调用 + 4 次工具提案 + 7 次 checkpoint + `finish` 并 **`succeeded`**，全程零重试（`first_permit=367ms`、`permit=453ms/159ms`、`finish=109ms`）。
5. **公网与端到端校验（`https://bot.nexorai.com.cn`）**：
   - `GET /health`：5/5 返回 `200`（`0.146s–0.426s`），T+6m 复测 `200`（`0.184s`）。
   - `GET /api/state`：`401`；`POST /api/session`：`401`。
   - `GET /` 及引用的 4 项静态资源（`assets/index-DBQtrphL.js`、`brand/apple-touch-icon.png`、`brand/favicon-dark.png`、`brand/favicon.png`）经 `--compressed` 拉取后 SHA-256 与本地构建 **5/5 逐字节一致**。
   - `nex devices`（`0.269s`，`mac-air` & `windows` 在线）、`nex memory status`（`0.696s`，`204/204` 向量覆盖）、`nex find "GCP 台湾"`（`3.062s`，SiliconFlow 实时召回命中）。

---

## 发布后 6 分钟核心指标观测（硬门禁）

观测窗口：切流完成 `16:36:01Z` → 持续观测 **6 分半**（`T+0` `16:36:26Z` → `T+6m` `16:42:24Z`）：

| 观测维度 | T+0（`16:36:26Z`） | T+6m 稳态复核（`16:42:24Z`） | 门禁结论 |
| --- | --- | --- | --- |
| 进程与重启 | `core-service` `1137659` (`258.3M`)、`core-edge` `1137680` (`38.0M`)、`nofile=65536/65536` | 同 PID 零重启（运行 `06:28`），`305.1M` / `37.6M`，三项 systemd 服务全 `active` | PASS |
| Ingress 错误（`16:36:01Z` 后） | `0` 条 | `0` 条 | PASS |
| 应用日志 | `service.log` 11 行（`873B`，含 `first_permit=367ms`），`edge.log` `0B` | `service.log` 27 行（`2439B`，均为正常 `D08 core_event=... status=ok` 与启服瞬态告警），`edge.log` `0B` | PASS |
| 全库 PG 错误与超时 | `16:36:01–16:36:24` 启服瞬时并发 16 条，零 `invalid delivery transition` | **`16:36:30Z` 后近 6 分钟仅 1 条 `personal_connectors` 瞬态锁超时**；**`transaction timeout = 0`、`statement timeout = 0`、`invalid delivery transition = 0`** | PASS |
| PG 连接 / 锁 / 6s 增量 / 租约 | `total=45`、`active=2`、`lock_wait=0`；租约 `6e89=2`、`72e2=1` | `total=45`、`active=1`、`lock_wait=0`；6s 增量 `commit=99`、**`blks_hit=6,897 / read=0`**（较 `77b3fb5e` 的 `220,879` 下降 **32×**）；租约 `6e89=2`、`72e2=1` | PASS |
| 长连接与设备 | `26443=51`、`26101=51`，双设备在线 | `26443=32`、`26101=30`，`mac-air` & `windows` 持续在线 | PASS |
| 主机资源（2 vCPU / 7.7Gi） | `load 5.32, 2.73, 1.95`（启服尖峰），可用内存 `4.2Gi` | **`load 0.64, 1.27, 1.52`**，`vmstat` 空闲 `77–94%`，可用内存 `4.1Gi`，Swap 零换入换出，磁盘余 `53G (32%)` | PASS |

---

## 验收边界与留存清理

1. **未重打客户端**：按用户确认范围，本次仅发布服务端到 `gcp-tw`。PR #268–#271 的前端/客户端代码变更已在浏览器 Web 端生效；Windows / Android / Mac / iOS 安装包保持既有版本，待后续全量四端发版时打包推送。
2. **首尔中转 Nginx 日志**：当前环境未直接登录首尔中转机抓状态码分布，已通过公网端到端请求（5/5 200 与 5/5 静态资源逐字节校验）及 `gcp-tw` 入口 `ingress-error.log`（启服后 0 错误）间接验证。
3. **目录清理与留存**：已清理最旧发布目录 `release-b76ff56b` 及过期前端备份 `ui-pre-77b3fb5e`、`ui-pre-v09121`；`gcp-tw` 当前保留活跃 `release-9cbd828e` + 5 个历史发布目录（`77b3fb5e`、`55d12366`、`a36f62bd`、`051fdf95`、`04139709`）、1 份回滚 UI（`ui-pre-9cbd828e`）、4 份 PG 冷备（`pg-20261230-163454`、`111234`、`102045`、`024811`）及 2 份配置备份，均满足留存上限。
