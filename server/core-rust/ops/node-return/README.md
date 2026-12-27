# 旧 Node 主区离线切回

这是独立的运维程序。线上 Node 的入口和所有现有 TypeScript 均保持原样。整理只处理控制器从闭库备份新复制的私有目录，核对和解密探针只读。程序不启应用、定时器、设备网关或外部连接。

## 与控制器接线

同一个 `core-admin` 注册 `sanitize`、`verify`、`decrypt-probe`。operations.json 的 cleaner 指向这个可执行文件，配置其摘要。动作从 argv 传入，控制器的版本 2 JSON 从 stdin 输入。退出 0 且 stdout 为 JSON 布尔值 true 才算成功。错误不打印业务行、密钥、账号、路径或下游异常正文。

- 发行准备时用同版本源码及依赖单独运行 `node server/core-rust/ops/node-return/build.mjs <私有空目录>`，产物为 `return-cleaner.mjs`，命令输出其 SHA-256。将其装在受保护的绝对路径。Node 24 二进制和脚本用真实路径，Unix 上由 root 持有且不允许组和其他用户改写。脚本模式 0600。不要放入旧 Core 启动包或自动加载目录。
- 在控制根目录的私有文件 `return-cleaner.json` 提供 `cleaner_js`（脚本绝对路径）和 `cleaner_sha256`（小写摘要）。新版控制器也可直接传这两项。其余四项 node、vault、issuer 和 accounts 从控制器已核定的 `operations.json` 取得。accounts 使用 wid 到旧账号目录摘要的映射。不要在参数或 stdout 传密钥值。
- Rust 端核对选定代次和密文路径，调用 `import::return_export::load`、`protection::scan`，仅用子进程匿名管道传递解封结果。密文索引见 [导出约定](../../crates/core-admin/src/import/return_export/README.md)。导出过期或损坏时拒绝常规离线操作。只有控制器明确选定 offline 和 emergency 并撤掉原选择，才走失效重登录路径。
- `sanitize` 要求 batch_root 下的独立 clean 目录和同级 report.json，工作副本含 core.db、runtime.db 和可选的 forget-journal.json。由控制器保证停机、选定日志和 legacy_directory、保护配置文件、封存结果和输入摘要。失败后丢弃本次临时副本，从原快照重新复制。不要在旧进程的数据目录或上次半成品上整理。
- `verify` 读取同批报告与已封存副本，重新运行固定查询、逐键查授权和删除、复核目录标记、完整性、外键、解密与同步窗口。每次都按当前时刻复查到期定时。控制器需核对整个候选目录和报告的摘要未改变。核对后禁止再对候选数据库写入。
- `decrypt-probe` 使用旧 CoreStore 的解密方法，在指定主区库中实际验证一项已有密文。没有密文样本、密钥错误、密钥文件不安全或不存在都返回失败。控制器另核账号目录、原根密钥和文件权限，并按标记完成目录迁移。unknown 对应的账号保留原目录，只有 confirmed 可移走。

## 核对口径

报告含批次摘要、分表输入数、跳过的父行依赖、删除数、保护记录裁决数、目录操作数、提示、同步基数和固定查询异常数。只有已覆盖的库存允许按旧键差集确认物理删除。软删保险库条目按旧回收站保留密文，已清除的按原外键顺序删除。活跃待办单独引用的附件不会随一条聊天引用消失。旧版迁移 52 已删除 personal_connector_grants，当前权限在 personal_connectors 的 credential、tools_json 和 enabled 中。

切回后不补发旧定时和作业报告，不重排协作邮件，已派出的未知操作没有伪造成功记录。飞书使用旧版 needs_reconciliation 分片状态，企微保留 unknown 占位。已停用的飞书连接也停用相关订阅与投递目标。清空飞书聊天缓存。事项涉及遗忘时清理查找缓存，因为查询文本本身可能含已遗忘内容。

离线空窗由 report.reviewWindow 给出起止毫秒数。期间的解绑需人工核对，报告或提醒可能重复一次。会话摘要重试、事项提炼、向量化、编书、外部整理助手唤醒和健康检查沿用旧逻辑，可能产生模型费用或提醒待办。纯显示缓存可能暂留，已删除和遗忘的数据仍做实质核对。正常启动的 bootId 由旧进程重新生成。

## 隔离验证

在已安装仓库依赖的环境使用 Node 24，分别执行 `node --experimental-transform-types server/core-rust/fixtures/return/fixture.mjs` 和 `node --experimental-transform-types server/core-rust/fixtures/return/verify.mjs`。这两份专用夹具只在临时目录创建合成数据库。Rust 用例使用授权的空 PostgreSQL 测试库，过滤 `return_export::`。
