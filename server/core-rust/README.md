# Rust Core

Cargo 2024 工作区。公共入口 G 为 `core-edge`，工作区服务 W 为 `core-service`。两个进程共用 `http/` 的 Axum 适配器，分别加载状态、授权、存储与路由。

| 入口 | Unix | Windows 开发 |
|---|---|---|
| G 公网 | `CORE_EDGE_ADDR`，默认 `127.0.0.1:8800` | 同左 |
| G 内部 | `CORE_EDGE_INTERNAL_SOCKET` | `CORE_EDGE_INTERNAL_ADDR`，默认 `127.0.0.1:8802` |
| W | `CORE_SERVICE_SOCKET` | `CORE_SERVICE_ADDR`，默认 `127.0.0.1:8801` |

地址使用 IP 和端口，Windows 两个私有入口只允许回环。Unix 私有入口必须指定不同的绝对路径，父目录须为私有目录（如 0700）。每个 socket 使用独立的同名 .lock 文件，持锁直到解绑。锁竞争最多重试约 250 毫秒。保留锁文件，只有连接明确被拒且设备号和 inode 未变时才清理旧 socket。设置权限失败会清理本次绑定。已有监听器、符号链接或其他文件均阻止启动。

## 群聊与 NexAgent 共享状态板

工作区服务需要按顺序应用迁移 `1061_board_snapshots.sql` 至 `1064_group_board_notices.sql`。每个工作区独立缓存群板、工作板和团队板。群板按群隔离，工作板按群和稳定的 `workId` 隔离，团队板按 `run_id` 隔离。原生和导入的个人 Bot 共用角色规则。板上内容只供参考，任务执行状态、派活许可和审批仍以各自的业务记录为准。

- 主人在群聊的「状态板」中管理条目。群内助手用 `group.board.read` 和 `group.board.write`，通过 `scope=work` 选择当前工作。团队成员可用 `nex board read` 和 `nex board post --kind finding --text "接口已确认"`。
- 省略 `afterSeq` 获取快照。增量读取时保持同一范围和筛选条件，合并 `entries` 并移除 `deletedIds`。收到 `reset=true` 时替换本地快照。重连后重新获取完整快照。修改已有条目时提交 `expectedVersion`，发生冲突后重新读取。
- 状态板在内存中读写，调用方仍使用原有鉴权和事务。每个 W 进程共享三个定时任务，每 500 毫秒合并界面刷新提示，每 5 秒批量保存变更，每分钟处理过期租约和空闲缓存。每批最多 100 块板、1 MiB，最多两个工作区并行保存。保存失败时保留最新版本重试。异常退出可能丢失尚未保存的修改，也可能恢复此前快照中的条目。

### 跨轮工作与提醒

普通问答、一次性修改和单纯点名不自动建工作。主人在状态板选择继续工作，或引用已关联的消息，即可复用该板。每条新消息仍有自己的 `root_id`、审批和交接额度。工作 ID 取首次登记时的根 ID，后续轮次单独记录关联。旧版已有工作板快照可继续使用。明确派活、实际交接、CLI 派活和待审批操作可以补建工作。

- 主人和负责 Bot 可以变更工作状态。负责 Bot 使用 `group.work.search`、`group.work.create`、`group.work.attach` 和 `group.work.update`。有待批操作或等待主人答复时显示等待中。进行中的工作若 24 小时无活动且无运行任务则显示空闲，完成满 7 天显示归档。询问已完成工作的进度保留原状态，手动续接或实际推进可重新激活。
- Jev 自动判断默认关闭。要启用，给目标工作区服务设置与其 `workspace_core` 完全一致的 `NEX_GROUP_WORK_JEV_CORE_ID` 和 `TYPESAFE_API_KEY`。仅配置翻译、CLI 或飞书不会启用。开启后，服务将经过凭据遮盖的当前消息节选、最多 5 条近期消息节选，以及本群最多 8 项候选工作的标题、目标和状态发送到配置的 Jev 服务。候选使用临时代号，工作板正文不参与判断。判断请求最多等待 1 秒，失败时仍按确定的关联和派活规则处理。
- 自动匹配优先考虑最近 24 小时的进行中或等待中工作，以及完成后 2 小时内的工作。提到具体主题可召回较早工作。匹配明确时加入当前工作板摘要，模糊时只给负责 Bot 最多两个候选标题和 ID。群板和工作板提示合计最多 2400 字符。
- 群内 Bot 写工作板时可在 `post`、`update` 或 `resolve` 中指定 `notifyBotId`，仅提醒一名同群成员。普通变更不唤醒 Bot。每轮最多两个接收人，每人最多一次，计入该轮交接额度。首次提醒等待 1.5 秒合并，接收方忙时继续合并，保留最近 4 个不同条目的 ID。已有投递队列在接收人空闲后读取条目的当前版本，已撤回或丢失的内容不再发送。收到提醒不能再次提醒或发起派活。

- 导入 Bot 的群收件箱将提醒标为 `boardNotice=true`，与主人原消息分别计数。Webhook 只提示有提醒。回复提醒需带 `deliveryId`，也可以静默阅读，已读满一分钟后由群投递任务自动结束。

### NexAgent 跨协作工人复用

需要迁移 `1065_team_worker_pool.sql` 和支持对应命令的 CLI。当前协作的修复与复审继续使用 `nex send <工人>`。主会话正常 `nex done` 后，Core 在确认成功交付和空闲状态后保留候选。每个主会话最多保留 12 个空闲候选，交付后 7 天到期。列表不占下一场工人名额，也不延长 CLI 进程驻留时间。

- `nex status --pool` 查询本主会话的候选，`nex pool list --area groups/api --role 实现` 按职责筛选。可以用 `nex park <工人>` 提前释放已交付的本场名额。需要取消复用资格时使用 `nex pool remove <编号>`。主动停止的工人不会自动恢复。
- `nex start codex --role 实现 --title "群消息投递" --area groups/api --reuse auto --in here --file .nex-team/task.md` 按模块、任务目标、职责和时间在本地匹配。自动选择至少 75 分且领先第二名至少 15 分。指定 `--reuse <编号>` 时无法恢复就返回失败，`--reuse never` 始终新建。工作区团队设置 `workerReuse` 接受 `auto`（默认）、`explicit`（仅指定编号）和 `off`（禁止新复用）。
- 原会话恢复首批面向设备声明 `teamResumeV1` 的受管 Codex 工人，要求同一主会话、设备、账号、引擎、角色和工作目录，原生交付位置和仓库状态均可验证。工作树、未决操作、会话历史变化或来源不明可能使候选不可用。群聊与 Bot 派活来源不参与跨场原会话复用。其他设备或引擎的自动模式可使用合格的已验收摘要交接给新工人。摘要经过凭据遮盖，最多 800 字符。当前匹配不向外部模型发送工人目录。
- 每次跨场恢复都会生成本轮指派和独立的执行绑定，重新校验权限。旧审批、旧回执和旧团队板不沿用。设备尚未确认是否启动时保留预留，待原请求核对后再决定下一步。客户端按本次协作展示任务，历史按场折叠。

自动模式在设备报告原会话已使用至少 90% 的上下文窗口时优先交接摘要。没有窗口数据时不按占用率判断。指定工人时始终要求原会话，不能以摘要代替。

## 工作区记忆与知识库

W 启动前需应用编号 0847 的新增数据库迁移。工作区写租约生效后，服务先恢复加密遗忘日志，再启动 HTTP 和后台调度。D26 的知识库和 D27 的记忆共用现有工作区密钥、模型配置和检索服务，无需额外密钥文件。

- 默认将日志写到 W 配置的私有目录，以 `forget-<wid>.json.enc` 区分工作区。站点默认目录为 `recovery/workspace`。要单独指定目录，可向 W 进程提供 `CORE_MEMORY_JOURNAL_DIR` 绝对路径。父目录须已存在并可写，Unix 目录权限为 0700，文件为 0600，Windows 使用仅限服务用户的 ACL。目录及日志文件均不能用符号链接。恢复数据库时保留该工作区最新日志与匹配的密钥。
- 服务端默认嵌入使用 `NEX_EMBEDDINGS_BASE_URL` 和 `NEX_EMBEDDINGS_MODEL`，可选 `NEX_EMBEDDINGS_API_KEY` 与 `NEX_EMBEDDINGS_DIMENSIONS`（1 至 8192）。
- 重排使用 `NEX_RERANK_BASE_URL`、`NEX_RERANK_MODEL`，可选 `NEX_RERANK_API_KEY` 和 `NEX_RERANK_FORMAT`。格式默认为 `cohere`，使用 `tei` 时可省略模型名。地址填服务基址，带密钥的非回环服务要求 HTTPS。工作区自定义配置优先，关闭自定义服务会停用该项。无有效检索服务时仍可使用词法搜索。
- `TZ` 沿用工作区时区，默认 `Asia/Shanghai`。自动整理需打开记忆并配置可用模型或授权的外部整理助手。删除复查和反思只使用模型。结果不明的外发保留原有记录，不能自动重发。

