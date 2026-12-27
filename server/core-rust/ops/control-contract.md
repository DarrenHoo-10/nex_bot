# 本机控制合同 v2

控制器、core-site、hooks 与 core-admin 独立安装，配置、演练报告、收据及备份由管理员保管。不能把真实路径、密钥、登录信息或用户数据写入仓库或控制日志。安装时将模板根目录统一替换为同一个受保护的绝对目录。当前版本只适用于首次切换，切回后必须保留原 PG 和冻结快照。

## 派发与授权

core-site 接收操作和步骤两个参数，核对 hooks 目录、脚本、同名摘要文件的类型、属主、权限与 SHA-256。脚本只转发到 core-admin site。标准输入为单份 JSON，含 version=2、scope=first-cut、command、step 所在的 state、epoch、root。每次先查只读 handoff.db，核切换号、当前代次、boot、回退号、配置摘要和待执行意图。过时请求、坏校验、程序崩溃、超时、错误输出均不授权启动。

| 入口 | 操作 |
|---|---|
| inspect | status。取当前进程、8799 监听者、私有通道、真实 /health 和业务探针。不能从上条命令推断流量。 |
| node-fence | 先撤许可并禁用五个作业，capture 再记录 PID、进程组与后代。并行 bootout 后确认作业消失、进程退出，snapshot 复查证据。 |
| evidence | preflight 收集四关，activate_public 和 activate_primary 分别核无旧写者或主区不可用，observe 核路由与副本。 |
| import | import_public 和 import_primary 使用组 1 导入内核，按区核对批次及输入摘要。 |
| traffic | start_public 验私有服务、入口、名单中每个旧账号及主区 503。start_primary 验两区可用。 |
| offline | stop_all、prepare_candidate。现场核对停机，读取补充记录，调用离线整理和独立核验。 |
| node-return | start_node 以原 GUI 作业正常启动同一版 Node。确认进程身份、写权和主区及其他账号应答。 |

probe 只读。已完成返回 result=applied 和当次 Evidence。确认未启动或允许按同批次幂等续做时返回 result=absent、cut_id、epoch、step。perform 成功返回 true，控制器再次 probe 才可前进。无法判定时拒绝动作，修复后重跑同一命令。status 输出 Health。capture 确认禁启后合并本代的进程树清单。supplement 返回导出时间、切换号、切换代次和加密文件摘要，不输出业务正文。

### 隔离与恢复核对

- 准备与停稳扫描都核对 deleted_subjects 和 deleted-workspaces。确认注销且已移走的目录跳过。unknown 或 prepared 需先核清。仅在明确未连接、没有身份且两个库均无业务记录时跳过空目录，状态列出 skipped_unconnected。
- 旧区每轮独占 legacy/cuts/<cut_id>/ 下的 config.json、legacy-directory.db、legacy.sock 和 keys。旧轮只读保留。入口使用同一轮套接字，仅有目录穿越和套接字读写权。WAL 验收见[跨用户检查](wal-check.md)。
- inspect、observe 的 accounts 仅含本次需要健康的工作区。quarantined_accounts 使用同一映射格式，单独验证拒读写和目录保留，注销账号不进这两项。inspect 的 other_accounts_healthy 和 quarantined_accounts_denied 分别与两份名单长度精确核对。导入和整理仍用完整停稳名单。
- 钩子失败返回 20，标准输出最多 4096 字节，只能有 error 字段，未知结构或超长输出按结果不明处理。账号故障报告工作区 UUID 和目录名前 12 位。
- 旧端启动标记落盘之前可重做 A、B 段。已确认的注销在重新整理前继承，最终同步重置之后不修改候选数据库。启动标记之后只检查已接管的文件，不再覆盖。重启验收单独记录检查时刻与本次文件的摘要。
- 在线以冻结事务的导出为准，同时核实 PG 两个同步下界。损坏日志按区写入两份报告的 log_issues，记录 issue、retained、untrusted_from_ms。两份须一致，无告警时省略。起点为 0 显示“起点未知”。离线非应急遇到损坏日志不得启动。

