# 本机控制合同 v2

控制器、core-site、hooks 与 core-admin 独立安装，配置、演练报告、收据及备份由管理员保管。不能把真实路径、密钥、登录信息或用户数据写入仓库或控制日志。安装时将模板根目录统一替换为同一个受保护的绝对目录。当前版本只适用于首次切换，切回后必须保留原 PG 和冻结快照。

## 派发与授权

core-site 接收操作和步骤两个参数，核对 hooks 目录、脚本、同名摘要文件的类型、属主、权限与 SHA-256。脚本只转发到 core-admin site。标准输入为单份 JSON，含 version=2、scope=first-cut、command、step 所在的 state、epoch、root。每次先查只读 handoff.db，核切换号、当前代次、boot、回退号、配置摘要和待执行意图。过时请求、坏校验、程序崩溃、超时、错误输出均不授权启动。

| 入口 | 操作 |
|---|---|
| inspect | status。取当前进程、8799 监听者、私有通道、真实 /health 和业务探针。不能从上条命令推断流量。 |
| node-fence | capture 在撤销许可前记录 pid、进程组及后代。stop_node 整停用户作业，snapshot 复查停机证据。 |
| evidence | preflight 收集四关，activate_public 和 activate_primary 分别核无旧写者或主区不可用，observe 核路由与副本。 |
| import | import_public 和 import_primary 使用组 1 导入内核，按区核对批次及输入摘要。 |
| traffic | start_public 验私有服务、入口、12 旧区与主区 503。start_primary 验两区可用。 |
| offline | stop_all、freeze、restore、sanitize、verify_return。现场核对停机，读取补充记录，调用离线整理和独立核验。 |
| node-return | start_node 以原 GUI 作业正常启动同一版 Node。确认进程身份、写权和主区及其他账号应答。 |

probe 只读。已完成返回 result=applied 和当次 Evidence。确认未启动或允许按同批次幂等续做时返回 result=absent、cut_id、epoch、step。perform 成功返回 true，控制器再次 probe 才可前进。无法判定时拒绝动作，修复后重跑同一命令。status 输出 Health。capture 只写本代的进程树清单。supplement 返回导出时间、切换号、切换代次和加密文件摘要，不输出业务正文。

## 安装依赖与文件

site.json 以 operations_sha256 固定 operations.json。后者包含 GUI uid、label、plist、Node 可执行文件、数据根、私有通道、密钥路径、旧区目录库、身份签发方、主账号及 12 个账号的批准摘要。账号摘要为 [issuer,subject] 无空格 JSON 的 SHA-256。vault 和 edge_root 必须同值，export_key 使用单独生成的 32 字节密钥，全部 0600。只允许同一版旧端产物。缺失密钥不得自行创建。

下表是与其他交付件的接口。每个程序配置绝对 path 和 sha256，要求 root 0700，stdin 只接收本次 JSON，argv 只传固定动作名（export-return 另传私有配置路径），stdout 只写指定结果，失败返回非零。不得用恒真脚本、示例报告或缺项的映射代替。若相应交付件的入口不同，在受信安装目录放同版适配程序。所有输入都绑定 root、cut_id、cut_epoch、epoch、wid、edge、release、pg_system_id、batch_root、step、rollback_id、snapshot。旧库副本与运行时配置不得对外发送。

| 配置名与动作 | 输入与成功输出 |
|---|---|
| probes admission | 另传 backup_hash、pg_hash。返回 cut_id、epoch、release、observed_ms、facts 和 audit。只读取实测的隔离、资源、恢复和业务演练证据。 |
| probes inspect | 另传 listener_pid 和 traffic。返回 switch/host.rs 的 Health。按发行版已有本地认证通道并行探测账号和主区，主区 503 对应 primary_writer=hold，验证许可、两端角色、未决数、作业和真实可用账号数。 |
| probes observe | 核对错路由、双写、资源上限及冻结后的主库未被旧区打开，返回布尔值。 |
| importer preflight | 校验 PG 外键与可独立激活能力、已登记的工作区目录、全量映射含共享飞书、数据格式与授权，返回布尔值。 |
| importer public 或 primary | inputs 为有序路径，source_hash 是各文件 SHA-256 原始字节拼接后再算 SHA-256。通过组 1 Plan 按同批次恢复和核验，返回 switch/plan.rs 的 ImportProof。 |
| exporter export-return | 固定到含 export-return 命令的 core-admin。执行时只传配置绝对路径。仅在退出 0 时接收 cut_id、cut_epoch、captured_ms 和 sha256，并核对 latest.json 与密文摘要。 |
| cleaner sanitize | 提供 candidate、report、logs、supplement（密文路径）、export（scope、directory、key_file、meta）、offline、emergency、exported_ms、legacy_directory。只在私有副本整理，写 report 文件，返回 true。 |
| cleaner verify | 同样参数，逐条执行固定查询，外键与完整性、不可重现及不可重发、登录、密文、同步重置均通过才返回 true。只读，不可再写触发器。 |
| cleaner decrypt-probe | 提供 candidate 和 vault，使用同版旧代码真实解开一条密文，返回布尔值，禁止输出原文。 |