## 写入边界

组 0 维护清单、锁文件、各 crate 根、公共合同、HTTP 适配器和总注册表。下表域负责人可写 `crates/core-{wire,domain,store}/src/domains/<模块>/`、`crates/core-admin/src/mapping/<模块>/`、所列 G/W 的 `src/domains/<模块>/` 和 `fixtures/Dxx/`，包括各自的 `mod.rs` 和对应进程的 `src/domains/job_registry/<模块>.rs`。

| 组 | 目录与进程 |
|---|---|
| 1 | `core-store/src/postgres/`、`core-admin/src/import/`、`migrations/`。迁移 0001–0006、0010 和接入说明见下文 |
| 2 | D01 `public_assets` G、D02 `identity` G/W |
| 3 | D06 `bots` W、D07 `conversations` W、D08 `runtime` W、D15 `models` W，另管 `core-runner/src/supervisor/` |
| 4 | D03 `sync_push` G/W、D04 `devices` W、D05 `dictation` G/W、D14 `attachments` W |
| 5 | D09 `approvals` W、D10 `todos` W、D11 `routines` W、D12 `jobs` W、D13 `groups` W、D16 `vault` W |
| 6 | D17 `connectors` W、D18 `shared_feishu` G、D19 `feishu` W、D20 `wecom` G/W、D21 `finance` G/W、D22 `external_bots` W |
| 7 | D23 `teams` W、D24 `cli_environment` W、D25 `cli_sessions` W |
| 8 | D26 `library` W、D27 `memory` W |
| 9 | `ops/`、`core-admin/src/switch/` 和跨域夹具 |

## 接入一个域

G 的公网请求依次匹配各域 `ROUTES`、D02 `identity::PROXY_ROUTES`、未命中的 `/api`、`/api/` 和 `/api/*` 鉴权与 404、D01 `public_assets::STATIC_ROUTES`。代理和静态层可分别注册通配路由。匹配后即归该处理器，即使返回 404 也不会换后端。G 的本机入口只装载 `INTERNAL_REGISTRY` 中各域的 `INTERNAL_ROUTES`。W 使用自身 `ROUTES`。组 2 负责实现代理、静态资源和实际签名授权，未接线时 `AppState::locked` 拒绝受保护请求。

错误方法和未知 API 在 G 公网使用相同的凭据检查，未登录返回 401，已登录返回 404，不进入静态层。W 和 G 内部监听的未命中路径及方法直接返回 404。组 2 在 G 的 `identity::PUBLIC_SECURITY` 设置 `Some(fn(Router, &EdgeState) -> Router)`，统一挂载 Host、Origin 和响应头策略，覆盖代理、静态和错误响应。实际策略仍由组 2 提供。

G 组合根分别创建 `public_state` 和 `internal_state`，**必须注入不同的 RequestAuth**。公网处理浏览器和客户端凭据，内部只验证 W/N 的签名服务凭据，禁止接受用户 Cookie。两者共享同一 PgStore、Permit 和停机信号，公共进程只启动一套租约和任务监督器。

### 授权与请求号

组合根用 `AppState::new(shutdown, config, store, auth)` 注入 `EdgeState` 或 `WorkspaceState`。`RequestAuth::authorize(route, parts, call)` 只能访问请求头、方法、URI 和扩展。G 丢弃外来 `x-request-id`，签发时从 `parts.extensions.get::<RequestId>()` 取新 UUID。W 的授权适配器取出原始信封和签名，调用 `verifier.check(SignedEnvelope { raw, signature }, parts.method.as_str(), route, call).await`。`route` 是本次匹配的 `RouteId`，信封内 `route` 为 `GET /api/things/{id}` 这样的“方法 空格 模板”。

`GrantVerifier::verify(request, call)` 必须对 `request.signed.raw` 和 `request.signed.signature` 验签，再核对本地目标、nonce、撤销与实时权限。用目录事实调用 `request.grant(destination, principal, capabilities, cut_epoch, session)`。用户传 `Some(Session { id, version })`，设备、外部 Bot、无会话回调分别用 `Principal::Device`、`ExternalBot`、`Callback` 和 `None`。公共校验拒绝会话字段缺半、空 ID、版本不符或主体类型不符。成功后 `ctx.session()` 保留会话，W 的 `Required<RequestId>` 与响应头沿用已验证的 `ctx.request_id()`。不得从客户端头直接构造上下文或写权。

### 旧版请求摘要

各域必须统一使用 `core_domain::legacy_digest`，禁止各自实现排序或数字格式化。先复现旧调用点的选字段、去重、数组顺序和文本处理，再按旧代码选择输入。

- `hash(text)` 按 UTF-8 取 SHA-256 小写十六进制。普通 Bot 消息直接传处理后的正文。需要二进制收据时对同一段原文调用 `RequestHash::of(text.as_bytes())`，避免重复哈希。
- 旧版 `hash(canonical(...))` 用 `hash(&canonical(&value))`，默认固定 `en-US`。在可表示的输入范围内，**每一层对象键名全为 ASCII 时，与旧版逐字节一致**。字符串值可含中文、Emoji 等。键名含非 ASCII 时，只保证同一输入、区域和锁定数据下 Rust 自身稳定。换成 `Locale::ZhCn` 也不能消除 ICU 版本差异。
- 工作区启用 `serde_json/preserve_order`，从原始 JSON 解析的 `Value` 保留插入顺序，`localeCompare` 相等的不同键也能按原序处理。JSONB 读回后无法恢复这个顺序。旧版 `hash(JSON.stringify(...))` 用 `serde_json::from_slice::<JsValue>(raw)?` 解析原文，取 `json_stringify(&value)` 后再哈希，仅提前排列整数索引键。
- `file-preview.ts` 的两空格缩进用 `json_stringify_pretty(&value)`，无末尾换行。调用方保留原来的文件类型、截断、长度和仅空白变化检查。外层修订号仍对 `[file.origin, content, formatted]` 的紧凑 `json_stringify` 结果取 `hash`，未采用格式化文本时第三项为 `JsValue::Undefined`，编码为 `null`。两种 stringify 都不按区域排序。
- **以下算法单独保留。** `shared/package-format.ts:canonicalJson` 和运行清单、CLI hooks 用 UTF-16 码元排序，不能用这里的 `canonical`。`todos.ts:290` 的统计修订号取 SHA-1 前 13 位十六进制，不能调用本模块的 SHA-256 `hash`。待办启动收据仍按原调用点用 `hash(canonical(...))`。

显式 `undefined` 用 `JsValue::Undefined` 构造，旧版 canonical 用 `value.canonical(locale)`。以上编码的根值为 `undefined` 时返回 `None`，不可当成缺字段、`null` 或空串。数字按 JS 双精度舍入，超安全整数可能合并。孤立 UTF-16 代理项和溢出数字在 JSON 解析时拒绝。见[可执行示例](crates/core-domain/src/legacy_digest.rs)。

生产旧服务使用 Node 24.13.0、ICU 77.1、CLDR 47.0。样本由 Node 24.18.0、ICU 78.3、CLDR 48.0 运行 `node scripts/generate-legacy-digest.mjs` 生成。Rust 的 ICU4X 数据使用 CLDR 49.0，汉字根排序与新 Emoji 权重存在[已知差异](crates/core-domain/tests/legacy_digest.rs)。`core-domain/Cargo.toml` 已精确锁定排序及相关数据依赖。**升级可能改变已保存摘要**，须先复核反例、重放影响和迁移方案。

#### 导入和各域的旧摘要检查

各域在映射清单标出使用旧 `canonical` 的原始 JSON 列及组合方式，包含 `tool_calls.arguments_json`、审批信封、话题 `sourceContext`、待办、群和订阅等请求收据的可用原文。导入组在冻结源库检查时逐行解析，先于行过滤、拆分、重排或 JSONB 转换。对每份实际摘要输入调用 `core_domain::legacy_digest::has_non_ascii_sort_keys(&value)`。它递归检查数组和对象，仅当**同一个对象**有至少两个不同键且其中有非 ASCII 键才命中。字段中另存的 JSON 字符串须由了解其语义的域单独解析。

按源表统计命中行数，同一行多列或多个对象命中只计一次。报告仅列源表名和计数，不写键名、行号、正文、摘要或解析器诊断。使用独立源扫描或每次重新汇总完整快照，避免在分页重试、校验回读时重复累计。原文缺失或不可解析的行另计为无法核对，不算安全。命中项交主控在切换前裁决，保留原摘要，不自动重算覆盖。这里提供检查函数和接入约定，导入内核尚未接线。

