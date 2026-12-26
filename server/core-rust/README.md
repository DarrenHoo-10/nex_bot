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

在本域目录声明 DTO、领域操作和仓库方法，再编辑处理器目录的 `mod.rs`。例如 D10 已在 W 注册，添加 `list.rs` 实现查询后只需写

```rust
mod list;
use crate::http::Route;
use axum::routing::get;

pub const ROUTES: &[Route] = &[Route {
    path: "/api/todos",
    methods: || get(list::handle),
}];
```

处理器用 `Extension<Call>` 获取截止时间与取消信号，用 `ApiError` 返回领域错误。授权方实现 `GrantVerifier`，写权方实现 `LeaseAuthority`。同一操作传递同一个 `&mut impl WriteTx`，新输入在提交前调用 `complete_input`，提交成功后再 ACK。合成样例见 `crates/core-store/tests/contracts.rs`。内存替身需显式启用 `core-store/test-support`，禁止用于生产。

## 静态检查

在此目录运行。使用本地镜像时，给 check 和 clippy 子命令加 `--config <镜像配置路径>`。

```sh
cargo fmt --all --check
cargo check --locked --workspace --all-targets
cargo check --locked --workspace --all-targets --all-features
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
```
