# Rust Core PG17 热点查询、JIT 卡顿与附件巡检死循环优化验收（2026-12-30）

## 变更范围与发布基线

- **源提交（`dev`）**：`051fdf950d9c8832c78cee13966b6f1bfef3e524`（[PR #256](https://github.com/DarrenHoo-10/nex_bot/pull/256)）
- **发布分支**：`release/core-rust-gcp-051fdf95-20261230`
- **发布类型**：仅 Rust Core（`server/core-rust/`）与 GCP 台湾 PG17 配置（`jit = off`），Web UI 与四端客户端无变更（保留 `v0.9.120` 已验证版本）。

### 根因与修复内容

1. **关闭 PG17 OLTP LLVM JIT 卡顿（`crates/core-store/src/postgres/mod.rs`、`site.rs` 及 GCP PG17 `ALTER SYSTEM SET jit = off`）**：
   - 线上 `EXPLAIN (ANALYZE, BUFFERS)` 实测：复杂 RLS 查询估算代价越过 `jit_above_cost` 后，PG17 LLVM JIT 在单物理核 `e2-standard-2` 上单次编译 204–537 个函数耗时 **1,002–1,065 ms**（例如 `review_sources` 在空表 `0` 行上执行仅 `0.197 ms`，但 JIT 耗时 `1,002.577 ms`；`notes.rs` 204 行表 JIT 耗时 `1,064.808 ms`）。
   - 在 `PgStore::scoped()` 每事务与 `site.rs` 连接参数中显式设置 `jit = off`，并在 GCP 台湾 PG17 集群级执行 `ALTER SYSTEM SET jit = off; SELECT pg_reload_conf();`。
2. **`review_sources` 空队列快速短路（`crates/core-store/src/domains/memory/review.rs`）**：
   - `app.memory_deletion_reviews` 为 0 行时，`memory.due` 在持有全局 `workflow:<wid>` 写锁下对每个助手规划并执行 409 节点的 `WITH RECURSIVE {TOPIC_CTES},{SOURCES}` 查询，10 分钟内触发 **33 次 2s `transaction_timeout`** 并连带造成 **601 次 `lock timeout`**。
   - 在 `review_sources` 入口增加与同文件 `route_reviews`/`sweep_reviews` 一致的 `SELECT EXISTS(...)` 快速路径，空表场景从 `~1,144 ms` 降至 `~0.2 ms`。
3. **修复强制 RLS 下的 `proleakproof = false` 索引阻塞，并批量化来源哈希校验（`crates/core-store/src/domains/memory/mod.rs`、`read.rs`、`review.rs`）**：
   - `jsonb ->> text`、`substr` 均为 `proleakproof = false`，PostgreSQL 强制 RLS 安全屏障拒绝将 `s.id = ref->>'id'` / `e.id = substr(ref->>'id', 9)` / `tc.id = d.source_json::jsonb->>'callId'` 下推到主键索引，导致 `app.message` 退化为 `bot_cleanup_message_page` 扫描（6 秒内 **4,734 次索引扫描 / 639,565 行回表**）与 `tool_calls` 全表扫描。
   - 在 `VERIFIED`、`LIVE_REFS`、`DOCUMENT_VISIBLE` 中通过 `OFFSET 0` 预先投影纯 `text` 列使主键条件穿透 RLS 屏障；在 `library_visible_materials` 中采用与 `automatic.rs` 一致的 `candidates → source_ids → source_hashes` 批量哈希模式（`library_materials` 缓冲命中从 **526,657** 降至 **10,621**，约 **50×** 下降）。
4. **修复附件巡检重复入队死循环与记忆引用扫描（`crates/core-store/src/domains/attachments/objects.rs`、`crates/core-service/src/domains/attachments/objects.rs`、`crates/core-store/src/domains/memory/attachments.rs`）**：
   - `sweep_page` 对“已过期、已上传至 OSS（存在 `app.attachment_objects`）、但仍被记忆保留”的 9 条无消息附件落入 `else if let Some(oss) = oss` 分支，每轮重新写入 `pending_attachment_uploads` 并入队 `attachment.put`，因本地无字节立即失败，已累计产生 **10,546 条 `failed` `attachment.put`** 并驱动 `attachments.archive` / `attachments.objects` 持续抢锁空转。新增 `attachment_has_object()` 校验，已上云附件不再重复 `stage_object`。
   - 为 `matching_memory_documents`、`matching_workspace_notes`、`matching_bot_automatic_memories`、`matching_owner_automatic_memories`、`matching_episodes` 增加 `EXISTS` 快速路径，并将 `matching_owner_automatic_memories` 改为先按 `strpos`/正则缩小到 `matched` 及其一跳 `assistant_topic_evidence` 后再批量校验来源哈希，避免每次巡检全量扫描 777 条记忆。
5. **新增索引迁移 `1009_message_episode_index.sql`**：
   - 为 `app.message(wid, conversation_id, created_ms)` 建立索引 `memory_episode_messages`，加速 `episodes` 可见性子查询的时间窗口过滤。

---

## 构建、测试与上线制品核对

- **静态检查与隔离 PG 17.12 测试**：
  - `rustfmt --edition 2024 --check`（全部 10 个改动文件）、`cargo clippy -p core-store -p core-service --tests --features test-support`、`cargo check --bins --features local-compose` 均通过，修改文件零新增告警。
  - 隔离 PG 17.12 测试结果：
    - `core-service` `domains::attachments::tests::batch_tests`：**3/3 通过**（含新增回归测试 `sweep_skips_re_staging_retained_orphan_already_in_oss`）。
    - `core-service` `domains::attachments::tests::lifecycle_tests`：**6/6 通过**；`delete_tests`：**2/2 通过**。
    - `core-store` `domains::memory::tests::memory_attachment_ownership_fast_paths_and_scoped_verification`：**1/1 通过**（验证 `SHOW jit = off`、未引用快速路径、有效/残缺主题证据校验、文档/笔记/情节引用匹配及迁移 1009 索引存在）。
    - `core-store` `domains::memory::tests`：**65/67 通过**（仅 2 项既有无关漂移：`erasure_inventory` `stock_import_origin` 与 `compact_catalog` `bot_policies` 种子）。
- **交叉编译与线上制品 SHA-256 核对（`051fdf95`）**：
  - `core-service`: `1587a80a4aaf98595ebb40c045602f6e893726ff99136d3aa99b4dfe113de007`
  - `core-edge`: `e1b2dc751f22decfbd0879eecaf23bd4446a693ae3166f071da1a2f630d5b830`
  - `core-admin`: `b393cefdd3f01bf8b1a7ece6ee7cd45db643231f75f64a3ada1a3e1b4e648f41`
  - 线上两个 PG17 数据库均已应用迁移 1009 并执行 `ANALYZE app.message;`；`/srv/nexbot-rust/current -> /srv/nexbot-rust/release-051fdf95`，运行进程 `/proc/<pid>/exe` 确认为 `release-051fdf95`。
  - **切流过程插曲与处置**：首次 `systemctl restart` 时 `core-service` 在旧工作区租约过期前 2 秒启动，触发 `P7001 occupied` 导致两个工作区启动预热未激活；线上观测立即发现后执行了“停服 → 等待 `control.lease` 归零 → 启动”干净重启（`LIVE_UTC = 2026-12-30T04:24:05Z`），全部 3 个租约（Edge + 2 个工作区）2 秒内一次激活。

---

## 发布后 5 分钟线上核心指标观测（硬门禁）

观测窗口：`2026-12-30 04:24:05Z – 04:29:08Z`（稳态观测期 `04:25:05Z – 04:29:08Z`，> 4 分钟稳态、总计 > 5 分钟）。

| 指标项 | 优化前（`release-04139709`） | 优化后（`release-051fdf95` 稳态） | 结论 |
|---|---|---|---|
| **主机 1m Load Average（2 vCPU）** | `5.13 – 5.63`（长期超核 2.8×） | **`0.82`**（`r = 0..1`） | 远低于 2 vCPU 警戒线 |
| **主机 CPU 空闲率（`vmstat id%`）** | `0% – 11%`（`us 89%` 打满） | **`73% – 81%` 空闲**（总占用 ~20–25%） | CPU 下降约 4×–5× |
| **内存 / Swap / 磁盘 / `nofile`** | `nofile = 65536` | 可用内存 `4.5 GiB`、`si=0 / so=0`、磁盘余 `55 GiB (30%)`、nginx/`core-service`/`core-edge` 均为 `65536` | 余量充足 |
| **PG 错误（超时/锁冲突）** | 10 分钟内 `601` lock + `101` xact + `29` stmt 超时 | **`0` 条**（`04:25:05Z – 04:29:08Z`） | 清零 |
| **`pg_stat_activity` 活跃/锁排队** | 11–12 个连接排队等 `workflow` 锁 | **`0` 活跃 / `0` 锁等待** | 零阻塞 |
| **PG 6 秒稳态增量** | `blks_hit = 747,043`，`tup_fetch = 672,752`，`rollback = 194`；`app.message` `639,565` 行回表 | **`blks_hit = 74,945`（-10×）**，**`tup_fetch = 50,967`（-13×）**，`rollback = 66`（正常只读事务，低于 `commit = 72`）；`app.message` 退出热点榜 | 10×–187× 降载 |
| **`service.log` / `edge.log` / `ingress-error.log`** | 持续每秒刷屏 `failed (busy)` / `failed (internal)` | 稳态期间 **`0` 新增错误**（`service.log` 稳态行数保持 31、`edge.log = 0`、`ingress-error.log` `04:24:10Z` 后为 `0`） | 洁净 |
| **附件积压与死循环** | `failed attachment.put` 持续增长至 `10,546` | `pending_attachment_uploads = 0`，`failed` 计数完全冻结（`+0`） | 死循环根除 |
| **公网入口与真实业务验证** | `nex find` 持续 `503` 服务暂时不可用 | `/health = 200`（`0.15–0.42s`）、`/api/state = 401`（`0.25–0.32s`）；`nex devices` 双设备在线（`mac-air` + `windows`）；`nex find "GCP 台湾"` 秒返 5 条命中（`2.75s` 含向量/重排）；`nex memory status` 204/204 正常 | 全部健康 |

## 已知限制与后续建议

1. **当前 `e2-standard-2`（2 vCPU）在稳态下已有约 75% CPU 空闲**，短期无需急于升配；若后续合入更多老账号或提高并发，可再按实测水位评估升至 4 vCPU。
2. **`core-service` 重启租约竞态**：当前 `core-service` 仅在启动瞬间尝试一次 `activate(entry)`，若旧进程未正常释放租约导致前 15–20 秒报 `P7001 occupied`，会跳过该工作区激活。后续可在 `multi.rs` 启动激活处增加短退避重试，同时部署脚本应保持停服等待租约过期的干净重启流程。
3. **测试范围说明**：`compose::attachments::tests` 4 项在隔离库 `db.seed()` 阶段因既有 `app.bump_bot_scope()` 触发器报 `retired bot` 未执行到查询主体；改由新增的 `core-store` 隔离 PG17 集成测试直接覆盖全部改写后的附件记忆归属查询路径。