## 停机与限时

系统先写两份 hold 许可，禁用入口、主区、旧区、导出和原 GUI 作业，再采集进程。bootout 的返回码不作为退出证明。逐项复查作业、进程族、专属服务用户、旧端进程路径、8799、私有通道及数据目录句柄。旧区和旧 Node 共用 uid 501，其他桌面 Node 不纳入进程树。公共启动和观察时另查主区双库没有打开者。在线冻结完成后清退当前数据库的运行、入口、影子和导入角色连接，并查到零条。离线时额外等待 16 秒，再次确认停机。

限时由 `switch/limits.rs` 统一给出。采样证据有效期 30 秒，同进程计时使用单调时钟，跨进程允许 5 秒回拨。旧区恢复 60 秒是提醒目标，5 分钟仍未恢复则切回。主区总窗口为 10 分钟，仅交权前判断。交权待确认或已完成时不能用旧窗口压缩重试时间。

| 动作 | 子程序上限 | 外层钩子上限 |
|---|---|---|
| 预检 | 导入预检 300 秒，证据发布和准入各 120 秒 | 660 秒 |
| 停机 | 排空 80 秒 | 在线 90 秒，离线 120 秒 |
| 公共导入 | 300 秒 | 330 秒 |
| 主区导入 | 560 秒 | 600 秒 |
| 整理和核对 | 各 900 秒，解密探针 30 秒 | 2100 秒 |
| 换入和启动 | 排空 80 秒，探针各 30 秒 | 600 秒 |

## 安装依赖与文件

site.json 以 operations_sha256 固定 operations.json。后者包含 GUI uid、label、plist、Node 可执行文件、数据根、私有通道、密钥路径、旧区目录库、身份签发方、主账号的批准摘要。账号摘要为 [issuer,subject] 无空格 JSON 的 SHA-256。vault 和 edge_root 必须同值，export_key 使用单独生成的 32 字节密钥，全部 0600。只允许同一版旧端产物。缺失密钥不得自行创建。

### 本轮账号名单

- `operations.json` 只指定 `primary_account`，拒绝手填 `accounts`。准备时扫描 `data/account-workspaces/`，从每个真实目录的双库核对可读性，按已连接的身份验证签发方、目录摘要和唯一工作区。工作区编号沿用安装程序的派生规则。预检、全量备份和演练使用准备名单。已获主库确认的注销跳过在线探测，保留原演练依据。
- 取得旧端停机证明后再扫描一次。以此时的名单为准。控制器在批次目录固定 `stopped-accounts.json`，在交接链保存 `prepared_accounts`、`accounts` 和 `accounts_sha256`。摘要是无空白 JSON 数组 `[cut_id,cut_epoch,accounts]` 的 SHA-256，账号按工作区 UUID 升序。重试核对同一份名单。状态只报告数量、摘要和变化的工作区编号。
- 公共导入前，在 `additions/` 单独补备新账号的两个库。只在本轮空库、未开写时同步 PG 的工作区登记。旧区启动使用 `legacy/cuts/<cut_id>/config.json`，沿用既有根密钥，逐个校验已存在的派生密钥。发现不匹配即停下。禁止复用安装时的静态名单。
- 导入、探针、整理、核对的请求顶层都带 `accounts`，形如 `{"<工作区 UUID>":"<64 位目录摘要>"}`，不含主区。无其他账号时传 `{}`。整理与核对使用完整停稳名单，不因切换后注册或注销而重扫。切回探测按停稳名单扣除候选主库已确认注销的账号，对隔离账号单独验证拒绝访问，允许切换后新注册的合法目录。每个必查工作区独立验证，返回的 `other_accounts_healthy` 须等于必查名单长度。目录缺失或双库打不开时以工作区编号定位，不用同数量的其他账号替代。

