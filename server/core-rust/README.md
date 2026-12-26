# Rust Core

Cargo 2024 工作区。公共入口 G 为 `core-edge`，工作区服务 W 为 `core-service`。两个进程共用 `http/` 的 Axum 适配器，分别加载状态、授权、存储与路由。

| 入口 | Unix | Windows 开发 |
|---|---|---|
| G 公网 | `CORE_EDGE_ADDR`，默认 `127.0.0.1:8800` | 同左 |
| G 内部 | `CORE_EDGE_INTERNAL_SOCKET` | `CORE_EDGE_INTERNAL_ADDR`，默认 `127.0.0.1:8802` |
| W | `CORE_SERVICE_SOCKET` | `CORE_SERVICE_ADDR`，默认 `127.0.0.1:8801` |

地址使用 IP 和端口，Windows 两个私有入口只允许回环。Unix 私有入口必须指定不同的绝对路径，父目录须为私有目录（如 0700）。启动持目录锁探测旧 socket，仅在连接明确被拒且设备号和 inode 仍相同时清理。已有监听器、符号链接或其他文件均阻止启动。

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

G 的公网请求依次匹配各域 `ROUTES`、D02 `identity::PROXY_ROUTES`、未命中的 `/api/*` 鉴权与 404、D01 `public_assets::STATIC_ROUTES`。代理和静态层可分别注册通配路由。匹配后即归该处理器，即使返回 404 也不会换后端。G 的本机入口只装载 `INTERNAL_REGISTRY` 中各域的 `INTERNAL_ROUTES`。W 使用自身 `ROUTES`。组 2 负责实现代理、静态资源和实际签名授权，未接线时 `AppState::locked` 拒绝受保护请求。

### 授权与请求号

组合根用 `AppState::new(shutdown, config, store, auth)` 注入 `EdgeState` 或 `WorkspaceState`。`RequestAuth::authorize(route, parts, call)` 只能访问请求头、方法、URI 和扩展。G 丢弃外来 `x-request-id`，签发时从 `parts.extensions.get::<RequestId>()` 取新 UUID。W 的授权适配器取出原始信封和签名，调用 `verifier.check(SignedEnvelope { raw, signature }, parts.method.as_str(), route, call).await`。`route` 是本次匹配的 `RouteId`，信封内 `route` 为 `GET /api/things/{id}` 这样的“方法 空格 模板”。

`GrantVerifier::verify(request, call)` 必须对 `request.signed.raw` 和 `request.signed.signature` 验签，再核对本地目标、nonce、撤销与实时权限。用目录事实调用 `request.grant(destination, principal, capabilities, cut_epoch, session)`。用户传 `Some(Session { id, version })`，设备、外部 Bot、无会话回调分别用 `Principal::Device`、`ExternalBot`、`Callback` 和 `None`。公共校验拒绝会话字段缺半、空 ID、版本不符或主体类型不符。成功后 `ctx.session()` 保留会话，W 的 `Extension<RequestId>` 与响应头沿用已验证的 `ctx.request_id()`。不得从客户端头直接构造上下文或写权。

### 读、写与流式接口

以下为 W 的注册示例，分别放在 D10、D25 对应域。读接口见 `core-service/src/domains/todos/mod.rs`。写入示例的 `SaveTodo`、`save_todo` 和流示例的 `serve_cli` 由域实现。

```rust
use crate::{WorkspaceState, http::{self, ApiError, Drain, LegacyJson, Route, StreamContext, Timeout, legacy}};
use axum::{Extension, extract::{State, ws::WebSocketUpgrade}, response::Response, routing::{get, post}};
use core_domain::access::{WorkspaceContext, WriteFence};
use core_store::{Store, WriteTx};
use core_wire::public::LegacyResponse;

pub const ROUTES: &[Route] = &[
    Route::new("/api/todos", Timeout::Normal, || get(list)),
    Route::new("/api/todos/save", Timeout::Normal, || post(save))
        .body_limit(256_000).errors(http::errors::api),
    Route::new("/api/cli-agents/stream", Timeout::Stream, || get(stream))
        .errors(http::errors::cli),
];

async fn list(
    State(state): State<WorkspaceState>,
    Extension(ctx): Extension<WorkspaceContext>,
) -> Result<Response, ApiError> {
    let owner = core_domain::domains::todos::owner(&ctx)?;
    let today = core_domain::domains::todos::today((state.config()?.now)())?;
    let mut tx = state.store()?.read(&ctx).await?;
    let items = tx.list_todos(owner, &today).await?;
    Ok(legacy(LegacyResponse { status: 200, body: serde_json::json!({"items":items}) }))
}

async fn save(
    State(state): State<WorkspaceState>,
    Extension(ctx): Extension<WorkspaceContext>,
    Extension(fence): Extension<WriteFence>,
    input: LegacyJson<SaveTodo>,
) -> Result<Response, ApiError> {
    let owner = core_domain::domains::todos::owner(&ctx)?;
    let mut tx = state.store()?.write(&ctx, &fence).await?;
    let saved = tx.save_todo(owner, input.value).await?;
    tx.notify_on_commit("todos");
    tx.commit().await?;
    Ok(legacy(LegacyResponse { status: 200, body: saved }))
}

async fn stream(
    upgrade: WebSocketUpgrade,
    Extension(ctx): Extension<WorkspaceContext>,
    Extension(connection): Extension<StreamContext>,
    Extension(drain): Extension<Drain>,
) -> Response {
    http::websocket(upgrade, connection.clone(), drain, move |socket| {
        Box::pin(serve_cli(socket, ctx, connection))
    })
}
```