### 旧版工作区密文

各域共用 `core_domain::legacy_crypto::WorkspaceCipher`。主工作区用 `WorkspaceCipher::from_root(root, None)?`，其他工作区传 `Some(directory)`，其中 `directory` 是服务端记录的旧目录键（64 位小写十六进制）。只收到已派生密钥的工作进程用 `from_workspace_key(key)?`，避免再次派生。密钥加载、签名和领域数据校验由调用方负责。

`encrypt` 和 `decrypt` 处理旧版 UTF-8 文本，附件沿用原 Base64 文本。JSON 信封可用 `encrypt_json` 和 `decrypt_json`。解密结果中的版本、条目 ID 等仍须校验。`verify` 仅验证密文认证与 UTF-8，不返回明文。调用方负责清理输入密钥和反序列化后的敏感字段。`encrypt_json` 先计字节再直接写入一次分配的定长帧，两次序列化的长度必须一致。有效密钥、工作帧和返回的明文字符串由 `Zeroizing` 清理。`ring 0.17.14` 的 HMAC Key、Tag 和 AES-GCM 展开密钥等内部状态在释放时不会清零。

固定样本来自 `node scripts/legacy-crypto.mjs --generate`，使用合成密钥和旧版随机 IV。保留旧 TypeScript 源码且安装 Node 24 时，用 `cargo test -p core-domain --test legacy_crypto -- --include-ignored` 额外验证旧版读取本次 Rust 输出并重新加密。

### 保险库遮罩

`PgTx::vault_masks` 从当前工作区的有效密文构造 `Masks`。在同一批次内复用它，设备回执落库前重新核对有效密钥版本。不要记录、序列化或向客户端发送遮罩表。动态遮罩按 UTF-16 长度忽略不足四个单元的值，凭据检测仍需使用对应域的规则。

普通文本用 `redact`，需要计数时用 `redact_counted`。对有固定字段名的协议，`Masks::redact_strings` 仅处理 JSON 字符串值。对任意外部对象用 `mask_deep`，只有经审查的协议键和常量值可以通过 `MaskKeep` 传给 `mask_deep_with`。流式数据用 `Masks::stream()` 创建 `StreamMasker`，逐块 `push` 并消费已确认安全的前缀。完整结束时 `flush`，截断、取消或异常时 `discard`，避免发送半截密钥。

### 服务、提取器和后台任务

在克隆状态、组装路由前，用 `state.with_service(Source("example"))` 注册具体类型。路由和后台任务通过 `state.service::<Source>()?` 取得同一个 `Arc<Source>`。相同类型后注册覆盖前者，需要多个同类客户端时用不同包装类型。缺失的服务返回 `CoreError::MissingService`，服务端记录类型，客户端收到脱敏的 500。

请求上下文、写权、调用期限、流上下文、请求号统一用 `Required<T>`，缺失时只在服务端记录类型和路由模板。Axum 自带的 `Extension<T>` 会把缺失类型名输出到响应，请在域处理器中使用本文的提取器。WS 升级任务跟踪由 `StreamContext` 内部管理。未经过 `serve()` 的 `router().oneshot()` 也能提取该上下文。缺少真实升级传输时，合法 WS 请求头会得到 426，实际收发用回环连接验证。

各域的任务入口在 `src/domains/job_registry/<模块>.rs`，可直接写 `pub use crate::domains::todos::JOBS;` 引用本域定义。G 和 W 的 `domains::JOB_REGISTRY` 已汇总全部入口。组合根调用 `http::supervise` 时先领取租约，再启动本进程任务。非空注册表须先用 `state.with_service(jobs::Authorization(job_context))` 注入本机可信的 `Principal::Job` 上下文，禁止复用用户会话。任务名在单个进程内唯一，指定所属进程、Every 或 Due、Cancel 或 Drain。任务不得派生无人监管的工作。

- 同一任务串行执行。只有 `Recover` 成功后才运行 `Tick`。普通错误（含单条发件箱回执的 `StaleFence`）只重试失败阶段。回调 panic 后该任务重新从 `Recover` 开始，其他任务照常运行。退避从 250 毫秒起翻倍，最长 30 秒，成功后重置。每个任务的普通错误和 panic 分别每 30 秒至多记一次，只记录任务名和错误类别，不打印业务文案或 panic 正文。重试仍须查幂等键、回执和 unknown 状态。
- `Schedule::Due` 每次 Tick 返回 `Some(下一唤醒时间)`。需要提前唤醒时在生产事务中调用 `tx.notify_on_commit("example.due")`，主题须与任务名完全相同。只处理本工作区提交后的通知，通知可合并或丢失，原定时间仍会触发数据库重查。避免使用每次提交都会发送的通用主题 `state` 作为任务名。
- 写权由进程的租约监督器统一管理。撤销 Permit 会中止正在执行的任务。正常停机时 `Cancel` 直接取消，`Drain(limit)` 在自身期限内收尾，所有任务共享 15 秒排空上限。单项失败不会中断其余任务的收尾。HTTP 服务报错也要等所有任务收尾。G 的任一监听退出会通知另一侧并等待其退出。

### 读、写、WebSocket 和任务示例

下面的示例与 `crates/core-service/src/registration_example.rs` 相同，只在测试中注册。用 `http::router(&[ROUTES], state)` 装载路由。测试 `readme_example_oneshot_and_registered_jobs` 注入示例服务和任务授权，验证读写、握手和恢复顺序，也通过回环 WS 读取实际数据库游标。生产域另需完成资源权限和会话复验，按旧协议生成摘要；同种后台工作仅由一个域登记。

```rust
use crate::http::{
    self, ApiError, AppState, LegacyJson, Required, Route, StreamContext, Timeout, jobs, legacy,
};
use axum::{
    extract::{
        State,
        ws::{Message, WebSocketUpgrade},
    },
    response::Response,
    routing::{get, post},
};
use core_domain::access::{RequestHash, WorkspaceContext, WriteFence};
use core_store::{ReadTx, Store, WriteTx};
use core_wire::public::LegacyResponse;
use std::time::Duration;

pub struct Source(pub &'static str);

pub const ROUTES: &[Route] = &[
    Route::new("/api/example/cursor", Timeout::Normal, || get(cursor)),
    Route::new("/api/example/receipt", Timeout::Normal, || post(receive)).body_limit(4096),
    Route::new("/api/example/stream", Timeout::Stream, || get(stream)),
];

async fn cursor(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
) -> Result<Response, ApiError> {
    let cursor = state.store()?.read(&ctx).await?.cursor().await?;
    Ok(legacy(LegacyResponse {
        status: 200,
        body: serde_json::json!({"cursor":cursor.0}),
    }))
}

#[derive(serde::Deserialize)]
struct Delivery {
    event: String,
    receipt: String,
}

async fn receive(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    input: LegacyJson<Delivery>,
) -> Result<Response, ApiError> {
    let source = state.service::<Source>()?;
    let mut tx = state.store()?.write(&ctx, &fence).await?;
    let delivery = input.value;
    let old = tx
        .accept_delivery(
            source.0,
            &delivery.event,
            RequestHash::of(&input.raw),
            &delivery.receipt,
        )
        .await?;
    tx.commit().await?;
    Ok(legacy(LegacyResponse {
        status: 200,
        body: serde_json::json!({"receipt":old.unwrap_or(delivery.receipt)}),
    }))
}

async fn stream(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(connection): Required<StreamContext>,
    upgrade: WebSocketUpgrade,
) -> Response {
    http::websocket(upgrade, connection.clone(), move |socket| {
        Box::pin(async move {
            while let Some(Ok(message)) = socket.recv().await {
                if matches!(message, Message::Close(_)) {
                    break;
                }
                if !matches!(message, Message::Text(_)) {
                    continue;
                }
                let call = connection.operation();
                let read = async { state.store()?.read(&ctx).await?.cursor().await };
                let Ok(Ok(cursor)) = tokio::time::timeout_at(call.deadline, read).await else {
                    break;
                };
                let reply = Message::Text(cursor.0.to_string().into());
                if !matches!(
                    tokio::time::timeout_at(call.deadline, socket.send(reply)).await,
                    Ok(Ok(()))
                ) {
                    break;
                }
            }
        })
    })
}

pub const JOBS: &[jobs::Job] = &[jobs::Job {
    name: "example.recover_effects",
    owner: jobs::Owner::Workspace,
    schedule: jobs::Schedule::Every(Duration::from_secs(30)),
    stop: jobs::Stop::Cancel,
    run: |run| {
        Box::pin(async move {
            let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
            tx.recover_effects().await?;
            tx.notify_on_commit(match run.phase {
                jobs::Phase::Recover => "recovered",
                jobs::Phase::Tick => "scanned",
            });
            tx.commit().await?;
            Ok(None)
        })
    },
}];
```

