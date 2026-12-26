# Rust Core

Cargo 2024 工作区。公共入口 G 为 `core-edge`，工作区服务 W 为 `core-service`。两者共用 `http/` 的 Axum 适配器，各自加载域路由。未挂载的 API 返回旧版 404。G 默认监听回环 8800，W 在 Unix 使用私有目录中的 `CORE_SERVICE_SOCKET`，Windows 开发使用回环 8801。

## 写入边界

组 0 维护清单、锁文件、各 crate 根、公共合同、HTTP 适配器和总注册表。下表域负责人可写 `crates/core-{wire,domain,store}/src/domains/<模块>/`、`crates/core-admin/src/mapping/<模块>/`、所列 G/W 的 `src/domains/<模块>/` 和 `fixtures/Dxx/`，包括各自的 `mod.rs`。

| 组 | 目录与进程 |
|---|---|
| 1 | `core-store/src/postgres/`、`core-admin/src/import/`、`migrations/`。迁移 0001–0006 和接入说明见下文 |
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

## PostgreSQL 17

迁移由独立所有者通过 SQLx Migrator 单执行者应用在专用库。运行时不建表、不自动迁移。初始迁移只覆盖公共约束和示例依赖列，域负责人应以增量 SQL 增补专属字段与规则。

| 版本 | 内容 |
|---|---|
| 0001 | control.workspace、authority 与按登录名及 OID 固定的角色映射，撤销公共建表与临时表权限 |
| 0002 | 用户、Bot、任务与会话引用，消息、收据、同步游标、撤回、发件箱及 D10 读模型 |
| 0003 | 事务级当前区，强制 RLS 与按实际登录角色限制的策略 |
| 0004 | 领取、续约、写权守卫、不可变回执、事件函数、最小权限配置 |
| 0005 | 入口身份、撤销、路由和共享回执，导入批次、检查点、序号水位与封存 |
| 0006 | 规范会话事件、分支、检查点与待决工具 |

运维预建互不继承、无所有权或额外授权的登录名，登记 workspace 与 authority。迁移所有者调用 `SELECT control.provision($1,$2,$3)`，三个参数依次为 wid、登录名、用途。每个登录名只能绑定一个 wid 和用途。runtime 读写业务表，shadow 只读，import 只在 IMPORTING 阶段装载，edge 仅访问公共控制面。G 使用独立公共资源 wid，路由中的 target_wid 不授予业务访问权。新表执行 `control.protect` 和 `control.guard`，再重跑 provision。切换记录、进程存活通道与角色创建由运维控制器维护。不得把高权连接传给应用。激活 W 前必须装入 app.sync_head，恢复源游标、隐私代次和修订号。

锁顺序为公共资源 → 当前区 authority → 收据键 → 业务行和发件箱 → sync_head。相同层多个键按稳定顺序。读取用 REPEATABLE READ READ ONLY，写入先用事务局部 set_config 绑定 wid、切换号、双代次和实例，持有 authority 的 FOR SHARE 到提交。首笔业务写独占该行以登记 first_write_at，接管、续约、冻结也锁同一行。所有 DML 触发器复查数据库租期，提交前再查一次。取消时 SQLx Transaction 回滚，事务设置随之失效。触发器可能提前取得 sync_head，跨表变更须先锁完参与行。不要根据外部时间或序列号推断提交顺序。

用 `accept_delivery` 去重外部请求。发件箱在原事务内 enqueue，消费者按 kind 执行 claim_due 并提交，随后 sending 并提交，最后才在事务外调用网络，回写 finish 需原 attempt、代次、状态和有效期限。接管时自动恢复旧代次，定时调用 recover_effects 清理过期领取。claimed 可回 ready，sending 只能进入 unknown 等待核对，禁止按失败自动重发。

### 领域触发器

每个域按旧 SQLite 最终生效定义挂接。示例中表已存在时只加缺失的规则，禁止重复挂接。

```sql
SELECT control.protect('app.example');
SELECT control.guard('app.example');
CREATE TRIGGER example_state AFTER INSERT OR UPDATE OF title OR DELETE ON app.example
  FOR EACH ROW EXECUTE FUNCTION app.state_event();
CREATE TRIGGER example_private AFTER UPDATE OF content ON app.example
  FOR EACH ROW WHEN (OLD.content IS DISTINCT FROM NEW.content)
  EXECUTE FUNCTION app.privacy_event();
CREATE TRIGGER example_removed AFTER DELETE ON app.message
  FOR EACH ROW EXECUTE FUNCTION app.removed_event('agent');
```