### 每条路由的策略

- `Route::new(path, timeout, methods)` 默认鉴权，非 GET/HEAD/OPTIONS 还需写权。`.write()` 让读方法也领取写权，`.authenticate_only()` 适用于已鉴权且不在本地写入的代理。`.public()` 明确跳过鉴权，独立声明，禁止混入私有方法。以正文为凭据的公开入口仍须在域内完成校验。
- `Timeout::Normal` 首响应 90 秒，`Long` 330 秒（给 300 秒上游操作留余量），`Upload` 600 秒。这三类从 `Extension<Call>` 取期限。`Stream` 限握手或首响应 90 秒，只注入 `Extension<StreamContext>`。SSE 和 WS 循环内每次复验都重新调用 `connection.operation()` 得到 5 秒的 `Call`。停机或流关闭取消挂起操作，SSE 自动结束，WS 发送 Close，15 秒未排空则警告后正常退出。
- 鉴权和跨站检查先于读体。旧版检查 JSON 类型的写接口显式加 `.csrf(http::Csrf::Json("无效的账号请求"))`，只拒绝跨站的接口用 `.csrf(http::Csrf::SameSite("无效的跨站请求"))`。按原接口填写 403 文案，英文通用错误可传空串。`LegacyJson<T>` 忽略 Content-Type，只接受 JSON 对象，保留 `value` 和 `raw`。Vault 的可选正文用 `VaultJson<T>`，空白按 `{}` 处理。路径和查询使用 `LegacyPath<T>`、`LegacyQuery<T>`。原始正文用 `BoundedBody`，先核对监视器或凭据，再 `body.read().await?`。GitHub 用原始字节验签。
- `.body_limit(字节数)` 默认 256000，分块和原始流同样受限。`.errors(fn(CoreError) -> Response)` 默认 `http::errors::api`，可传本域函数。处理器用 `Result<Response, ApiError>` 和 `?`，显式响应（含纯文本）原样保留。`CoreError::InputMismatch` 返回 400，`Conflict` 返回 409。`CoreError::Cli { code, message }` 允许设备文案或空串，动态文案用 `.into()`，禁止传入诊断或凭据。

| 旧接口 | 上限（字节） | `http::errors` 中的函数 |
|---|---:|---|
| 普通 / Bot 输入、会话输入、话题输入 | 256000 | `api`、`conversation_input`、`topic_input` |
| 附件归档、群上传 / 附件 / 飞书贴纸导入 | 8390656、36000000 | `api` |
| Bot 头像、飞书贴纸创建 | 15000000 | `image_upload` |
| Vault | 64000 | `vault` |
| CLI 操作、图片读取 | 256000 | `cli`、`cli_image` |
| CLI 附件、媒体上传 | 8388608、26214400 | `cli_attachment`、`cli_media_upload` |
| GitHub Webhook | 256000 | `github`，失败统一返回 `accepted: false` 和 `reason` |

### 事务和任务