### 每条路由的策略

- `Route::new(path, timeout, methods)` 默认鉴权，非 GET/HEAD/OPTIONS 还需写权。`.write()` 让读方法也领取写权，`.authenticate_only()` 适用于已鉴权且不在本地写入的代理。`.public()` 明确跳过鉴权，独立声明，禁止混入私有方法。以正文为凭据的公开入口仍须在域内完成校验。
- `Timeout::Normal` 首响应 90 秒，`Long` 330 秒（给 300 秒上游操作留余量），`Upload` 600 秒。这三类从 `Required<Call>` 取期限。`Stream` 限握手或首响应 90 秒，只注入 `Required<StreamContext>`。SSE 和 WS 循环内每次复验都重新调用 `connection.operation()` 得到 5 秒的 `Call`。停机或流关闭取消挂起操作，SSE 自动结束，WS 发送 Close，15 秒未排空则警告后正常退出。
- 鉴权和跨站检查先于读体。旧版检查 JSON 类型的写接口显式加 `.csrf(http::Csrf::Json("无效的账号请求"))`，只拒绝跨站的接口用 `.csrf(http::Csrf::SameSite("无效的跨站请求"))`。按原接口填写 403 文案，英文通用错误可传空串。`LegacyJson<T>` 忽略 Content-Type，只接受 JSON 对象，保留 `value` 和 `raw`。Vault 的可选正文用 `VaultJson<T>`，空白按 `{}` 处理。路径和查询使用 `LegacyPath<T>`、`LegacyQuery<T>`。JSON 类型和 SSE 类型按媒体类型做 ASCII 大小写无关的比较，允许带参数。原始正文用 `BoundedBody`，先核对监视器或凭据，再 `body.read().await?`。GitHub 用原始字节验签。
- 流式上传可用 `let mut chunks = body.into_stream()?;`，引入 `futures_util::StreamExt`，循环读取 `chunks.next().await`，每块通过 `chunk?` 取得字节并写入暂存目标。创建流时先检查 Content-Length，读每块时仍检查累计大小，超限走该路由的 TooLarge 错误。出错须丢弃暂存内容，完整读完、验证后才确认。
- `.body_limit(字节数)` 默认 256000，分块和原始流同样受限。`.errors(fn(CoreError) -> Response)` 默认 `http::errors::api`，可传本域函数。处理器用 `Result<Response, ApiError>` 和 `?`，显式响应（含纯文本）原样保留。`CoreError::InputMismatch` 返回 400，`Conflict` 返回 409。`CoreError::Cli { code, message }` 允许设备文案或空串，动态文案用 `.into()`，禁止传入诊断或凭据。JSON 语法错误和非对象走 MalformedBody，合法对象的字段类型或缺失错误走 Invalid，CLI 响应保留 invalid 码。下载、Range、代理流即使带 Content-Length 或精确长度提示也受取消管理，保留原长度头、size_hint 和 trailer。客户端断开取消上游调用。停机和撤权时 SSE 正常结束以便重连，其他流返回连接中断错误，防止客户端把截断内容视为完整下载。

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
- **写入并发**。普通写入使用 PostgreSQL 默认行锁。重复请求用唯一业务键去重，读改写用版本、状态或运行代次做条件更新，检查受影响行数后再处理关联记录。跨表容量上限用 `app.capacity_revisions` 记录对应额度的修订号，读取额度前取版本，预留时比对版本。不要把工作区或业务域当作写互斥键。
- `tx.notify_on_commit("todos")` 在提交成功后唤醒 `state.store()?.subscribe()` 的本进程订阅者。按 wid 过滤，通知丢失或滞后时重读数据库。跨进程副作用靠带稳定键的 outbox 和回执恢复。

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
| 0010 | 旧库写入顺序，每张挂接表一个跨工作区共享序列，封存时仅向前推进 |

运维预建互不继承、无所有权或额外授权的登录名，登记 workspace 与 authority。迁移所有者调用 `SELECT control.provision($1,$2,$3)`，三个参数依次为 wid、登录名、用途。每个登录名只能绑定一个 wid 和用途。runtime 读写业务表，shadow 只读，import 只在 IMPORTING 阶段装载，edge 仅访问公共控制面。G 使用独立公共资源 wid，路由中的 target_wid 不授予业务访问权。新表执行 `control.protect` 和 `control.guard`，再重跑 provision。切换记录、进程存活通道与角色创建由运维控制器维护。不得把高权连接传给应用。激活 W 前必须装入 app.sync_head，恢复源游标、隐私代次和修订号。

锁顺序为公共资源 → authority → 收据键 → 业务行和发件箱 → sync_head。读取用 REPEATABLE READ READ ONLY，写事务设置 2 秒 transaction_timeout。接管、冻结（control.freeze）和改变切换代次先在 authority 取 FOR UPDATE，等旧写事务结束后复核。写者首次登记前直接取 FOR NO KEY UPDATE，稳态持 FOR SHARE，首笔实际变更才登记 first_write_at。租约期限在 control.lease，续约只在 authority 取 KEY SHARE 并更新独立租约行。控制器禁止绕过此顺序直接换代。写权按语句核对，RLS 和 wid 不可变规则保护每行。PgTx 的领域仓库调用 self.connection()，只有最外层 WriteTx::commit 消费事务。

G、W 用 http::supervise 包住服务，配置存储后启动领取一次，5 秒续约，200 毫秒检查墙钟和单调时钟。单次续约最多等待 2 秒，超时或连接池繁忙在剩余租期内继续重试，每次返回后复查墙钟和单调时钟。续约明确返回 StaleFence 或 Forbidden、撤权、墙钟倒退或超过 15 秒不能续约时取消 Permit 并停止任务、SSE、WS，排空后错误退出，由 launchd 换新 boot。validate 是只读检查。已领取的进程在中间件发放本地 fence，实际业务事务仍要验证 PG 写权。

普通工作区状态变更由触发器按事务合并，提交时登记到 `control.sync_outbox`。发布器订阅内存通知，启动时和遗漏通知后补读未发布记录。首次唤醒后合并 25 毫秒内的刷新，每批最多 512 条，删除队列记录、推进 `app.sync_head` 和写入 `app.sync_event` 在同一事务完成。SSE 使用已发布游标，重连越过历史或隐私边界时重拉。隐私变更、撤回、显式 `append_event` 和需要立即确认的 `commit_sync` 仍在原事务发布。仅本次事务确实发布事件时 `Committed.cursor` 才有值。入口按工作区和主题通知，`control.edge_head` 只保留旧数据及导入兼容。业务代码不提前执行 SET CONSTRAINTS 或手工更新同步头。

企业微信回复、报告和审批与目标队列在同一事务写入，发送前重新核对接收方、授权、代次及可见性。旧版扫描进度仅供升级或导入后分页恢复，一旦追平就封存。新发布按来源和业务 ID 登记，不依赖自增号的提交顺序。

聊天附件、群文件、CLI 图片和飞书表情在启用 OSS 后由可恢复任务搬迁。文件内容经回读校验后才能释放数据库副本。迁移过程中客户端沿用原下载接口。保留单文件校验，取消累计字节数和表情数量限制。密钥、审批和 CLI 模型调用等独立业务限制仍按对应额度校验。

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

### 迁移和导入账号

用迁移所有者的 `CORE_RUST_MIGRATION_DATABASE_URL` 运行 `core-admin migrate <迁移目录>`。该命令通过 `Migration::Apply` 应用迁移并核对 D06 助手表登记和触发器，即使没有新迁移也会复查。迁移凭据仅交给该命令。

导入进程使用独立的导入账号。`Plan::run` 在装载前调用 `Migration::VerifyImport`，遇到未登记的表或缺失的触发器就停止，不创建批次或安装触发器。由迁移所有者补齐登记并重新执行迁移，再按原计划重试。离线 `preflight` 不连接 PostgreSQL。

### 切换前只读检查

主库 `schema_migrations` 最高版本必须等于 **143**，各行版本必须是 1 至 143 的整数。142、143 调整了协作上限，143 也加了邮件索引。先让旧端完成迁移，工具只核对，不代为升级。主库缺记录、旧版本及未来版本均报 `unsupported_schema_version`。局部映射测试副本和 runtime.db 可无版本表，导入遇到该表时即使标为 Skip 也要核对。

先停写并正常关闭旧服务，取同一时点的 SQLite Backup API 副本，单独保管密钥。将工作区的 `forget-journal.json` 原样放在副本旁边。每个工作区分别运行以下命令。

```text
core-admin preflight <core.db> <vault-dir> [--workspace <directory-name>] [--runtime <runtime.db> | --no-runtime] [--journal <forget-journal.json> | --no-journal]
```

