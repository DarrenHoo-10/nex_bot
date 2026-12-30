# Rust Core `cli_directory` 批量写入与 GCP 台湾上线热修验收（2026-12-30）

## 变更范围与发布基线

- **源提交（`dev`）**：`0413970902744c22035228e29ad75c3ae97e47fa`（[PR #252](https://github.com/DarrenHoo-10/nex_bot/pull/252)）
- **发布分支**：`release/core-rust-gcp-04139709-20261230`
- **发布类型**：仅 Rust Core（`server/core-rust/`）与 GCP 台湾运行态配置修复，前端与四端客户端无变更（保持 `v0.9.120` 已验证版本）。

### 修复内容

1. **批量化 `PgWrite::cli_directory`（`crates/core-store/src/domains/cli_sessions/mod.rs`）**：
   - 修复迁移至 GCP 台湾（`e2-standard-2`，1 核 2 vCPU）后，Windows 设备同步 802 条 CLI 会话时逐条执行 802 次 `INSERT INTO app.cli_agent_sessions` 撞穿 2s `transaction_timeout` 导致 DCP 不断掉线重连、任务 `62f22c84` 无法上报的死循环。
   - 改为 Rust 侧校验并按 `ON CONFLICT` 同语义去重后，通过单条 `WITH deleted_keys AS (...) INSERT INTO app.cli_agent_sessions ... FROM UNNEST(...) WHERE NOT EXISTS (...) ON CONFLICT(wid,key) DO UPDATE ... RETURNING key` 批量提交。
2. **新增部分索引迁移 `1008_cli_workbench_deleted_index.sql`**：
   - 在 `app.cli_agent_workbench(wid, id, session_key) WHERE deleted_at IS NOT NULL` 上建立部分索引 `cli_workbench_deleted`，消除同步反连接时对活跃工作台的全表扫描。
3. **GCP 台湾运行态修复**：
   - `/srv/nexbot-rust/cfg/ingress-nginx.conf` 增补 `worker_rlimit_nofile 65536` 及 `client_body_temp_path`/`proxy_temp_path`/`fastcgi_temp_path`/`uwsgi_temp_path`/`scgi_temp_path` 至 `/srv/nexbot-rust/run/nginx-temp/*`，systemd 增补 `LimitNOFILE=65536` 并热重载，修复大请求体 POST（图片上传 `/api/cli-agents/images`、GitHub Webhook）报 `/var/lib/nginx/body/* Permission denied` 500 的问题。
   - 在 GCP 台湾两个 PG17 数据库（`nexbot_6e89ba2f571b4470a18563ba770a515a`、`nexbot_72e29a06e5614934bf880568f8fc67f0`）上执行全库 `ANALYZE` 并应用迁移 1008。

---

## 构建与验收证据

- **测试与静态检查**：
  - 隔离 PG 17.12 上运行 `domains::cli_sessions::postgres_tests::cli_directory_bulk_upserts_filters_deleted_workbenches_and_deduplicates`（850 条会话 + 直接/分段已删除工作台过滤 + 重复键合并 + `full=true` 清理 + 迁移 1008 索引存在性校验）通过（总耗时 1.04s）。
  - `rustfmt --check`、`cargo clippy -p core-store --tests --features test-support`、`cargo check --bins --features local-compose` 均通过，修改文件零新增告警。
- **交叉编译与线上制品核对（`04139709`）**：
  - `mac-air` 上使用 `cargo-zigbuild` 交叉编译 `x86_64-unknown-linux-gnu.2.39`（`--features local-compose`），上传至 `/srv/nexbot-rust/release-04139709/bin/` 并软链 `/srv/nexbot-rust/current`：
    - `core-service`: `68472ce9cf2ca4d17de8013c6f2bff10b402f27923699937fd85df0150fba5b2`
    - `core-edge`: `6f060b5471bb1a81b6db919993633ae50c2e5442803fed8c412410334eb092de`
    - `core-admin`: `328ed0c2bd8fe17648acbf71df72a81d3f9522a6ac34b01ad063096e3e027984`
  - `ldd` 确认无缺失动态库，线上进程 `/proc/<pid>/exe` 确认为 `release-04139709`。
- **线上回归验收**：
  - `GET https://bot.nexorai.com.cn/health` 返回 `200`；`GET https://bot.nexorai.com.cn/api/state` 未鉴权返回 `401`。
  - Windows 设备 `d23b39a3-112a-4fec-bedc-c52a0965b990` 稳定在线（`nex devices` 正常列出 `mac-air` 与 `windows`），802 条会话首次在 GCP 台湾同步落库（`max_upd = 2026-12-30 03:36:18 UTC`），`INSERT INTO app.cli_agent_sessions` 超时清零。
  - 任务 `62f22c84-bd64-4daf-98c1-14b61e74f92f` 状态由卡死的 `running (02:44:09)` 恢复同步为 `idle (02:52:10)`，终态回复（`agy:4726`）完整落库。
  - Nginx `ingress-error.log` 零新增 `Permission denied` 与 `worker_connections` 告警，新 worker `Max open files = 65536`。

## 已知边界与后续观察

1. **`e2-standard-2`（1 核 2 vCPU）上的记忆/知识库慢查询与 CPU 余量**：消除 `cli_directory` 死循环后，GCP 台湾仍观察到 `app.workspace_memories` / `app.memory_documents` / `app.tool_calls` 相关的复杂 RLS 查询在 2 vCPU 并发下触发 2s `statement_timeout` / `transaction_timeout`（导致 `nex find` 偶发“服务暂时不可用”与后台任务竞争 `workflow` 锁）。建议后续将实例升配至 4 vCPU 并专项优化 `workspace_memories` / `tool_calls` 查询。
2. **既有测试基线说明**：`core-store` 全量 `cli_sessions` 测试中，`plans_bound_history_resync_and_live_queue_on_ten_thousand_rows` 因迁移 1007 新增的 `cli_agent_outbox_active_updated` 覆盖了旧断言期望的 `cli_pending_heads` 索引而失败，属既有变更无关项，其余 27/27 均通过。
