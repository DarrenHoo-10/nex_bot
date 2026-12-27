# 旧 Node 主区离线切回

这是独立的运维程序。线上 Node 的入口和所有现有 TypeScript 均保持原样。整理只处理控制器从闭库备份新复制的私有目录，核对以只读方式打开数据库，另写核对报告。解密探针只读。程序不启应用、定时器、设备网关或外部连接。

## 与控制器接线

同一个 `core-admin` 注册 `sanitize`、`verify`、`decrypt-probe`。operations.json 的 cleaner 指向这个可执行文件，配置其摘要。动作从 argv 传入，控制器的版本 2 JSON 从 stdin 输入。退出 0 且 stdout 为 JSON 布尔值 true 才算成功。发现阻断项返回 false、退出 0，程序出错返回 false、退出非零。标准错误仅输出固定阶段名、错误码和每五秒的耗时计数。

- 发行准备时用同版本源码及依赖单独运行 `node server/core-rust/ops/node-return/build.mjs <私有空目录>`，产物为 `return-cleaner.mjs`，命令输出其 SHA-256。将其装在受保护的绝对路径。Node 24 二进制和脚本用真实路径，Unix 上由 root 持有且不允许组和其他用户改写。正式安装的脚本模式 0700。不要放入旧 Core 启动包或自动加载目录。
- 从受 `operations_sha256` 保护的 `operations.json` 读取 node、vault、issuer、cleaner_js。后者与其他程序项格式一致，含 `path`（脚本绝对路径）和 `sha256`（小写摘要）。执行前重新核对脚本文件权限和摘要，禁止从 stdin 指定替代脚本。
- 旧 Node 停稳后，控制器从目录生成本次名单并将其和摘要写入切换记录。`sanitize`、`verify` 的控制器请求顶层都要传该记录中的 `accounts`，键是工作区 UUID，值是账号目录名（64 位小写十六进制摘要）。允许空对象 `{}`，缺失即停。程序忽略安装配置和演练时的名单。整理前将本次名单和尝试编号的摘要写进 `.sanitizing`，核对时独立复算。条目顺序可以变化，账号和目录的对应关系须一致。
- 切换期间新注册的账号从旧区目录库和已选导出的身份记录补入。确认注销的写入注销标记，未确认的保留隔离。控制器按停稳名单逐个核对仍应在场的账号，并接纳后续合法注册。主库解密探针只校验主库密文，不推断账号名单。
- Rust 端核对选定代次、密文路径、两区日志的原始字节摘要和控制器的输入。调用 `import::return_export::load`、`protection::scan`，仅通过子进程匿名管道传递解封结果。密文索引见 [导出约定](../../crates/core-admin/src/import/return_export/README.md)。offline 记录 PG 当时能否联络。emergency 仅由控制器在人工确认后设置，可用于在线和离线场景。应急不接受补充文件，常规切回必须有同一轮的可用导出。
- PG 在线常规切回只用两区同一事务均已冻结的导出。日志缺失、断尾或损坏时，丢弃受影响的整份日志，按冻结导出处理，仍核验另一区。两阶段均向标准错误输出固定告警码。`details.json` 的 `logIssues` 按 edge 和 workspace 记录原因，`logFallback` 写明 frozen_export 或人工确认的 emergency。离线常规切回必须有两份完整日志。控制器核定摘要后文件又发生变化时停止本次尝试。
- `sanitize` 只接受 `<batch_root>/<attempt>/` 下与冻结的 primary 目录逐字节一致的两库和可选遗忘文件。任何数据库写入前独占创建启动标记并刷盘。失败后整份作废，重试时由控制器换用新的尝试编号，从原快照重建副本。
- `verify` 从原快照和选定证据独立计算同步基数，用只读连接重查候选的授权、删除、标记、队列、完整性、外键、密文和同步窗口。核对阶段不读取整理报告或明细。核对后禁止再写候选数据库。
- `decrypt-probe` 使用旧 CoreStore 的解密方法，在指定主区库中实际验证一项已有密文。没有密文样本、密钥错误、密钥文件不安全或不存在都返回失败。控制器另核账号目录、原根密钥和文件权限，并按标记完成目录迁移。unknown 对应的账号保留原目录，只有 confirmed 可移走。