每次启动原 Node 前（包括直接恢复和中断重试），控制器均检查以下条件。任一项失败，保持作业停用，核对原文件并修复后重跑同一命令。

- `data/account-workspaces/` 只允许名称匹配 `^[a-f0-9]{64}$` 的真实目录。临时文件和暂存目录放在其外，禁止软链接。
- Node 实际读取的 `data/vault-key.bin` 必须是 32 字节、权限 0600 的普通文件，内容与 vault、edge_root 一致。必须用同版 `decrypt-probe` 在待启动的主库解开至少一条已有密文。缺密钥时从可信备份找回原件，禁止启动 Node 生成新密钥。
- 逐项核对 `deleted-workspaces/<key>.json`、同一签发方的 `deleted_subjects` 和目录位置。confirmed 必须有对应注销记录，原目录已移走。unknown 和旧版 prepared 必须保留原目录，不能有注销记录或已移走的目录。已清理完的历史注销记录可单独保留。

cleaner 指向同版 core-admin。cleaner_js 使用相同的 path、sha256 结构，指向 return-cleaner.mjs，并随 operations.json 固定。整理和核对共用交接记录中的停稳名单，并与已固定摘要的 edge-routes.sqlite 逐项比对。

下表是与其他交付件的接口。每个程序配置绝对 path 和 sha256，要求 root 0700，stdin 只接收本次 JSON，argv 只传固定动作名（export-return 另传私有配置路径），stdout 只写指定结果，失败返回非零。不得用恒真脚本、示例报告或缺项的映射代替。若相应交付件的入口不同，在受信安装目录放同版适配程序。所有输入都绑定 root、cut_id、cut_epoch、epoch、wid、edge、release、pg_system_id、database_oid、batch_root、step、rollback_id、snapshot。旧库副本与运行时配置不得对外发送。

| 配置名与动作 | 输入与成功输出 |
|---|---|
| probes admission | 另传 backup_hash、pg_hash。返回 cut_id、epoch、release、observed_ms、facts 和 audit。只读取实测的隔离、资源、恢复和业务演练证据。 |
| probes inspect | 另传 listener_pid 和 traffic。返回 switch/host.rs 的 Health。按发行版已有本地认证通道并行探测账号和主区，主区 503 对应 primary_writer=hold，验证许可、两端角色、未决数、作业和真实可用账号数。 |
| probes observe | 核对错路由、双写、资源上限及冻结后的主库未被旧区打开，返回布尔值。 |
| importer preflight | 校验 PG 外键与可独立激活能力、已登记的工作区目录、全量映射含共享飞书、数据格式与授权，返回布尔值。 |
| importer public 或 primary | inputs 为有序路径，source_hash 是各文件 SHA-256 原始字节拼接后再算 SHA-256。通过组 1 Plan 按同批次恢复和核验，返回 switch/plan.rs 的 ImportProof。主区同时返回 prepared_hash 与 PG 批次核对，公共域禁止携带此字段。 |
| exporter export-return | 固定到含 export-return 命令的 core-admin。执行时只传配置绝对路径。仅在退出 0 时接收 cut_id、cut_epoch、captured_ms、sha256 和 frozen，核对该结果所指密文的摘要。在线切回要求 frozen 为 true，旧记录缺字段时按 false。 |
| cleaner sanitize | 提供停稳时的 accounts、candidate、report、logs、supplement（密文路径）、export（scope、directory、key_file、meta）、offline、emergency、exported_ms、legacy_directory。只在私有副本整理，写 report 文件，返回 true。 |
| cleaner verify | 同样参数，逐条执行固定查询，外键与完整性、不可重现及不可重发、登录、密文、同步重置均通过才返回 true。只读，不可再写触发器。 |
| cleaner decrypt-probe | 提供 candidate 和 vault，使用同版旧代码真实解开一条密文，返回布尔值，禁止输出原文。 |