主区省略 `--workspace`。子区传旧端的 64 位小写十六进制目录名。密钥加载顺序与 `verify-secrets` 相同。默认检查同目录的 runtime.db 和遗忘日志，两者缺一即失败。确认旧端本来就没有相应文件时，分别传 `--no-runtime` 或 `--no-journal`。此时同目录不能有该文件或悬空链接。输出 `inputs` 区分 checked、skipped_absent、invalid 和 unchecked。工具无法判断是否漏拷，跳过标志需和旧端清单核对。

SQLite 必须独占静止，前后均检查文件指纹，拒绝任何 `-wal`、`-shm`、`-journal`。遇到 WAL 会提示“旧服务还没正常关闭”，请检查停写和旧服务退出情况并重新取快照，不要手删或手工合并。无附属文件时只读、immutable 打开，兼容 WAL 格式文件头。禁止将此方法用于活库。

命令不连 PostgreSQL 或外部服务。JSON 不输出正文、行主键、JSON 键名、密钥或路径。只要 `blockers` 非空就返回失败。每项给出库别、表、列、检查标识、数量和 `next_step`。结构项数的是表或列，数据项数的是命中行，同一行可涉及多个检查。另列 `carry`、`carried_unknown`、`stale` 和 `review`，它们本身不导致失败。

**带入的不明记录** 单列在 `carried_unknown`。预检按库和表列出候选行，导入报告按源表汇总通过目标反读的行。每项含 `count`、`earliest_at`、`latest_at`，以 Unix 毫秒记录最早和最晚的创建时间。群投递优先取 `dispatch_sent_at`，缺失时取关联消息的 `created_at`。无法取到正数时间的行仍计入总数并另计 `untimed`，没有可用时间时两端为 null。续做时按原快照重新核对，不累加上次的计数。

- 在 `crates/core-admin/src/import/catalog.rs` 登记正式映射。同一源表跨域必须是目标各异的 Split，不允许重复省略。缺映射、缺列、额外未声明列、源端外键孤行、不完整快照均阻塞。预检核对已提供的表，完整性验收还须对照域清单、对象和目标反读报告。
- 密文需要验证解密和转存元数据。GitHub 监视器密钥、翻译缓存密文、旧金融绑定的 renewal 可为 NULL。提醒设置的 encryptedInterests 缺失、NULL 或空串表示没有设置。非空坏密文仍阻塞。按已注册 secrets 拆分谓词检查编号归属，未知种类仅计数。
- `review` 只查保留的旧摘要输入。tool_calls.arguments_json、canonical_envelope 和 agent_topics.source_context 的非空内容无法解析为 JSON 时，按表和列列入“无法核对” (`unverifiable_json`)，不阻塞。旧版 agents.ts 和 wecom/module.ts 写入 source_context 时均调用 canonical，按 JSON 核对。合法 JSON 仍用 `legacy_digest::has_non_ascii_sort_keys` 复核多键对象的非 ASCII 键。普通正文、Skip 和 Rebuild 不在此列。
- `memory.reminders` 必须是合法的 JSON 对象。损坏、空值或其他形状均报 `invalid_json` 并阻塞，避免漏检其中的密文。

#### 运行状态的切换判据

先停止旧 Core 的消费和自动重试，排空仍会产生副作用的工作，正常停机再取快照。若仍有在途操作，重启旧 Core 等它收尾。已明确记为不明的历史结果保留原标识，禁止重发、推断成败或占用新工作的队列。由对应 Rust 域匹配回执或记录用户主动关闭。缺恢复标识、映射或安全的调度路径时阻塞。排队、等待审批、已完成记录不因这些状态本身阻塞。

下表的“域缺口”会报 `unknown_domain_gap`，附 `domain` 和条数。保留原始记录，等对应域合入后，用合成旧库验证目标表示、启动恢复和正常调度都不会生成待发工作，再开放该状态。仅登记映射不会自动放行。

| 分类 | 旧表、判定条件 | 依据与接管动作 |
| --- | --- | --- |
| 阻塞 | message_deletion_jobs 未完成，memory_forget_rules 为 pending 或 cleaning，遗忘日志条目缺已完成规则，group_projection_cleanup 非空 | D07、D13、D27 核销半删数据。memory-privacy.ts 保留完成的长期日志 |
| 阻塞 | bot_lifecycle_operations.phase 非 done，bot_lifecycle_objects 有行，memory_privacy_maintenance.active 非零 | assistant-lifecycle.ts 的删除、重置分多批执行。D06、D27 先完成清理 |
| 阻塞 | maintenance_runs active，assistant_memory_migrations running，memory_transfers、memory_bank_retirements 正在执行 | D08、D27 等维护、迁移、合并和退役收尾。无单独状态列的主题合并要确认旧执行器已退出 |
| 阻塞 | tasks、a2a_messages、routine_occurrences 及其 attempts、group_deliveries 正在运行或取消，bot_cli_dispatches running 或 reviewing | D07、D08、D11、D13 核对任务、分派及投递回执 |
| 阻塞 | task_runs 的 status 为 active、waiting 或 ended_at 为 NULL | 重新启动旧版，等它收尾后正常停止。runtime.ts 会将未结束的运行收为 interrupted。任务等待审批也要检查对应运行 |
| 阻塞 | cli_team_reviews.action 非 NULL，含空串 | D23 旧版恢复会执行待派发动作。先核对并完成该轮，防止重复启动审查、派工或发信 |
| 阻塞 | cli_agent_workbench.deleted_at 为空且 pending_handoff_json 非空 | D25 先在旧版完成或取消交接，避免锁住发件箱 |
| 阻塞 | cli_agent_abandoned_starts 的 stopped=0 或 session_key 为 NULL，关联设备仍有效 | D25 重新启动旧版，让所列设备上线，旧版会自动停止废弃会话。设备 enrolling 和 bound 都未撤销。按设备汇总条数，device_hint 是设备 UUID 的末 12 位，非 UUID 用 SHA-256 前 9 字节的 Base64URL 提示。缺设备表不能推断设备已删除 |
| 阻塞 | cli_team_mail 已 read，直接或经 delivery_request_id 关联的 cli_agent_outbox 仍 pending | 邮件保持已读。按出箱行去重报 read_mail_pending。原队列可能混有未读邮件，等 D23、D25 证明不会重投。claimed 仍阻塞，uncertain 走不明记录规则 |
| 阻塞 | status 或 state 为 sending、executing、processing、in_flight、claimed，device_calls delivered 或 running | 含模型调用、工具、发件箱、飞书、企微。先等旧端和设备收尾，租约过期不能证明未执行 |
| 阻塞 | cli_agent_ops sent，cli_team_mail queued，cli_team_call_receipts in_progress，工人或派发 starting | D23、D25 按 start_op_id、操作号、邮箱回执核对。cli_agent_outbox 的 sent 已交付 |
| 阻塞 | device_resource_leases 有行，external_bot_delegations.closed_at 为空 | D04、D22 核销资源占用和开放委派，避免新旧双方同时执行 |
| 带入不明 | device_calls unknown | D04 通过迁移 0991 和新版映射原样写入并标记 legacy_unknown。恢复只处理 delivered、running，调度只领取 ready。设备握手不等待历史调用，迟到回执仍需核对原调用。旧调用号禁止重放，不占新调用的位置。Rust 新产生的不明调用沿用原有保护 |
| 带入不明 | group_deliveries unknown、uncertain、needs_reconciliation | D13 原样写入。恢复只处理 running，调度只领取 queued，不生成外部投递 |
| 域缺口，阻塞 | tasks needs_reconciliation、tool_calls unknown、outbox_events、runtime_input_deliveries、runtime_deliveries、bot_cli_dispatches 结果不明 | 等 D08 正式导入和接管。任务及工具调用已有目标状态约束，仍需验证不会重启任务或发起工具调用 |
| 域缺口，阻塞 | cli_agent_ops unknown、cli_agent_outbox uncertain、cli_agent_supervision_actions sent 且 reason 为 unknown 或以 triage: 开头 | 等 D25。supervisor.ts 在唤醒结果不明时保留 triage 原因。监督动作始终保留 sent，禁止再次发送 |
| 域缺口，阻塞 | cli_team_dispatches、cli_team_call_receipts unknown，cli_team_mail held 且 hold_reason 为 uncertain | 等 D23 按原派发和收据核对，禁止退回 pending |
| 域缺口，阻塞 | feishu_delivery_parts 结果不明，或 pending 且有 first_post_at，或 pending 且 post_tracking_version 为 0、attempts 大于 0、operation 为 send | 等 D19。曾发送的 pending 投影为 needs_reconciliation，保留 UUID。未发送的 pending 不变 |
| 域缺口，阻塞 | personal_wecom_outbound unknown | 等 D20。旧端将已写出但没有确认的投递标为 unknown，保留原值。明确遭拒的 retry 另按原规则处理 |
| 域缺口，阻塞 | 其他无法安全表示或恢复的不明投递、迁移和退役 | 按表等待 D07 消息、D11 例行任务、D17 连接器、D19 飞书、D27 记忆等域接管。保留连接器投递指纹 |
| 带入 | 外部 Bot 在线 hold 的设备连接 | external-bots.ts 的 current、pending 只存在旧进程内，库中没有可迁移的租约行。D22 等待旧租约释放或超时，再按设备报告的 leaseId、leaseSeq 确认归属，不能主动重发唤醒 |
| 带入 | cli_agent_sessions running 或 waiting，cli_agent_spans 未关闭的 running 或 waiting | D25 保留 device_id 和会话键，重连按会话键同步实际状态，时间段只作历史记录，不产生新操作 |
| 带入 | cli_team_runs active 或 paused，工人 active，团队任务和派发 running | D23 按原 lead_key、session_key、worker_id、run_id 和轮次核对设备及既有派发，保留暂停、原任务及审查版本，禁止产生新启动或新轮次 |
| 带入 | cli_team_reviews.action 为 NULL，phase 为 waiting、implementing、reviewing、fixing 或 needs_decision | D23 的 resume_team 按 phase 和 has_pending_phase 分列。needs_decision 有挂起阶段时保留原进度，无挂起阶段时等待用户决定，均不得自动开启新轮次 |
| 带入 | cli_agent_abandoned_starts 尚未停止或未拿到会话键，设备已 revoked 或设备行已删除 | D25 分别计为 unstopped_revoked、unstopped_deleted。保留原 stopped 和会话键，启动、重连和调度均不得据此发起动作 |
| 已过时 | model_invocations.status 为 unknown 且已有 Core 填写的正数 finished_at | runtime.ts 重启时将未完成调用结为结果不明。这是已关闭的用量记录，保留原状态和已知费用，不重发请求。缺结束时间或仍为 in_flight 就阻塞 |
| 已过时 | assistant_usage、auto_approval_usage、cli_next_step_usage 为 running，创建时间为正且距检查时刻至少 24 小时 | 旧端 assistant-memory.ts、auto-approval.ts、cli-agents/next-step.ts 在重启时标 unknown。取 24 小时安全窗口，未达到、未来或异常时间阻塞。D15、D09、D25 按 unknown 导入并反读，不虚构完成时间、消耗量或补发调用 |