## 核对口径

应急模式关闭共享飞书、设备授权、自动放行和外部通道，要求重新登录。主人身份仍须连接到主库的有效用户，登录会话失效不会撤销该身份。撤销但未确认注销的其他账号按隔离处理。两份报告遇到坏日志时包含 logIssues、logPositions（从 1 开始的首个异常帧）、logFallback、untrustedFrom。保护帧没有时间字段，整份日志从本次切换开始即不可信，无法读到起点时用 0 表示无可信时间下界。状态值不在允许范围时停止，表名、字段和值只写在候选私有目录 invalid-state.json。

结果未明的遗忘按旧端删除标记隔离正文，撤下附件和派生摘要。关联任务的正文和输入另存为主库 return_isolation 中的密文，旧端不会从该表取上下文。群消息删除会撤回派活截图、重置群游标并清理投影。企微后台报告沿发起任务和委派来源补齐未知回执。核对从冻结副本和最终文件重新查询，无需整理报告或整理阶段推导出的名单。

两阶段按 [控制器报告约定](../control-contract.md#离线整理与核对报告格式codex-27-与控制器共用) 各自在候选目录写 `report.json` 和 `verify.json`，文件模式 0600。两份报告都完整回传 input、17 类阻断计数、同步基数和实测值。数据库关闭后计算 core.db、runtime.db、可选 forget-journal.json 和全部账号标记的原始字节 SHA-256，缺失遗忘文件记为 null。控制器另行重读报告和文件核验。分表输入数、未匹配的父行、删除数、保护记录裁决数、目录操作数、提示和细分异常计数写在 `details.json`。

只有已覆盖的库存允许按旧键差集确认物理删除。软删保险库条目按旧回收站保留密文，已清除的按原外键顺序删除。活跃待办单独引用的附件不会随一条聊天引用消失。旧版迁移 52 已删除 personal_connector_grants，当前权限在 personal_connectors 的 credential、tools_json 和 enabled 中。

切回后不补发旧定时和作业报告，不重排协作邮件，已派出的未知操作没有伪造成功记录。飞书使用旧版 needs_reconciliation 分片状态，企微保留 unknown 占位。已停用的飞书连接也停用相关订阅与投递目标。清空飞书聊天缓存。事项涉及遗忘时清理查找缓存，因为查询文本本身可能含已遗忘内容。

离线空窗由 details.json 的 reviewWindow 给出起止毫秒数。期间的解绑需人工核对，报告或提醒可能重复一次。会话摘要重试、事项提炼、向量化、编书、外部整理助手唤醒和健康检查沿用旧逻辑，可能产生模型费用或提醒待办。纯显示缓存可能暂留，已删除和遗忘的数据仍做实质核对。正常启动的 bootId 由旧进程重新生成。

## 隔离验证

在已安装仓库依赖的环境使用 Node 24，以 `node --experimental-transform-types` 分别运行 `server/core-rust/fixtures/return/` 下的 fixture.mjs、verify.mjs、contract.mjs、review.mjs 和 mutations.mjs。夹具只在临时目录操作合成数据。mutations.mjs 在内存中逐项替换整理条件，核对模块使用未改动的源码。

Rust 用例使用授权的空 PostgreSQL 测试库，过滤 `return_export::`。Windows 上另显式运行被标为 ignored 的 `handback_controller_to_legacy_node`，提供 `CORE_RETURN_TEST_NODE` 指向 Node 24，依赖在其他仓库副本时用 `CORE_RETURN_TEST_PACKAGES` 指向该副本根目录。夹具调用快照、恢复、控制器校验、凭据探针，并在临时副本启动旧 Node 检查回环健康响应。仅测试使用源码加载器，正式安装须用核定的独立脚本。
