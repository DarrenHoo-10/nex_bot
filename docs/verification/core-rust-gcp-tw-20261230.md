# Rust Core 四项异常修复与 GCP 台湾云端独立上线验收（2026-12-30）

## 变更范围与发布基线

- **源提交（`dev`）**：`b76ff56bd7979ef8524932889128b3d80feb93bd`（[PR #248](https://github.com/DarrenHoo-10/nex_bot/pull/248)，叠加 `37b560dc0` Plain 模式强制校验）
- **发布分支**：`release/core-rust-gcp-b76ff56b-20261230`
- **发布类型**：仅 Rust Core（`server/core-rust/`），前端与四端客户端无变更（保持 `v0.9.120` 已验证版本）
- **独立代码审查**：`agy-4` 单轮只读审查 **PASS**（0 个 P0/P1；记录 4 项 P2 边界 TODO 供后续迭代：`net-guard.ts` 响应回调异常捕获与压缩流释放、`forward/baseline/capture.rs` callback 2 重复校验、`forward/baseline.rs` `SQLITE_BUSY` 映射）。

### 本次修复的 4 项 Rust Core 生产异常

1. **`pi-runner` 自包含化与 `bot man` 握手崩溃修复**（`5106b679f`、`2a52052c1`）：清除 `server/core-rust/pi-runner/` 对 `../../personal-os/*` 与 `shared/` 的外部相对依赖，`builtinPublicFetch` 显式传入 `agent: false` 阻止 `NODE_USE_ENV_PROXY=1` 绕过 connect-time DNS SSRF 校验；彻底消除云端独立运行时的 `runner exit stage=Handshake exit_code=Some(1)`。
2. **`forward-shadow` 增量同步冲突修复与脱敏诊断**（`7479e45d2`）：区分 SQLite 瞬态窗口竞争（降级为可重试 `Busy`）与 PG 目标真实拒绝（保留 `Conflict`），新增无路径/SQL/明文泄漏的封闭枚举诊断（`diag.rs`）。
3. **`jobs.rs` 消除 `busy` 250ms 重试风暴与 D25 精准标签**（`dcbc2e1b0`）：`acquire_job_permit` 改为 FIFO 协作排队 + 启动错峰 + 抖动指数退避（退避上限 30s），外部网络 I/O 任务改为 `Schedule::LongDue`，仅保留已退役的 `PUT /api/cli-agents/summary-settings` 为 503 并精准标注为 `D25 retired: PUT /api/cli-agents/summary-settings`。
4. **Rust Core CLI Vault 密钥卡片投影与实时推送闭环**（`37672ac4d`）：将未过期 pending `vault_requests`（`secret-fill` / `secret-reveal`）统一投影到 `/api/cli-agents`、`/api/cli-agents/requests`、WebSocket `sub.list` / `sub.session` 与 `cli_overview`，接入 `topics::VAULT_CLI` 与 `cli.requests` 队列实时广播、消卡及 `vault.wake` 唤醒回执。

---

## 架构与部署记录（首尔转发 + GCP 台湾纯运行时）

- **构建方式（严格不在云服务器编译）**：
  - 在 `mac-air` 上使用 `cargo-zigbuild 0.25.1` + `zig 0.17.1` 交叉编译 Linux `x86_64`（`x86_64-unknown-linux-gnu.2.39`，`--features local-compose` Plain 模式）：`core-edge`、`core-service`、`core-admin`，同步编译 `macOS arm64` `core-admin` 用于 `mac-air` 的 `forward-shadow`。
  - 上传至 `gcp-tw`（`/srv/nexbot-rust/release-b76ff56b/bin/`，软链 `/srv/nexbot-rust/current`），`ldd` 确认零缺失动态库，`unified-run.py --preflight` 通过（`PREFLIGHT_OK 9 19`）。
  - `gcp-tw` 仅保留纯运行时环境（Ubuntu 24.04.5、`PostgreSQL 17.12`、`Node.js v24.24.0`、4 GB Swap；移除 Rust 工具链）；`pi-runner` 与 `pdf.mjs` 使用 `pnpm-lock.yaml` 锁定生产依赖在无 `personal-os` 目录下实测冒烟通过（`GCP_PI_RUNNER_AND_PDF_SMOKE_OK=1`）。
- **零脑裂双库迁移与切换**：
  1. 停止 `mac-air` 的 `local.nexbot.unified.serve`（确认 `26101–26105` 端口归零，杜绝双写）。
  2. 备份 `mac-air` PG17 角色与两库（`nexbot_6e89ba2f571b4470a18563ba770a515a` 198 MB、`nexbot_72e29a06e5614934bf880568f8fc67f0` 17 MB）及 `workspaces/`、`state/`、`run/protection/` 至 `~/nex-work/rust-unified/backups/pre-gcp-cutover-20261230/`。
  3. 还原至 `gcp-tw` PG17（`UTF8` / `C` locale），在 `session_replication_role = 'replica'` 事务中完成跨集群 `control.principal.role_oid` / `control.shared_principal.role_oid` 重映射并清理旧机租约，以真实 `session_user` 校验三个角色（`nex_edge` / `nex_runtime_shared` / `nex_workspace`）`control.allowed(...)` 均为 `t`。
  4. 启动 `gcp-tw` 的 `nexbot-rust-unified.service`，本地校验 5 端口、`GET /health=200`、`/` HTML 字节一致、`/api/client/downloads`（全四端版本一致）、`/api/state=401`，以及 `core-admin unified-cutover status` 确认 `darrenAdmin` 与 `darrenhoomessi` 均为 `state=active`、`workspaceReady=true`。
  5. 切换首尔 Nginx（`/etc/nginx/conf.d/nexbot-relay.conf` 与 `/etc/nginx/nex-forward/selector.map`、`/etc/nginx/nex-forward/body-trust.pem`，均保留 `*.bak-20261230-pre-gcp-tw` 回滚副本）将 `upstream nexbot_unified` 指向 `gcp-tw` ZeroTier mTLS 入口 `https://10.73.236.119:26443`（TLS 1.3 双向严格验签、`keepalive 32`）。
  6. 升级 `mac-air` `forward-shadow/bin/run-sync-once.py` 至 `release-b76ff56b/bin/core-admin`。
- **老账号与检索模型桥接**：
  - 剩余 14 个未迁移账号的 `mac-air` Node Core（`cn.nexorai.nexbot-core`，PID `14856`）原样保留运行，由 `mac-air` → `gcp-tw` 的 3 条并行反向 SSH 隧道（`local.nexbot.gcp-tw.node-bridge.1/2/3` → `127.0.0.1:28791–28793` → 本地 Nginx LB `127.0.0.1:28799`）承接 `core-edge` 的 `passthrough_node` 透明透传。
  - Embedding（`28082→8082`）与 Rerank（`28081→8081`）经隧道 1 临时桥接至 `mac-air` 本地模型服务。
- **每日定时冷备**：
  - 启用 `nexbot-pg-backup.timer`（每日 04:15 Asia/Shanghai，保留 7 份），手动触发 `nexbot-pg-backup.service` 验证生成 `/srv/nexbot-rust/backups/pg-20261230-024811/`（`195M` + `21M` + `roles.sql` `8.2K`）。

---

## 线上验收证据

- **公网端点与资源字节校验（Windows 直连 `--noproxy "*"`）**：
  - `GET https://bot.nexorai.com.cn/health`：10/10 返回 `200`，JSON 包含 `attachmentStorage="oss"`、`accountWorkspaces=true`。
  - `GET https://bot.nexorai.com.cn/`：SHA-256 `a2599b0291be5c1517169e3f1338f716766234b22b57a495482bdb9216ac5dcc`（1356 B），与 `gcp-tw:/srv/nexbot-rust/ui/index.html` 逐字节一致。
  - `GET https://bot.nexorai.com.cn/assets/index-VdQM0N_1.js`：SHA-256 `84649b091785d75c7049ac5bc1b063ef11abf19cad57c8d664508bf285782225`（15423 B），逐字节一致。
  - `GET https://bot.nexorai.com.cn/api/state`：`401`；`POST https://bot.nexorai.com.cn/api/session`（空 `{}`）：`401` JSON（确认 `selector.map` 登录/注册路由经 mTLS 正常抵达 `gcp-tw`）。
  - `GET https://bot.nexorai.com.cn/api/client/downloads` 与 `/api/client/update?platform=mac&version=0.2.108`：返回 `windows=0.9.120`、`android=0.2.119`、`mac=0.2.109 (notarized=true)`、`ios=0.2.109`。
- **公网延迟对比（Windows 家庭宽带 → 首尔 → 后端）**：
  - 迁云前（经 Mac Air 单隧道 ZeroTier）：`193 ms – 1487 ms`（21.8% TCP 重传尖峰）。
  - 迁云后（首尔 → GCP 台湾 ZeroTier 45ms 专线 mTLS）：HTTP Keep-Alive 稳态 10 次连续 `/health` **`72.6 ms – 76.2 ms`（中位 `75.5 ms`）**，新建 TLS 连接 10 次中位 `179.2 ms`。
- **运行态与邻近服务检查**：
  - `gcp-tw`：`nexbot-rust-unified.service`、`nexbot-mtls-ingress.service`、`postgresql.service`、`nexbot-pg-backup.timer` 全为 `active`；可用内存 `4.6 GiB`、磁盘余 `55 GB`（占用 29%）；PG 连接数约 `40 / 100`；同机 `nex-stock`（`10.73.236.119:8000`）与 `xray`（`*:443`）未受影响。
  - `service.log`：无 `runner exit stage=Handshake`，D25 精准标注 `D25 retired: PUT /api/cli-agents/summary-settings`，`busy` 重试已按指数退避收敛至 30s（约 5.3 KB / 3.5 分钟，远低于此前每秒数十行的刷屏风暴）。
  - 首尔 Nginx：切流后（`21:46:15` 之后）`nexbot-relay.error.log` 零新增错误，`access.log` 显示线上 HTTP 200 与 WebSocket 101 正常流向 `peer=10.73.236.119:26443`。

---

## 验收边界与后续计划

1. **老账号按计划分两步迁移**：本次仅将 `darrenAdmin`、`darrenhoomessi`、新注册账号及官网 UI 迁至 `gcp-tw`；剩余 14 个老账号继续由 `mac-air` Node Core 提供服务（经 3 条并行隧道透传），待观察约 1 天确认无异常后再合入共享 PG 库并下线 `mac-air` Core。
2. **SiliconFlow 云端 Embedding/Rerank 暂缓**：用户提供的两枚新版 `pk-` 密钥当前均被硅基流动上游返回 `401 code=30014 (Token is invalid)`，故本次上线继续通过 `mac-air` 加密隧道临时复用本地 `8081`/`8082` 服务，待上游密钥可用后无缝切换。
3. **4 项 P2 边界 TODO**：保留在 `agy-4` 审查记录中，留待后续迭代收口。

---

## 事后复盘补充（2026-12-30）

本次切换完成后的初始验收仅重点核对了 `/health` 延迟与静态资源哈希，未对上线后真实业务流量做持续 3–5 分钟的核心指标观测，遗漏了三项上线即暴露的线上故障（随后已由热修 [PR #252](https://github.com/DarrenHoo-10/nex_bot/pull/252) / [PR #254](https://github.com/DarrenHoo-10/nex_bot/pull/254) 修复，详见 [core-rust-cli-directory-batch-20261230.md](core-rust-cli-directory-batch-20261230.md)）：

1. 非 root `ingress-nginx.conf` 未配置可写 `*_temp_path` 与 `worker_rlimit_nofile 65536`，导致大请求体 POST 报 `Permission denied` 500 且 `ingress-error.log` 暴涨；
2. `pg_restore` 迁库后未执行全库 `ANALYZE`；
3. 在 GCP 台湾 2 vCPU 上 `PgWrite::cli_directory` 逐条写入 802 条会话撞穿 2s `transaction_timeout`，引发 DCP 反复掉线重连、`/api/state` 飙升至 1.8–3.2s 与主机高负载。

针对本次事故，已将**发布后线上核心指标持续观测与异常止血硬门禁**正式写入仓库根目录 `AGENTS.md` 与 `docs/verification/README.md`，要求后续所有发布 Agent 必须逐项观测达标后方可收尾与合入 `main`。