### 分域汇总

成功反读后，`Report.sources` 按快照和物理来源表列出两条可相加的等式。每个目标名下是实际核对的写入量。

- `source_rows = matched_unique_rows + dropped_rows + omitted_rows`。至少一个去向接收的行只计一次，所有去向均拒绝才算丢弃。Skip 和 Rebuild 全部列为省略。
- `sum(destinations) = matched_unique_rows + additional_copies`。一行写多张表时，多出的投影单列。

`Report.domains` 的来源量、空密文数、丢弃量、整表省略量各自只计一次。跨域来源归域号最小的一方，secrets 优先归 D16。各域按自己的目标计 `written_rows`，含续跑前已写入且本次已反读的行。`inserted_this_run` 仅计本次插入。`filtered_rows` 之和等于顶层 `filtered`，原因见 `filter_reasons`。按投影统计的其他去向行见 `routed_away_rows` 和 `routing_reasons`，不计作丢弃。各映射明细中的 filtered 仍表示该投影未接收的行。

自定义映射可通过 `domain: Some("D07")` 和 `filter_reason: Some("version_zero")` 指定静态标识，未登记的归入 unassigned。领域在预处理时确实重新编号的目标需声明 `renumbered: true`，报告列入 `renumbered_tables`。原号保留及水位恢复列入 `sequence_tables`，这一步本身不重新编号。

### 映射与跨域约束

新增跨域外键使用 `cross_` 前缀，同时提供能按子表外键前导列做等值查询的索引。不能依赖按业务状态过滤的部分索引。目录自检覆盖每条跨域外键。

0990 按 wid 建立跨域外键，旧 agent_messages 和 agent_inboxes 分别对应 app.message 和 app.inbox。新增循环边使用 `DEFERRABLE INITIALLY DEFERRED`。各域独立测试需要在同一测试区准备真实父行。公共身份区的 control 表与业务区不能直接按 wid 关联，待补投影和缺失目标键列在迁移末尾。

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
- keys 按 SQLite 主键顺序，确实无主键时使用 `&["rowid"]` 并映射或显式忽略 rowid。逐列声明 source、target、nullable 和 convert，`ignored` 列出省略的源列，`defaults` 声明由 PG 默认值补齐的目标列。filter 和 `Column::derived` 用原始源列名取值，validate 按转换后的目标列名取值。NULL 键、重复键、无效 UTF-8、文本 NUL、非有限数均阻断。空字符串和空字节串是有效分页键，业务限制交给 `validate` 和目标约束。
- Integer 默认限制 JS 安全范围，InternalI64 仅供内部计数，Int4 校验 32 位范围。Boolean 只收 0/1，Jsonb 保留源 JSON 的十进制数字，用 PG 的 `jsonb::text` 统一规范化预期值和反读值，Uuid 接收 UUID 字符串，Timestamptz 接收 Unix 毫秒或 RFC3339，TextArray 接收 JSON 字符串数组。密文列均禁止 convert 和 derive，空表或全 NULL 仍须配置 Secrets。非空密文在过滤前逐条验证可解性。根钥、派生密钥及解密缓冲区使用 zeroize 清理。
- 目标默认 app，也可指定 control 公共业务表。只向当前 IMPORTING 区开放公共导入，写入还要匹配未封存批次。框架注入 wid，按 PG 实际主键反读，支持仅含 wid 的头表。首次块不忽略冲突，按类型、长度和 NULL 计算摘要校验。报告的 mappings 逐项列出快照编号、来源、去向、处置、忽略列、默认列、扫描行数和过滤行数，不含数据内容。
- 按 PG 目标外键跨快照排序，父表在前。多张表互相引用或单表自引用时，每个强连通分量单独开事务。组内先满足不可延迟的依赖，剩下的环必须能延迟。组末立即执行 `SET CONSTRAINTS ALL IMMEDIATE` 并提交。其他表逐页与检查点原子提交，即使外键可延迟也一样。每次运行独占一条连接，每个有数据的目标最多创建一张临时表，分块清空复用，运行结束或取消时关闭连接。
- 每笔事务默认上限 300 秒。可用 `plan.run_with_cycle_timeout(pool, &files, 600, |_| true).await` 将每个循环组的事务上限改为 600 秒，普通页与核对事务保持 300 秒。配置单位为秒，范围 1 到 2,147,483。
- 同一工作区只允许一次导入。进程内先检查占用，再用专用 PG 连接获取会话级非阻塞锁，冲突返回 `Error::AlreadyRunning`（已有导入在运行）。JSONB 源值含不支持的 Unicode 零字符或数值超出范围时，`Error::InvalidSource` 仅报告源表和列，不包含字段内容。
- 装载提交后，在独立事务中逐页按主键反读，对比检查点的源摘要和预期目标摘要。再逐表核对总数、孤儿、最大序号与水位。最后按工作区和批次核对检查点及水位总数，拒绝本次未覆盖的旧分块或水位。修改映射仍须升级 `Plan.version`。`inserted` 为本次新增行数，`checked` 为已反读核对行数，`verified_tables` 为已完成汇总核对的目标数。
- `progress` 在普通页、循环组提交后以及每个核对页、目标汇总完成后调用。返回 false 后可用相同计划续做，已提交块只复核，未提交的循环组整组重做。重跑会重新核对所有页，全部通过才允许 `seal=true` 封存。批号绑定 wid、快照摘要、版本和块大小。改变表顺序、过滤、转换、校验规则或摘要格式时升级版本。批号同时受当前切换编号和代次约束。

#### 可重建向量和索引的父行规则

只有可以从正文重建的派生行才能声明 `Mapping.rebuildable`。默认值为 `None`。正文、消息、任务等权威数据不得声明该选项，缺失父行时仍按源端外键检查或目标约束报错并停止。声明不会豁免源库已有的外键错误。

例如 D26 的 `document_chunk_vectors` 在旧库中只引用文档，可能没有对应的分块。保留原有列映射和向量校验，在该条 `Mapping` 中增加字段即可。

```rust
use core_admin::import::{Rebuildable, RequiredParent};

// Mapping { ... }
rebuildable: Some(Rebuildable::Vector(&[RequiredParent {
    table: "document_chunks",
    columns: &[("document_id", "document_id"), ("chunk_index", "chunk_index")],
}])),
```

