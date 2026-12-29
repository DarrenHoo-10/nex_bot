# Rust Core 统一 Edge 透明透传网关、多 wid W 与无感切流部署验收（2026-12-29）

## 发布范围与基线
- **发布分支**：`release/core-rust-unified-28916863-20261229`（基于 `dev` PR #232 `28916863d`，含发布期修复 `70f1bf15e`、`8367c9da4`）
- **部署目标**：仅 Core 侧（Mac Air 统一 Rust `core-edge` / 多 `wid` `core-service` / `core-admin` + 首尔 Nginx 入口切换）。**未触碰 Web UI、客户端安装包、Node Core（`cn.nexorai.nexbot-core`，PID `25485` 零改动零重启）及 `rust-canary`**。
- **构建模式**：标准无前缀 `Plain` 模式（`--features local-compose`，不带 `account-canary`），新签发令牌全部无前缀，同时完整兼容 `darrenAdmin` 存量 `nxf1_` 会话与设备令牌。

## 核心改动
1. **`core-store`（迁移 `1003_unified_edge_multi_account.sql`）**：新增 `control.account_route` 与按 `account_wid` 隔离的 `control.account_sessions`，解除单主账号 `singleton=1` 锁，支持 11 类非会话资源多账号路由与无前缀/历史令牌 hash 查找。
2. **`core-service` 多 `wid` 宿主**：单进程共享业务 listener，按验签 `RouteEnvelope.target.wid` 分发至独立 `PgStore` + 独立子取消令牌槽位，支持 loopback 受签名 `/internal/admin/workspaces/{wid}/activate|deactivate` 热启停与崩溃槽位首次恢复。
3. **`core-edge` 统一透明透传网关**：命中 `Active` 走多 `wid` `W`、`Draining` 返 `503 + Retry-After: 3`（绝不返 `401`）、未命中原样透明透传未改动 Node（`127.0.0.1:8799`，含 HTTP/SSE/WS）；支持密码登录按已迁邮箱分流及 `activate` 精准断开目标账号旧透传设备 WS。
4. **`core-admin unified-cutover`**：经 `G` 签名管理端点（`/stage`、`/import`、`/withdraw`、`/activate`）在单一 PG 写租约下安全编排无感切流，严格先确认 `W` 就绪再翻 `G`。

## 实测验证证据
- **本地离线全链路 E2E**：真实 PostgreSQL 17 + 真实 `core-edge (G)` + 多 `wid` `core-service (W)` + 模拟原版 Node/IdP 三账号测试 `unified_cutover` 通过（1/1，5.02s），验证排空 `503`、原无前缀 Cookie / `nxf1_` Bearer 零重登、精准断旧 WS 并复用原设备 Bearer 重连 `W`、其余在线账号零干扰及异常回退。
- **生产迁移预演与备份**：上线前对 `darrenAdmin` PG 库（`56436`）完成 `pg_dump -Fc` 全量备份（`187 MB`），在临时库 `rehearsal_unified_1003` 预演 `1003` 迁移与 `11` 条活跃会话投影（`nex_edge` 角色读取 `active|1`）通过后删库。
- **Mac Air 与公网核验**：
  - `local.nexbot.unified.serve`（`G:26101/26102/26104`、`W:26103/26105`）与 `local.nexbot.unified.relay`（首尔 `18796 → 26101`）启动无报错；`core-admin unified-cutover status` 确认 `darrenAdmin`（`e7179275-f003-483e-94f5-81627203d6de`）`state=active`、`routeEpoch=1`、`workspaceReady=true`。
  - 首尔 Nginx `/etc/nginx/conf.d/nexbot-relay.conf` 与 `/etc/nginx/nex-forward/selector.map` 备份至 `*.bak-20261229-pre-unified`，清除所有 `nxf1_` / `darrenadmin` 邮箱正则分流并切换主入口至 `nexbot_unified`（`127.0.0.1:18796`），`nginx -t && systemctl reload nginx` 成功；已下线原 `local.nexbot.forward.{serve,gate,relay}`。
  - 公网核验：`GET https://bot.nexorai.com.cn/health` → `200`（透明透传 Node）；`GET /` → `200`；未登录 `GET /api/state` → `401`；`GET /api/client/identity` → `200`。
  - `darrenAdmin` 在线设备 `MacBook Air (Rust Headless)`（`f90cf5ab-a7db-4de7-a076-694cc9b362bd`）在切流后 4 秒内凭原 `nxf1_` 设备 Bearer 自动重连上线（`connected: true, hc: ready`，PG `app.devices.last_seen_at` 实时刷新），零重登、零重配对。

## 验证边界与已知限制
- 未迁入 Rust 的旧 Node 账号：所有存量登录态、设备、配对及密码登录均 100% 透传正常；过渡期如在未登录状态下使用 Google/Apple/短信做全新登录，需等该账号迁入 Rust 后原生支持（或暂用密码登录）。
- `darrenhoomessi@gmail.com` 等剩余账号的无感迁移待下一步按本套管线执行。