## 证据与重入

- 预检核对全量 SQLite、PG 备份与还原，五条主流程各有 24 小时内正样本且无失败。六类外部资源由原端独占，无活动任务、未确认启动或冲突。隔离覆盖准备名单中全部账号的拒读、拒写、主区停机时的登录、写入和事件，时效一小时。两份切回报告按交接链核对，PG 和配置与正式现场分离。
- stop_node 和 stop_all 需要 launchd 卸载且禁止自动加载、进程树及进程组退出、8799 空闲、两个私有通道无人持有、数据目录无打开者。不能只查主 PID。PG 离线时在确认退出后等待 16 秒并再次核实。进程或文件探测报错时停住。
- 停机前全量备份在可用窗口之外进行。停机后对主区、其他账号双库和附属库执行 TRUNCATE checkpoint，确认 WAL 为空。主区双库和新增账号双库用 SQLite Backup 备份并核对完整性与外键，同时保留存在的 forget-journal.json。公共输入为 edge-primary.sqlite 和 edge-routes.sqlite。其他账号只读抽取目录，不将账号库复制到公共输入。主区按 core.db、runtime.db 顺序导入。两次交权前各核密文、对象、投影、链、表数及本代 sealed 批次。
- 定时作业每 300 秒调用 core-admin site export --root，只有公共域接写且未切回时才工作。导出程序用独立密钥加密，在 <export_directory>/<cut_id>-<cut_epoch>/ 原子发布 latest.json 并保留三代。索引指向 <captured_ms>-<sha256>.enc。控制器保存选中索引，禁止整理中途重选。离线读取方须用 import::return_export::load 验证认证标签、域、行数及摘要，控制器不生成明文中间文件。PG 在线切回在两区冻结后现导，离线读取最近 15 分钟的同一轮记录并补保护日志。禁止向前一轮借数据。
- 整理程序处理状态写回、保护日志、设备和团队回执、遗忘原文与隐私文件、未决任务和外发、定时及协作。最后重置同步，仅保留一条新事件，同步 sqlite_sequence。序号及隐私代次取快照、导出及保护记录可见最大值再分别加 10 亿和 100 万。核对时检查安全整数范围。整理结果、报告与摘要一起原子发布。
- 整理程序将待处理账号标记写入副本 deleted-workspaces。确认注销必须有匹配的 deleted_subjects 和签发方、主体摘要。先写标记再移走目录。未知隔离只写 unknown，原目录必须仍在。account-workspaces 仅允许 64 位小写十六进制目录，不得放任何临时文件。启动前清理目标双库残余 WAL、SHM，每个文件同目录刷盘再替换。写完启动标记后，无论回执是否丢失，都不能再次覆盖数据库。

## 交权前的 PostgreSQL 统计检查

公共域和主区分别按 import_public → analyze_public → activate_public、import_primary → analyze_primary → activate_primary 执行。分析由控制器直接连接源 PG 完成。入口或导入程序返回成功不能替代数据库核验。

每次先核系统标识、写权仍在 IMPORTING、本区封存批次及来源摘要。对公共域的 control 表或主区的 app 表执行一次显式 ANALYZE，包含空表、触发器维护的表和分块记录中跨 schema 的实际目标。表名由 PG 目录安全引用。分析不持有写权行锁，超时受当前切换窗口剩余时间限制。断电后未记入完成状态的分析允许重做。

控制器在分析后刷新 PG 统计，记录本批次、wid、PG 开始时间、表集合摘要和实际耗时。在交权事务里锁定写权后再次读取 pg_stat_all_tables，逐表要求 last_analyze 非空且不早于该步 PG 开始时间，核对表集合和批次。统计被清空或本批次证明不匹配均不开放写入。重复确认已交出的同批次写权不再跑分析。

## 导出作业