`columns` 的每对列名依次指子表和父表的 SQLite 源列。同一规则中的列全部相等，所有规则同时满足时才接收该行。索引用 `Rebuildable::Index`。每个父表须在同一份快照中有唯一、非省略的映射。空规则、空列对、错列、歧义及循环依赖都会拒绝装载。应优先匹配父表的主键或已有索引。

分页查询用 `EXISTS` 同时检查物理父行、父表的 Rust 过滤函数和上游父行规则。子行仍参与源计数、分页游标、密文校验和摘要，整页过滤也会继续向后扫描。先按本行过滤函数归因，其余因父行被排除的记录计入映射的 `filtered` 和 `missing_parent`。整行没有任何投影接收时，在域的 `filter_reasons.missing_parent` 中按物理行计一次。被其他投影接收的只记入 `routing_reasons.missing_parent`。新增或改变规则时升级计划版本。

#### D04 历史设备调用的核对

迁移 0991 的 `legacy_unknown` 只标记旧库中已经是 unknown 的调用。设备握手不把这些调用加入等待队列，也不为它们补造本次切换的分派证明。迟到结果仍从设备连接进入 `accept_device_result`，核对当前设备、调用号和原参数摘要后，由 D08 在同一事务中结算。相同回执再次到达时只补确认，业务只结算一次，冲突证据不能覆盖已存结果。

没有回执时由设备主人或获授权的本机管理员通过 D04 核销。合并设备域后须验证设备页的主人移除操作和本机审查通道均能按原工具调用办理。设备自行登出不代表主人关闭。已关闭后才到达的回执只能留证，不能再结算。

旧号在整个工作区内禁止重发，包括换到其他设备。不同调用号可以发起新工作。设备域无法仅凭参数判断两次写入是否属于同一意图，D08 必须复用原工具调用标识，保留运行会话、助手条目和提供方工具调用号的唯一约束，禁止给不明操作另发新号。

#### 中断和结果不明时的处理

- 普通批次和全过滤批次共用封存流程。装载后先逐块反读核对，再从同一组已打开的只读快照重建会话。随后复查所有工作区的遗忘状态，再逐个核对文件指纹。全部通过才允许封存。重建后中断或核验失败时，用原计划和原快照续跑。已提交的会话事件会逐条比对，全过滤批次的首次占位随失败回滚。
- 并发互斥仅限同一 wid 的导入任务。普通预检、密文核验和其他工作区不取该锁。进程内占用随任务释放，PostgreSQL 会话锁在结束时主动释放，断开专用连接时由数据库回收。控制器不应在网络超时后强行解锁。
- 数据库超时和连接池等待超时按公共存储规则返回 `Error::Busy`。稍后用原快照和原计划续跑，已提交的块会重新核对。导入的装载、校验和封存均不自动重试，`register_result` 只用于登记已发生的外部动作。
- 预检只读取离线副本。对外操作仍在 sending 等在途状态时，等原业务域收尾后重取一致快照。已结束处理的不明记录按上表保留，只有原操作回执或用户关闭等证据才能解除不明状态。离线、超时、限流不等同于未执行。导入器不发外部请求，也不后台重试。
- 首次有数据时，loading 批次和第一块数据、检查点同事务提交。循环引用表一起提交。此前的回调可能看到空批号。全空、跳过或全部过滤的计划在核对完成时才提交批次。首次提交前的故障或取消会回滚本次新占位。
- 提交应答丢失时，使用原快照和相同计划续跑，已经提交的块必须逐块复核。若为 AlreadySealed，当前快照和计划在本次切换中已有封存记录，核对记录即可，不再装载。BatchConflict 表示本次切换已有其他未封存计划，不能覆盖其已提交数据。数据库不可用时保留原状，恢复后再核对。
- 放弃已有提交的批次须由切换控制器保留审计证据、准备空目标并开启新切换代次。旧批次仍可供审计，既不能再绑定写入，也不占用新代次的唯一名额。禁止直接改旧批次、删除检查点或仅更换快照强行续跑。
- 命令 `core-admin import-preferences <副本>` 只支持仅含 user_preferences 的样例副本，读取 CORE_RUST_IMPORT_DATABASE_URL、CORE_RUST_IMPORT_WID。完整源库缺任何映射会失败。
- `core-admin verify-secrets <私有目录> [旧工作区目录键]` 从标准输入逐行读取 Base64 密文，优先使用 NEX_CORE_VAULT_KEY，否则只读 vault-key.bin。省略目录键时使用原始根钥，传入旧区目录键时采用 workspaces.ts 的 HMAC 派生。仅输出成功与失败数，任何失败或空输入退出非零。禁止把密钥和密文写在命令行。

### D07、D08 事务与恢复

运行中的助手按执行代次在内存中跟踪，取消、输入与工具回执通过事件唤醒。流式文字脱敏后即时推送，每 700 毫秒或累计 16 KiB 合批持久化，边界操作刷尾。崩溃可能丢失最后尚未落库的流式片段，恢复必须从有效检查点开始并隔离旧代输出。保存点回滚时同时撤销该项登记的提交检查。

普通话题先核对归属和会话版本，发布消息时才在同一事务更新所属助手的消息序号。追加输入和停止作业在任务写入后核对作业的 admission_revision。只有跨行不变式需要时才提前锁定具体记录。把输入解析、候选筛选、业务排序和外部调用移出写事务，成批读写，落库前复核权限和版本。数据库保留隔离、索引范围、分页边界、唯一性和并发校验。工具登记和结果提交分别使用短事务。消息导出用 PgRead，群聊导出由 `Hooks::export_group` 在同一只读快照完成。

停止任务时仅解除该任务的未决工具占用。已发出的操作若无法证实结果，调用记录和发件箱继续保留 unknown，取消时写入 tool.closed_unknown 审计。后续对话不再申请执行或等待这次操作。迟到的有效凭据仍可用于对账。后台到期、停止和调用清理分别按 8、32、64 条处理，满批立即续跑。每条使用独立保存点，失败时仅将固定分类、对象键、重试次数和下次检查时间写入 `app.runtime_batch_retry`，不保存异常正文。该机制只重试本地收尾。

### 组 9 切换步骤中的遗忘核销与会话恢复

1. 冻结前按工作区执行旧 Core 的遗忘日志重放及后续清理，等待遗忘规则全部完成。用对应工作区的 `Secrets` 调用 `core_admin::import::verify_forget_state`，参数依次是只读 core.db 连接、工作区目录、可选密钥。旧版保留已完成的加密 `forget-journal.json`。检查每个日志 ID 都有 completed 记录，同时拒绝 pending、cleaning、日志损坏、缺少密钥或缺少对应规则。失败时回到旧 Core 处理，禁止跳过或删除日志。
2. 停止写入后再次核销。同一次冻结中用 Backup API 复制 core.db、runtime.db，原工作区若有日志就将它原样放在该工作区的 core.db 副本旁。逐区核对日志存在性和摘要，不能把未复制当作源端不存在。`Plan::run` 在装载前及封存前重复核销。使用新的映射版本，禁止续接旧版未完成的会话导入批次。
3. 在同一个 Plan 声明核心表和 `mapping::runtime::PROJECTIONS`，由所属域登记 `memory_forget_rules`、`memory_forgotten_tasks` 和 `group_projection_cleanup`。`Plan::run` 在核验后、封存前从这两份只读快照自动转换会话。普通表对账通过后仍须核对 `Report.sessions`。先用 `seal=false` 试导入。核对占位、清理重建、丢弃及保留的预备交接和检查点数量。按 `unmatched_inputs`、`unmatched_history`、`unmatched_messages` 分别记录缺少原消息依据的输入、历史引用和普通执行记录数量，逐项解释后才用同一批次封存。报告不包含 ID 和正文。
4. 旧版私聊和话题删除可能只改 agent_messages。转换时同时对照删除时间、遗忘和替换标记、任务遗忘表、输入及任务来源，原位置写占位。缺失原始输入或找不到对应消息的显式历史引用也写占位。无会话删除痕迹时保留有输入收据或仅存在于执行器的普通记录并计数，有删除痕迹时隐藏无法核实的记录。群聊清理队列命中的运行直接跳过旧投影、预备交接和旧检查点，只从按序可见的消息恢复，禁止另从 stock_history_compactions 回填。检查旧准备绑定的分支头以及旧摘要、交接、节选的零水位，抽样对照模型请求后再切换。

### 保留 SQLite 写入顺序

冻结写入后用 SQLite Backup API 直接生成一致副本，关闭副本再导入。同时保留 `sqlite_sequence` 和使用旧行号的分页、删除及迁移进度。普通表的隐式行号可能因 `VACUUM` 改变，取快照前后不要做 `VACUUM`、`VACUUM INTO`、导出重建、补列或重新插入。已重排的副本无法从主键或时间戳推回原行号。

