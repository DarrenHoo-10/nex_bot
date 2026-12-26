# Rust Core

Cargo 2024 工作区。公共入口 G 为 `core-edge`，工作区服务 W 为 `core-service`。两者共用 `http/` 的 Axum 适配器，各自加载域路由。未挂载的 API 返回旧版 404。G 默认监听回环 8800，W 在 Unix 使用私有目录中的 `CORE_SERVICE_SOCKET`，Windows 开发使用回环 8801。

## 写入边界

组 0 维护清单、锁文件、各 crate 根、公共合同、HTTP 适配器和总注册表。下表域负责人可写 `crates/core-{wire,domain,store}/src/domains/<模块>/`、`crates/core-admin/src/mapping/<模块>/`、所列 G/W 的 `src/domains/<模块>/` 和 `fixtures/Dxx/`，包括各自的 `mod.rs`。

| 组 | 目录与进程 |
|---|---|
| 1 | `core-store/src/postgres/`、`core-admin/src/import/`、`migrations/`。0001–0003 为待审草案，尚未应用 |
| 2 | D01 `public_assets` G、D02 `identity` G/W |
| 3 | D06 `bots` W、D07 `conversations` W、D08 `runtime` W、D15 `models` W，另管 `core-runner/src/supervisor/` |
| 4 | D03 `sync_push` G/W、D04 `devices` W、D05 `dictation` G/W、D14 `attachments` W |
| 5 | D09 `approvals` W、D10 `todos` W、D11 `routines` W、D12 `jobs` W、D13 `groups` W、D16 `vault` W |
| 6 | D17 `connectors` W、D18 `shared_feishu` G、D19 `feishu` W、D20 `wecom` G/W、D21 `finance` G/W、D22 `external_bots` W |
| 7 | D23 `teams` W、D24 `cli_environment` W、D25 `cli_sessions` W |
| 8 | D26 `library` W、D27 `memory` W |
| 9 | `ops/`、`core-admin/src/switch/` 和跨域夹具 |

## 接入一个域

G 与 W 分别持有 `EdgeState` 和 `WorkspaceState`。组合根用 `AppState::new(shutdown, config, store, auth)` 注入配置、时钟、每区独立的 `PgStore` 与受信的 `RequestAuth`。G 解析凭据，W 通过组 2 的 `GrantVerifier` 复验原始签名、目标 W、方法、路由模板、有效期、nonce、会话版本和撤销。没有配置这两个适配器时，两个入口都用 `AppState::locked` 拒绝受保护请求。禁止从客户端头直接构造 `WorkspaceContext`。

```rust
use crate::http::Route;
use axum::routing::{get, post};

pub const ROUTES: &[Route] = &[
    Route::new("/api/todos", || get(list)),
    Route::new("/api/todos/save", || post(save)),
];
```

- 未标注的路由先鉴权，非 GET/HEAD/OPTIONS 还要先得到有效写权。用 `.write()` 标记也需要写权的读方法。公开路由必须单独调用 `.public()`，不能和私有方法放在同一个声明。Webhook 仍需验签。
- 参考 `core-service/src/domains/todos/mod.rs`。通过 `State(state): State<WorkspaceState>`、`Extension(ctx): Extension<WorkspaceContext>`、`Extension(fence): Extension<WriteFence>`、`Extension(call): Extension<Call>` 按需提取。处理器调用 `state.store()?.read(&ctx).await?` 或 `write(&ctx, &fence)`。D10 按旧版校验 local-owner，单次查询投影附件、日志、任务与遗忘，按上海日期补空日期。返回 `legacy(...)` 或 `ApiError`。
- 仓库只在 core-store 内对 `PgTx<M: Send>` 添加读方法，对 `PgWrite` 添加写方法。查询用 `&mut *self.sql`，显式绑定 `self.context().wid()`。SQLx 错误经 `postgres::db_error` 脱敏。跨域传同一个 `&mut PgWrite`，由最外层依次 reserve_input、调用各域、complete_input、append_event（触发器已写则只读 cursor）、enqueue、commit、ACK。事务内不等网络。
- `tx.notify_on_commit("todos")` 在提交成功后唤醒 `state.store()?.subscribe()` 的本进程订阅者。按 wid 过滤，通知丢失或滞后时重读数据库。跨进程副作用靠带稳定键的 outbox 和回执恢复。
- 每域可声明 `&[http::jobs::Job]`，控制器用受信任务授权调用 `jobs::start(&state, &ctx, jobs)` 并持有返回的 JoinSet。写明 Owner、Every 或 Due、取消或限时排空。回调先执行 Recover 核对未决意图，再执行 Tick。Due 每次返回下一唤醒时间。控制器每 5 秒调用 `PgStore::renew`，失去本机授权或续约失败须取消 Permit 与流。每个任务在启动、唤醒和运行期间校验写权，不能派生无人监管的工作。
- 90 秒只限制首响应。SSE 自动在停机时结束，WebSocket 用 `http::websocket(upgrade, call, drain, |socket| Box::pin(...))`，从 `Extension<http::Drain>` 取 drain，在关闭时发送 Close 并等待升级任务退出。长流内按会话重新授权，使用独立的操作期限。

## 静态检查

在此目录运行。使用本地镜像时，给 check 和 clippy 子命令加 `--config <镜像配置路径>`。

```sh
cargo fmt --all --check
cargo check --locked --workspace --all-targets
cargo check --locked --workspace --all-targets --all-features
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
```