将 operations.json 中的 exporter 指向独立安装的同版 core-admin。控制器为每次调用写入临时 0600 配置，只含 scope（cut_id、cut_epoch、edge、wid）、cluster（源 socket、port、database 和独立 export_role）、directory 和 key_file。没有标准输入数据。非零退出或输出缺字段均不能取用结果。密钥目录、导出根和 PG 数据目录不得相互覆盖。

按 pg_hba.conf 和 pg_ident.conf 的 peer 映射为作业单独创建本地登录角色 nex_return_reader。授予 BYPASSRLS、两区 schema USAGE、全部导出源和证据表 SELECT。禁止超级用户、创建角色或数据库、复制、在两区创建对象、写表和列或推进序列。角色不可与控制和备份共用。导出程序在同一个 REPEATABLE READ READ ONLY 事务内读两区。导出任务不能修改写权或访问业务 SQLite。

停旧端之前，预检查验系统作业 cn.nexorai.core.export 已加载且未禁用，允许两次执行之间没有 PID。核对只读角色、证据表权限、目录和密钥。公共区取得写权后，定时任务核对本轮编号、代次、取证时效和本次导出所得的密文摘要。切回开始后停止定时任务取数。在线切回必须在两区冻结后重新导出。frozen_ms 记录控制器确认冻结的时刻。取数事务必须同时确认两区属于本批次且都已冻结。五个字段原样传到 export.meta，整理程序核对认证密文中的 frozen 与外部字段一致。仅离线时读取 latest.json，应急不选择导出。

在 pg_data 外单独建立 0700 的 export_directory，export_key 是二者之外的 0600 私有文件，内容为独立生成的 32 字节随机二进制。PG 离线时只接受同一轮同一代且年龄在 0 到 900000 毫秒内的最近一份。保护日志补查退出和删除。时间间隔内的解绑要人工核对，提醒和报告可能重复一次。应急切回还会停用 GitHub 监控、股票和历史同步。

## 离线整理与核对报告格式（codex-27 与控制器共用）

整理与核对各限时 900 秒，解密探针 30 秒。外层为 B 段的整理、核对和复验保留 35 分钟，旧配置低于此值时以此为准。换入并启动限时 10 分钟。超时停止整组，候选作废，重跑 rollback 重新探测并新建目录。

钩子只记录固定步骤、错误码、行数、进度和经核验的保护日志告警。导入和探针的自由文本、表名、运行时异常、正文和密钥不进入日志或终端。每个动作继续写入控制目录 `logs/<动作>-<切换号>.log`，路径见 `cleaner_logs`。切回产生尝试号后，控制器另存 `logs/attempt-<尝试号>.log`，路径见 `rollback` 和 `status` 的 `attempt_log`。新尝试使用独立日志。日志文件权限 0600，每个文件最多 1 MiB。到达上限后继续排空管道，告警仍即时显示。失败时终端只显示本次钩子最后六条通过过滤的记录，不回读先前尝试的文件。

子进程退出 0 时 stdout 只能是 JSON 布尔值，false 表示报告中有必须拦截的问题。非零退出视为程序错误。

整理前候选文件保持与闭库快照逐字节一致。控制器只读核对上次换入时遗留的已确认注销标记，按 UTF-8 字节序去重排序后将同一份 retired_subjects 数组分别传给 sanitize 和 verify，没有时传 []。待核对的标记不得进入数组。整理器负责合并注销名单并把数组绑定到尝试摘要，账号原文不得写入控制器日志。

两次调用共用一份新尝试目录。动作 sanitize 写入 candidate/report.json，再由 verify 只读检查并写 candidate/verify.json。stdin 的 report 是本次须写的绝对路径。每次需返回退出码 0、stdout 的 JSON 布尔值 true 和对应的 0600 报告。其他结果均不得启动。报告是 UTF-8 JSON，唯一结构如下，示意字符串须换为实际 UUID 或 64 位小写 SHA-256。控制器把完整 input 和 required_checks 一起传入，两次报告均须逐项核实 input。禁止在报告中带用户正文、原始标识或本机路径。