- 仓库只在 core-store 内对 `PgTx<M: Send>` 添加读方法，对 `PgWrite` 添加写方法。查询用 `self.connection()`，显式绑定 `self.context().wid()`。SQLx 错误经 `postgres::db_error` 脱敏。跨域传同一个 `&mut PgWrite`，由最外层依次 reserve_input、调用各域、complete_input、append_event（已有触发器时省略）、enqueue、commit、ACK。事务内不等网络。
- `tx.notify_on_commit("todos")` 在提交成功后唤醒 `state.store()?.subscribe()` 的本进程订阅者。按 wid 过滤，通知丢失或滞后时重读数据库。跨进程副作用靠带稳定键的 outbox 和回执恢复。
- 每域可声明 `&[http::jobs::Job]`，控制器用受信任务授权调用 `jobs::start(&state, &ctx, jobs)` 并持有返回的 JoinSet。写明 Owner、Every 或 Due、取消或限时排空。回调先执行 Recover 核对未决意图，再执行 Tick。Due 每次返回下一唤醒时间。公共监督器负责续约及撤权。每个任务在启动、唤醒和运行期间校验写权，不能派生无人监管的工作。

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

锁顺序为公共资源 → authority → 收据键 → 业务行和发件箱 → sync_head。读取用 REPEATABLE READ READ ONLY，写事务设置 2 秒 transaction_timeout。接管、冻结（control.freeze）和改变切换代次先在 authority 取 FOR UPDATE，等旧写事务结束后复核。写者首次登记前直接取 FOR NO KEY UPDATE，稳态持 FOR SHARE，首笔实际变更才登记 first_write_at。租约期限在 control.lease，续约只在 authority 取 KEY SHARE 并更新独立租约行。控制器禁止绕过此顺序直接换代。写权按语句核对，RLS 和 wid 不可变规则保护每行。PgTx 的领域仓库调用 self.connection()，只有最外层 WriteTx::commit 消费事务。

G、W 用 http::supervise 包住服务，配置存储后启动领取一次，5 秒续约，200 毫秒检查墙钟和单调时钟。Busy 可在剩余租期内重试，StaleFence、撤权、墙钟倒退或超过 15 秒不能续约时取消 Permit 并停止任务、SSE、WS，排空后错误退出，由 launchd 换新 boot。validate 是只读检查。已领取的进程在中间件发放本地 fence，实际业务事务仍要验证 PG 写权。

`append_event` 返回 `Result<()>`，只登记意图，最终游标从 commit().await?.cursor 获取。直接 DML 同样由延迟约束触发器处理。显式事件保持登记顺序，state 每事务最多一条，排在末尾。一次提交的隐私变化共享一个新的 privacy_epoch，撤回自动带上生效后的代次与 state 游标。业务代码不能提前执行 SET CONSTRAINTS 或手动写 sync_head。

发件箱 enqueue 与业务写同事务。claim_due 和 sending 分别提交后才发出请求。sending_for 用 Duration 按调用类型覆盖默认 120 秒。finish 接受同代同 attempt 仍为 sending 的迟到回执，只有明确未执行才传 Outcome::RetryNotExecuted，按 1、2、4、8 秒退避，第 5 次失败终止。接管与 recover_effects 将未发出的 claimed 退回 ready，sending 变 unknown。unknown_attempt 查询待核对的尝试号，用 reconcile 传入原键、尝试号、操作者、证据引用和 Decision::ConfirmedSent 或 ConfirmedNotExecuted { retry }。无结论时保持 unknown。控制表 effect_decision 记下裁决。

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

state_event、privacy_event 和 removed_event 在事务末合并，removed_event 参数为 agent 或 group。行触发器按旧语义设置 WHEN，整条语句只需一个变化标记时可参考 preferences_insert 传递 changed 过渡表。UPDATE OF 与值变更的语义不同。导入时仅经 `app.importing(wid)` 验证的批次可跳过派生行为。197 个永久规则和 10 个临时规则由各域按技术方案 §3 分别登记，预览修订、草稿失效、派活复查、任务终结等依赖域语义的规则由对应域实现，不能用通用状态事件替代。

### 提交事件与对账

下例使用同一笔 PgWrite 登记显式事件并提交。已有状态触发器的操作直接提交即可。对账需要传入核对过的证据引用，不要将原始回包写入审计。

```rust
use core_store::{WriteTx, events::{Change, Cursor, EffectKey}, postgres::{Decision, PgWrite}};

pub async fn commit_change(mut tx: PgWrite, change: Change) -> core_domain::Result<Cursor> {
    tx.append_event(change).await?;
    Ok(tx.commit().await?.cursor)
}

pub async fn confirm_sent(
    mut tx: PgWrite, key: &EffectKey, actor: &str, evidence: &str, receipt: &str,
) -> core_domain::Result<()> {
    let attempt = tx.unknown_attempt(key).await?.ok_or(core_domain::CoreError::Conflict)?;
    tx.reconcile(key, attempt, actor, evidence, Decision::ConfirmedSent(receipt)).await?;
    tx.commit().await?;
    Ok(())
}
```