有主键的表继续按原主键翻页，另加 `Column::legacy_seq()`，等价于把源 `rowid` 以 InternalI64 映射到目标 `legacy_seq`。无主键才用 `&["rowid"]` 翻页。声明隐式行号时，WITHOUT ROWID 表或含同名列的表（忽略大小写）会在预检时返回 `Error::Mapping`。原始行号可以为零或负数。对外暴露的游标仍由领域检查 JS 安全范围。

```rust
use core_admin::import::{Column, Kind, Mapping};

const NOTES: Mapping = Mapping::copy("notes", "app.notes", &["id"], &[
    Column::new("id", Kind::Text),
    Column::new("body", Kind::Text),
    Column::legacy_seq(),
]);
```

`legacy_seq` 自动把对应源列登记为 `Mapping.sequence` 的水位来源。也可显式指定 `sequence: Some("rowid")`。对于已经命名的 INTEGER PRIMARY KEY AUTOINCREMENT，直接用该列名和对应整数映射。每个目标只有一个水位来源，水位列必须是不可空、未转换的 Integer 或 InternalI64。按目标反读核对每页及实装最大值，再取过滤前源最大值、sqlite_sequence 和 0 三者的最大值加一。导入上限为 `next_seq ≤ 1,000,000,000,000`，预检和 PG 均限制，给后续增长留出 JS 安全整数余量。修改映射时升级计划版本。

0010 为每个目标表维护一个共享 PostgreSQL 序列。所有工作区共用，**单个工作区内的号码不连续**，还会因回滚和冲突留空号。不要用编号差计算数量。例如保留最近 100 条审批日志应在 wid 范围内按 id 倒序删除 OFFSET 100 之后的行，不能用 max(id)-100。跨区共享会使外露编号的差值反映其他区取号或水位跳变，不能据此推断单区业务量。

迁移所有者使用唯一入口 `control.attach_legacy_seq(目标表,列名,允许换号)`。第三参数默认 false。适用于受保护的普通 app 表。列必须为 bigint NOT NULL，**不得设默认值或使用 identity**，须有 (wid,列) 主键或唯一约束。先执行 protect、guard，再挂接，最后按上文重跑 provision。禁止自行创建序列或手写行触发器。

```sql
CREATE TABLE app.notes (
  wid uuid NOT NULL, id text NOT NULL, body text NOT NULL,
  legacy_seq bigint NOT NULL, PRIMARY KEY(wid,id), UNIQUE(wid,legacy_seq)
);
SELECT control.protect('app.notes'), control.guard('app.notes');
SELECT control.attach_legacy_seq('app.notes','legacy_seq');

-- 已绑定写权的业务事务中
INSERT INTO app.notes(wid,id,body) VALUES(app.current_wid(),$1,$2)
  ON CONFLICT (wid,id) DO UPDATE SET body=excluded.body
  RETURNING legacy_seq;
```

- 命名键按实际目标列调用，例如 `SELECT control.attach_legacy_seq('app.group_messages','seq')`。旧 agent_topic_inputs.position 在当前目标映射为 legacy_seq，运行时按 legacy_seq 排队。auto_approval_log 和 cli_agent_spans 用 id。0010 已挂接 todo_events.id。sync_events 仍用同步头，不挂接此机制。
- 运行角色只执行服务内固定 SQL，外部输入只作绑定参数，不能向外开放任意 SQL 执行。PostgreSQL 系统咨询锁函数保留原权限。若开放任意 SQL，调用者可以持有序列使用的咨询锁，阻塞其他区的取号或封存。
- 首次挂接和导入显式值必须小于 1,000,000,000,000。已挂接表重跑时允许业务增长，要求下一号不超过 JS 安全整数 9,007,199,254,740,991。封存逐表核对装载记录、登记列和水位，按 wid 复查实装最大值严格小于 next_seq，全部通过才开始推进。
- 空工作区无需初始化。导入显式写原号，封存先核验水位列、登记、守卫和触发器。最后才对每张表短暂互斥，序列只前进不回拨。重复挂接、同一批次重复调用 finish_batch 和新切换代次重新封存均不会重置序列。封存过的批次不可重新装载。切回后再切须由控制器建立新代次，另行准备好空目标。
- 运行角色省略序号列，**不得用 `max(列)+1` 自行取号**，并发时会撞键。**不得在 ON CONFLICT 中写 `列=excluded.列`**，该值已在插入前分配，更新旧行会被拒绝。默认禁止改号和置 NULL。仅 feishu_chat_history 调用 `control.attach_legacy_seq('app.feishu_chat_history','legacy_seq',true)`，冲突更新时显式赋 NULL 让触发器换号，旧端删除副作用另行处理。
- **排序**。附件显示、标注、同时间最近一条、固定快照分页可直接用 legacy_seq 破同值。取号次序不保证提交次序，先取 2 的事务可能晚于取 3 的事务提交。
- **增量游标**。自增序号仅表示取号顺序。跨事务消费应登记独立的待处理记录并按业务键去重，扫描所有未处理项，不能只用上次最大序号截断。客户端同步进度由发布事务生成。

### 按旧表的空串含义选择密文类型

| 声明 | 源列为 `''` 时的处理 |
|---|---|
| `Kind::Ciphertext` | 普通密文。即使设置 nullable 或过滤掉该行也会拒绝空串。 |
| `Kind::OptionalCiphertext` | 空串表示没有值，如 `auto_approval_settings.script` 使用默认脚本。filter 仍看到原始空串，可以丢弃该行。保留行时须声明 `nullable: true` 并写入可空目标列，validate 看到 NULL。 |
| `Kind::OffloadableCiphertext` | 空串表示整文件密文已转存，原样保留。摘要必须为 64 位十六进制 SHA-256。聊天附件通过 attachment_objects 关联，CLI 图片从本行读取。 |

对象键和 ETag 均不能为空、首尾不能有空白，也不能含控制字符。对象键、摘要列和关联两端的键必须实际映射，不能放进 ignored。跨表时关联表必须导入且恰好匹配一行。对象路径归属和远端对象内容由领域核对。

CLI 直传还会在同一列保存 `oss-gcm-v1:` 加密钥密文。只有下面显式声明 `envelope_prefix` 的列允许这种格式。验证时剥去前缀解密，存储和反读时保留全文。此时 ciphertext_hash 为非空 ETag，原样保留双引号。这条规则只用于带前缀的行。常规非空 Base64 密文仍逐条验证。普通可空密文使用 `Kind::Ciphertext` 加 `nullable: true`。

只有长度为零的文本是空串。SQL NULL 仍按 nullable 处理，空白文本必须通过密文校验。核对阶段按映射统计 `absent_ciphertext_rows`，一行中任意数量的 OptionalCiphertext 空串计一次，含被过滤的行。报告总数按快照、物理来源表和源行去重。SQL NULL、已转存对象和加密后的空明文均不计入。重跑重新统计，切换前请按来源和目标对照各项计数。

```rust
use core_admin::import::{Column, Kind, ObjectLookup};

// 脚本分表的 filter 排除原始空串。若保留原行，使用可空列。
const SCRIPT: Column = Column::new("script", Kind::OptionalCiphertext);
const NULLABLE_SCRIPT: Column = Column { nullable: true, ..SCRIPT };
const CLI_IMAGE: Column = Column {
    envelope_prefix: Some("oss-gcm-v1:"),
    ..Column::new("ciphertext", Kind::OffloadableCiphertext {
        object_key: "object_key",
        ciphertext_hash: "ciphertext_hash",
        lookup: None,
    })
};
const CHAT_FILE: Column = Column::new("ciphertext", Kind::OffloadableCiphertext {
    object_key: "object_key",
    ciphertext_hash: "ciphertext_hash",
    lookup: Some(ObjectLookup {
        table: "attachment_objects", local_key: "id", foreign_key: "attachment_id",
    }),
});
```

### 真实结构兼容性检查

在下文的隔离测试库环境中，准备 Node 24 和仓库依赖，运行 `cargo test -p core-admin real_schema_inventory -- --ignored --nocapture`。夹具调用当前 `createWorkspaceService` 和 `ProjectionStore` 在临时目录建库，输出表种类、列类型、主键序号、外键和循环组。按实际结构生成测试用 PG 表和映射，检查合成数据装载中断、续做、核对中断、重跑及封存。各域的正式映射和 OSS 对象另行验收。

- 可将 `CORE_RUST_COVERAGE_FILE` 指向本地覆盖清单，与 27 域逻辑表名逐项比对。
- 默认生成 4096 行投影。设置 `CORE_RUST_PROBE_ROWS=122880` 和 `CORE_RUST_PROBE_UNINTERRUPTED=1` 可直接计时约 1 GB 的连续装载与核对。输出的 test_pid 可用于采集导入进程峰值工作集。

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