## 证据与重入

- 预检核对全量 SQLite、PG 备份与还原，五条主流程各有 24 小时内正样本且无失败。六类外部资源由原端独占，无活动任务、未确认启动或冲突。隔离覆盖 12 个账号的拒读、拒写、主区停机时的登录、写入和事件，时效一小时。两份切回报告按交接链核对，PG 和配置与正式现场分离。
- stop_node 和 stop_all 需要 launchd 卸载且禁止自动加载、进程树及进程组退出、8799 空闲、两个私有通道无人持有、数据目录无打开者。不能只查主 PID。PG 离线时在确认退出后等待 16 秒并再次核实。进程或文件探测报错时停住。
- 停机前全量备份在可用窗口之外进行。停机后仅主区双库做 TRUNCATE checkpoint、WAL 清空核验、SQLite Backup 及完整性和外键核验，同时保留存在的 forget-journal.json。公共输入为 edge-primary.sqlite 和 edge-routes.sqlite。12 个账号只读抽取目录，不将账号库复制到公共输入。主区按 core.db、runtime.db 顺序导入。两次交权前各核密文、对象、投影、链、表数及本代 sealed 批次。
- 定时作业每 300 秒调用 core-admin site export --root，只有公共域接写且未切回时才工作。导出程序用独立密钥加密，在 <export_directory>/<cut_id>-<cut_epoch>/ 原子发布 latest.json 并保留三代。索引指向 <captured_ms>-<sha256>.enc。控制器保存选中索引，禁止整理中途重选。离线读取方须用 import::return_export::load 验证认证标签、域、行数及摘要，控制器不生成明文中间文件。PG 在线切回在两区冻结后现导，离线读取最近 15 分钟的同一轮记录并补保护日志。禁止向前一轮借数据。
- 整理程序处理状态写回、保护日志、设备和团队回执、遗忘原文与隐私文件、未决任务和外发、定时及协作。最后重置同步，仅保留一条新事件，同步 sqlite_sequence。序号及隐私代次取快照、导出及保护记录可见最大值再分别加 10 亿和 100 万。核对时检查安全整数范围。整理结果、报告与摘要一起原子发布。
- 整理程序将待处理账号标记写入副本 deleted-workspaces。确认注销必须有匹配的 deleted_subjects 和签发方、主体摘要。先写标记再移走目录。未知隔离只写 unknown，原目录必须仍在。account-workspaces 仅允许 64 位小写十六进制目录，不得放任何临时文件。启动前清理目标双库残余 WAL、SHM，每个文件同目录刷盘再替换。写完启动标记后，无论回执是否丢失，都不能再次覆盖数据库。

## 导出作业

将 operations.json 中的 exporter 指向独立安装的同版 core-admin。控制器为每次调用写入临时 0600 配置，只含 scope（cut_id、cut_epoch、edge、wid）、cluster（源 socket、port、database 和独立 export_role）、directory 和 key_file。没有标准输入数据。非零退出或输出缺字段均不能取用结果。密钥目录、导出根和 PG 数据目录不得相互覆盖。

按 pg_hba.conf 和 pg_ident.conf 的 peer 映射为作业单独创建本地登录角色 nex_return_reader。授予 BYPASSRLS、两区 schema USAGE、全部导出源和证据表 SELECT。禁止超级用户、创建角色或数据库、复制以及两区表和列的写权限。角色不可与控制和备份共用。导出程序在同一个 REPEATABLE READ READ ONLY 事务内读两区，控制器预检角色、证据表权限、目录和密钥。导出任务不能修改写权或访问 SQLite。

在 pg_data 外单独建立 0700 的 export_directory，export_key 是二者之外的 0600 私有文件，内容为独立生成的 32 字节随机二进制。PG 离线时只接受同一轮同一代且年龄在 0 到 900000 毫秒内的最近一份。保护日志补查退出和删除。时间间隔内的解绑要人工核对，提醒和报告可能重复一次。应急切回还会停用 GitHub 监控、股票和历史同步。