## 导入与核对

域内声明 `&[Mapping]`，按源库将各域切片拼在一起。以下示例适用于仅含偏好表和 schema_migrations 的独立副本。其余类型、拆分和合并见 `crates/core-admin/src/import/tests.rs` 的 TYPES 与 OTHERS。

```rust
use core_admin::import::{Column, Disposition, Error, Kind, Mapping, Plan, Report, Snapshot, Value};

pub const PREFS: &[Mapping] = &[Mapping {
    validate: |row| match (row.get("key")?, row.get("version")?, row.get("value_json")?) {
        (Value::Text(k), Value::Integer(1..), Value::Text(s))
            if !k.is_empty() && serde_json::from_str::<serde_json::Value>(s).is_ok() => Ok(()),
        _ => Err(Error::Invalid),
    },
    ..Mapping::copy("user_preferences", "app.user_preferences", &["key"], &[
        Column::new("key", Kind::Text),
        Column::new("value_json", Kind::Text),
        Column::new("version", Kind::Integer),
        Column::new("updated_at", Kind::Integer),
    ])
}];

pub async fn load(
    pool: &sqlx::PgPool, wid: uuid::Uuid, path: &std::path::Path,
) -> core_admin::import::Result<Report> {
    let metadata: &[Mapping] = &[Mapping::omit("schema_migrations", Disposition::Skip)];
    let tables = [PREFS, metadata].concat();
    let files = [Snapshot { path, tables: &tables }];
    let plan = Plan { wid, version: "v1", chunk_size: 512, secrets: None, seal: false };
    plan.run(pool, &files, |_| true).await
}
```

- 只读冻结的 SQLite Backup API 副本。规范化父目录后拒绝末段链接、非常规文件和带 `-wal` 或 `-journal` 的快照。先检查完整性、源外键和列清单。SQLite 内部表由内核处理，sqlite_sequence 参与序号水位核验。其他表缺任何一张都会失败。
- Copy 是默认处置。FTS 虚表及每张影子表逐个用 `Mapping::omit(name, Disposition::Rebuild)` 登记，实际重建由对应域完成。Skip 明确排除。Archive 必须提供真实归档目标和列映射。Split 为同一源表声明多项映射，Merge 为多个来源声明同一目标，均用 `Mapping { disposition: …, ..Mapping::copy(…) }` 设置。合并必须通过源键或派生列避免目标主键碰撞。
- keys 按 SQLite 主键顺序，确实无主键时使用 `&["rowid"]` 并映射或显式忽略 rowid。逐列声明 source、target、nullable 和 convert，`ignored` 列出省略的源列，`defaults` 声明由 PG 默认值补齐的目标列。filter 和 `Column::derived` 用原始源列名取值，validate 按转换后的目标列名取值。空键、重复键、无效 UTF-8、文本 NUL、非有限数均阻断。
- Integer 默认限制 JS 安全范围，InternalI64 仅供内部计数，Int4 校验 32 位范围。Boolean 只收 0/1，Jsonb 接收 JSON 文本，Uuid 接收 UUID 字符串，Timestamptz 接收 Unix 毫秒或 RFC3339，TextArray 接收 JSON 字符串数组。Ciphertext 禁止转换，空表或全 NULL 仍须配置 Secrets。根钥、派生密钥及解密缓冲区使用 zeroize 清理。
- 目标默认 app，也可指定 control 公共业务表。只向当前 IMPORTING 区开放公共导入，写入还要匹配未封存批次。框架注入 wid，按 PG 实际主键反读，支持仅含 wid 的头表。首次块不忽略冲突，按类型、长度和 NULL 计算摘要校验。报告的 mappings 逐项列出快照编号、来源、去向、处置、忽略列、默认列、扫描行数和过滤行数，不含数据内容。
- 普通表按依赖顺序导入，每页与检查点原子提交。遇到第一个带可延迟外键的目标后，将该表和余下表放进同一事务，允许跨块和跨表前向引用。全部装入后按目标合计行数、核对孤儿、最大序号和水位，最终检查延迟约束并提交。导入事务上限 300 秒。已提交的普通块支持断点重跑，延迟组失败则整组重做。
- 批号绑定 wid、快照摘要、版本和块大小。改变表顺序、过滤、转换或校验规则时升级版本。相同计划重跑复查已提交块，核验完成才用 `seal=true` 封存。脏批由运维清理重建。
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
