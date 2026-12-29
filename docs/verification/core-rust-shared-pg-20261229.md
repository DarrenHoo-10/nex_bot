# Rust Core 共享单 PG 库、全局共享连接池、热激活持久化与 team_snapshot 修复部署验收（2026-12-29）

## 发布范围与基线
- **发布分支**：`release/core-rust-shared-771d3393-20261229`（基于 `dev` PR #236 `771d3393d`，含发布期测试适配提交 `ac33d5ed7`、`477cc0492`、`608e46846`）
- **部署目标**：仅 Rust Core 侧（Mac Air 统一 Rust `core-edge` / 多 `wid` `core-service` / `core-admin` 升级至 `release-608e4684`）。**零改动 Node Core（`cn.nexorai.nexbot-core`，PID `25485` 零改动零重启）、零改动已发布迁移 `0001`–`1003`、未触碰 Web UI、客户端安装包、`rust-canary`、`NexBot.app` 及 macOS Keychain**。
- **构建产物**：`mac-air:~/nex-work/rust-unified/release-608e4684`（`SOURCE_COMMIT=608e46846db1557e6530915703ffa2080ec70f3e`）。

## 核心改动
1. **`core-store` 与迁移 `1004_shared_multi_workspace.sql`**：
   - 新增 `control.shared_principal` 与 `control.provision_shared(wid, role)`，支持共享多租户运行时角色按 `wid` 授权并隔离 RLS（含 `app.memory_privacy_required(uuid,text)` 补授与 `nex_controller`/`nex_return_reader` 对 `1003`/`1004` 新表权限回填）。
   - `PgStore` 新增 `connect_shared_pool`、`from_shared_pool`、`pin_shared_workspace`，多 `wid` 复用同一有界连接池并通过会话/事务级 `app.wid` 强隔离。
2. **`core-service` 多 `wid` 宿主与 `team_snapshot` 修复**：
   - `MultiWorkspaceHost` 支持可选全局共享 `PgPool`（`shared_database_url`、`shared_pool_max_connections`、`shared_pool_idle_timeout_secs` 及 `workspace.json` `shared_db: true`），兼容历史每库独立池模式（`shared_db: false`）。
   - 新增原子持久化状态文件 `state_file`（`0600`、临时文件 `fsync` + `rename`），启动时与静态 `workspaces` 按同 `wid` 取高 `epoch` 合并，消除重启后热激活账号丢失问题。
   - 修复 `Hub::team_snapshot` 与 `enrich_team_snapshot` 补齐在线/离线设备 `status`、`name`、`platform`、`team`、`catalogs`、`accounts`、`accountCatalogs` 与 `needsUpgrade`，修复 Rust Core 侧 `nex devices`、`nex agents`、`nex models` 与跨设备 `--cwd` 校验。
3. **`core-admin` 单账号合库导入与存量子账号兼容**：
   - 新增 `core-admin shared-import <import|verify|activate>`，支持将单个 Node SQLite 账号安全合库导入已运行的共享多租户 PG 库，并输出 `SealedSharedWorkspaceProof` 供 `unified-cutover` 校验。
   - 补齐真实子账号 SQLite 兼容处理：`deleted_subjects` 映射、`devices.revoked_at` 存在性检查与孤立 `cli_agent_images` 容错。

## 实测验证证据
- **Mac Air 真实 PG17 全量测试（隔离临时 PG17 实例 `56499`，基线 `608e46846`）**：8 组测试全部通过（退出码 `0`）：
  - `core-store`（`CORE_RUST_TEST_DATABASE_URL`）：`shared_pg`（5/5）、`account_routes`（3/3）
  - `core-service`（`--features local-compose`）：`compose::multi::tests`（7/7）、`team_snapshot`（1/1）
  - `core-admin`：`shared_import::tests`（2/2，真实 PG17 + `REVOKE EXECUTE ... FROM PUBLIC` 加固验证）、`unified_cutover::tests`、`mapping::identity::directory`、`forward::baseline::tests`
- **生产全量备份与克隆库 1004 预演**：
  - 备份至 `mac-air:~/nex-work/rust-unified/backups/pre-shared-20261229/`（含 `cfg/`、`workspaces/`、`unified-run.py`、`roles.sql` 及两套线上 PG17 库全量 SQL 备份 `494 MB` + `16 MB`）。
  - 在隔离加固 PG17 克隆库上完整预演 `1004_shared_multi_workspace.sql` + `control.provision_shared('e7179275-f003-483e-94f5-81627203d6de', 'nex_runtime_shared')`，9 项权限与 RLS 断言全部返回 `t`。
- **Mac Air 生产无感切换与实测核验**：
  - 首次切换因部署脚本本地探活 `127.0.0.1:26101` 漏传 `Host: bot.nexorai.com.cn` 触发自动回滚机制并完整恢复；补传 `Host` 头后通过脱离式 `nohup` 租约安全切换（`launchctl bootout` → 等 15s PG 租约自然过期 → `launchctl bootstrap`）一次成功（`DEPLOY_608E4684_VERIFIED_OK=1`，耗时 31s）。
  - `core-admin unified-cutover status` 确认两账号全部就绪：
    - `darrenAdmin`（`e7179275-f003-483e-94f5-81627203d6de`）：`state=active`、`routeEpoch=1`、`workspaceReady=true`（已启用 `shared_db: true`）。
    - `darrenhoomessi`（`63d3520c-df18-4726-9d8b-fa1770b78ab2`）：`state=active`、`routeEpoch=2`、`workspaceReady=true`（`service-multi.json` 静态 `workspaces` 仅列 `darrenAdmin`，实证 `state_file` 启动合并恢复生效）。
  - PG17 连接核验（`pg_stat_activity`）：`nexbot_6e89ba2f571b4470a18563ba770a515a` 仅由 `nex_runtime_shared`（共享池上限 `20`）与 `nex_edge` 连接，`nex_workspace` 连接数为 `0`；`nexbot_72e29a06e5614934bf880568f8fc67f0` 保持兼容每库池（`nex_workspace` `8` 连接）。
  - 入口与公网核验：`127.0.0.1:26101`（带 `Host: bot.nexorai.com.cn`）与 `https://bot.nexorai.com.cn` 均返回 `/health=200`、未登录 `/api/state=401`；`service.log` 稳态无新增报错；Node Core PID `25485` 全程未变。
  - 线上 `team_snapshot` 实测（Windows 客户端 `darren-win-1` 直连 Rust Core）：`nex devices` 正常返回 `"darren-win-1" · windows · 本机 · 在线 · agy、claude、codex、zcode`；`nex agents`、`nex models agy`、`nex models codex` 均实时返回完整模型目录。

## 验证边界与已知限制
- `darrenhoomessi` 目前暂维持独立 PG 库运行以保持双模式共存验证；后续全量迁移剩余 Node 账号时，将通过 `core-admin shared-import` 直接合库迁入共享 PG 库并共用 `nex_runtime_shared` 全局连接池。
- 本次未变更 Web UI 或客户端安装包，各端版本号与下载入口保持当前已验证版本不变。