state_event 在事务内锁定 sync_head、递增 revision 和游标并写无正文事件。removed_event 参数为 agent 或 group，写一条状态事件及对应 OLD.id。软删除、遗忘和替换用 WHEN 按旧条件拆分，与普通状态事件互斥。privacy_event 只增隐私代次，追加表可用 immutable。UPDATE OF 与值变更的语义不同。导入时仅经 `app.importing(wid)` 验证的批次可跳过派生行为。197 个永久规则和 10 个临时规则由各域按技术方案 §3 分别登记，预览修订、草稿失效、派活复查、任务终结等依赖域语义的规则由对应域实现，不能用通用状态事件替代。

## 导入与核对

完整样例见 `core-admin/src/import/preferences.rs`。在本域 mapping 下声明 `&[Mapping]`，提供来源和目标表名、按 SQLite 主键顺序列出的 keys、包含每个源列的 columns、可选 sequence 和逐行 validate。列用 `Column::new` 指定类型，可覆盖 target、nullable、convert。整数对应 bigint，布尔只收 0/1。密文用 Ciphertext，必须提供 Secrets 且禁止转换。目标表由框架注入 wid，冲突键为 wid 加映射后的主键。

```rust
let plan = Plan { wid, version: "v1", chunk_size: 512, secrets: None, seal: false };
let copies = [Snapshot { path, tables: preferences::TABLES }];
let report = plan.run(&import_pool, &copies, |_| true).await?;
```

- 只用冻结的 SQLite Backup API 独立副本。core.db 与 runtime.db 可按依赖顺序放进同一批。每个名字只能出现一次，当前内核按单表映射，未声明的表、虚表影子表、漏列、没有稳定主键或未合并 WAL 都阻断。域特有拆分、重建及非数据库文件清点须另行完成。
- 先核验 integrity_check、foreign_key_check 及模式，再按复合主键流式分页。COPY 到事务私有临时表后按区 INSERT SELECT。检查点与正式行原子提交。源值与目标反读值按类型、长度、NULL 标记各算 SHA-256，目标与转换结果逐块比对。逐表核对行数、外键孤儿、最大序号与 sqlite_sequence 高水位，next_seq 保存在 control.import_watermark。
- 进度回调返回 false 可在块边界中断。相同 wid、快照摘要、版本和块大小重跑时复查旧块，无需重写业务行。变更转换或校验时升级版本。导入只能在尚未激活的工作区进行，脏批由运维重建。完成全部域核对后用相同计划设 seal=true，封存后禁止重跑。Report 仅有批号、表数、块数、核对数、增加数与封存标志。
- 命令 `core-admin import-preferences <副本>` 只支持仅含 user_preferences 的样例副本，读取 CORE_RUST_IMPORT_DATABASE_URL、CORE_RUST_IMPORT_WID。完整源库缺任何映射会失败。
- `core-admin verify-secrets <私有目录> [旧工作区目录键]` 从标准输入逐行读取 Base64 密文，优先使用 NEX_CORE_VAULT_KEY，否则只读 vault-key.bin。省略目录键时使用原始根钥，传入旧区目录键时采用 workspaces.ts 的 HMAC 派生。仅输出成功与失败数，任何失败或空输入退出非零。禁止把密钥和密文写在命令行。

## 静态检查

在此目录运行。使用本地镜像时，给 check 和 clippy 子命令加 `--config <镜像配置路径>`。

```sh
cargo fmt --all --check
cargo check --locked --workspace --all-targets
cargo check --locked --workspace --all-targets --all-features
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
```

## Rust 测试

在获准的 Rust 测试环境运行 `cargo test --workspace --all-features -- --nocapture`。只接受 CORE_RUST_TEST_DATABASE_URL 指向本机名称含 test 的空测试库。未配置显式输出 SKIP。需要能创建独立测试库和无登录角色的本地测试管理员，每例单独建库、迁移，切换为受限身份执行测试，退出清理本例对象。严禁使用业务库、生产凭据或真实数据。