~~~json
{
  "kind": "sanitize",
  "ok": true,
  "input": {
    "cut_id": "UUID",
    "cut_epoch": 1,
    "rollback_id": "UUID",
    "epoch": 2,
    "attempt": "UUID",
    "emergency": false,
    "offline": false,
    "supplement_sha256": "HEX",
    "protection": ["HEX", "HEX"],
    "frozen_ms": 1234,
    "pg_system_id": "123"
  },
  "files": {
    "core": "HEX",
    "runtime": "HEX",
    "forget": null,
    "intents": {}
  },
  "violations": {
    "deletions": 0, "revocations": 0, "forgotten": 0, "tasks": 0, "tools": 0,
    "outbox": 0, "dispatch": 0, "delegations": 0, "wakeups": 0, "routines": 0,
    "jobs": 0, "foreign_keys": 0, "integrity": 0, "login": 0, "decryption": 0,
    "sync": 0, "privacy": 0
  },
  "cursor_base": 7,
  "privacy_base": 3,
  "cursor": 1000000007,
  "privacy": 1000003
}
~~~

- 第二份 kind 固定为 verify。input 中 protection 数组顺序为公共域、主区日志的原始文件摘要，缺失位置为 null。应急时 supplement_sha256 为 null，离线时 frozen_ms 为 null。input.pg_system_id 使用十进制字符串，以保留 PostgreSQL 的 64 位整数精度。
- files 是关闭数据库且已处理 WAL 后的文件原始字节摘要，core、runtime、forget 分别对应 core.db、runtime.db、forget-journal.json。遗忘文件不存在时 forget 为 null。intents 为候选 deleted-workspaces 目录内每个标记的文件名（含 .json）到摘要的映射。不得再写数据库。
- violations 为每种阻断问题的条数，两份报告都必须覆盖全部 required_checks 且全为零。cursor_base、privacy_base 是实测基数，cursor、privacy 是旧端重置后实际值。控制器自行读取原快照和候选的 sync_state、sync_events、sqlite_sequence，另验完整性和外键。
- 非阻断提醒与逐表统计可写同一私有目录的 details.json。核对失败时不启动。本次目录作废，重新 rollback 重探 PG 后另建尝试。正式替换前后要核同一组 files，已记录原端启动时禁止再覆盖。

## 新目标库和保留规则

- 控制器只对固定安装根的专用 PG17 实例建库。安装器预先提供本机 peer 映射、control/grants.sql、current/bin/core-admin 和 current/migrations。管理命令切换到系统用户 _nex_pg，使用 nex_bootstrap，应用和导入器不接收管理连接。
- 目标库名使用 nexbot_ 和切换号的 32 位小写十六进制串。首次分配始终从 template0 创建，默认不接受连接。只对创建成功的本轮库启用已安装的本地 peer 角色、迁移和授权。没有本轮回执就不接受已存在的库。安装器授权模板中的库名只在该轮的内存副本中替换。
- 控制器、导入器与导出器从 control/site.json 读取同一目标。core-launch 按许可中的切换号选择 config/edge-{切换号}.json 和 config/workspace-{切换号}.json，保留原有配置模板。演练和正式切换的安装配置摘要相同，数据库身份按切换号、OID 和 PG 集群编号另行绑定。
- 预检和导入前都在 REPEATABLE READ READ ONLY 事务中设置 row_security=off，拒绝任何导入批次、app 内的存量行及 control 中初始化表之外的存量行、不可验证的数据源及已封存库。已开始导入的合法断点从对应导入步骤继续，不重做初始化。
- 切回或停旧前的准备失败只保留旧库。封存前先核对身份和写权，撤销业务角色与导入角色的连接权和控制角色的写权限，强制默认只读并排空写连接。离线时把未完成的封存记入交接记录，重新联网后执行 preserve。封存未完成时禁止进入下一轮。
