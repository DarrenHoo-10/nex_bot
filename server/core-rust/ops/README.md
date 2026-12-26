# 首批主区交接工具

只用于主账号及其公共职责的首次交接。操作者须在独立终端操作。Windows 的 Rust 演练使用本地替身，不能据此允许现场接写。生产端缺少任何钩子或证据时保持当前安全边界，禁止填写假成功值。

## 值班操作

独立终端使用预先安装在发行目录之外的入口。该程序调用同目录固定的 core-admin，它是控制器，运行不需要 NexBot、在线 Rust 服务、聊天或浏览器。主区和公共区一起回退。回退期间产生的新数据保留在 PG，旧端看不到这部分数据。其他账号继续使用自己的原库。

```sh
/Users/Shared/nexbot-local/ops/core-switch status --scope first-cut
/Users/Shared/nexbot-local/ops/core-switch rollback --scope first-cut
```

| 返回码 | 操作 |
|---|---|
| 0 | 指定操作已完成。对 rollback 表示原端接管已核实。检查 pg_preservation_pending，待 PG 恢复后用 preserve 完成封存。 |
| 10 | Node 受限服务已核实。按 paused 逐域核对，禁用的域不得自动启用。 |
| 20 | 接管未核实或仍有封锁。看 status 中的实际 traffic、recorded_route、phase、pending、next_step 和 launchd_pg_n_g_w。保留现场并修复证据或控制通道，重跑同一命令。 |
| 30 | 切换未通过，自动退回且核实了旧端。查阅 error、paused 与交接记录。 |

没有有效 JSON、程序崩溃或其他返回码一律按 20 处理。控制目录不可读、无法证明进程树退出、隔离文件损坏而无法限定范围时禁止手动指回旧主库。切回命令可以重入。已完成的 rollback 只复查接管。已禁止全量覆盖旧 data 目录、手动删除 WAL、重置旧交接记录或强开双主。

## 受限模式恢复

在独立终端先检查实际路由、阶段与未决项。遇到 20 先排除进程、文件、代次或证据错误。PG 曾经离线时，恢复连接后执行 preserve，再核对保护记录。

```sh
sw=/Users/Shared/nexbot-local/ops/core-switch
"$sw" status --scope first-cut
"$sw" pending --scope first-cut
"$sw" preserve --scope first-cut
```

每次只结清一个键。把 pending 所列的 key 粘贴给 read，选择该条对应的域运行。保护意图使用 protection。登录、聊天或协作分别使用 identity、conversations 或 teams。命令通过受信提供方核对原请求和回执，不能传入自拟结果。

```sh
read -r key
"$sw" reconcile --scope first-cut protection "$key"
read -r key
"$sw" reconcile --scope first-cut identity "$key"
read -r key
"$sw" reconcile --scope first-cut conversations "$key"
read -r key
"$sw" reconcile --scope first-cut teams "$key"
```

确认登录撤销和隔离清单完整，核对聊天历史及旧消息收据，确认协作无未决派发或重复启动。若某域因保护日志尾帧不完整而暂停（`incomplete_protections`），必须先在 PG 恢复后执行 `preserve` 并结清对应 `protection` 待核对项，再执行 `resume-domain`（控制器会从冻结 PG 复核全部已封存保护记录，PG 离线或存在未入账封条时拒绝解封）。仅对 paused 仍列出的域逐项执行下列命令。每一步重新核对 pending。出现未核实或冲突对象时保留该对象的限制。只读查询继续执行身份和隐私校验。全部解除后应看到 NODE_ACTIVE、traffic=node、退出码 0。

```sh
"$sw" resume-domain --scope first-cut identity
"$sw" pending --scope first-cut
"$sw" resume-domain --scope first-cut conversations
"$sw" pending --scope first-cut
"$sw" resume-domain --scope first-cut teams
"$sw" status --scope first-cut
```

## HOLD 状态受控脱困出口

当切回因保护日志缺失或中间损坏停在 `phase=HOLD`、`next_step=route_legacy`（返回码 20）时，普通 `rollback` 会持续保持封锁。严禁手改旧库或跳过保护日志。值班人员按 PG 当前是否可达，仅可二选一执行：

1. **PG 可达（数据库可用）**：确认 PG 已可连接后执行，控制器会原子冻结 PG、以冻结态 `control.protection_commit` 与 `app.protection_commit` 核对本地日志有效前缀；若全部已封存保护记录均在前缀中，直接安全推进切回；若有已封存记录因损坏丢失，则将缺失 `operation_id` 记入 `cut_protection(pending)`、撤销全部旧会话（如涉及身份日志）并保持所涉域暂停（`NODE_SAFE`，返回码 10），待逐条核对后解封。

```sh
"$sw" recover-hold --scope first-cut pg
"$sw" status --scope first-cut
"$sw" pending --scope first-cut
```

2. **PG 不可达（数据库离线）**：确认短期无法恢复 PG 且必须先恢复旧区 12 账号与主区受限服务时执行。控制器保留有效前缀、将受损身份日志对应全部旧会话置为撤销、强制暂停所涉域（身份日志暂停 `identity`；工作区日志暂停 `bots`、`conversations`、`memory`）并写入 `incomplete_protections`，以 `NODE_SAFE`（返回码 10）恢复服务；PG 恢复后须依次执行 `preserve`、`reconcile protection` 与 `resume-domain`。

```sh
"$sw" recover-hold --scope first-cut offline
"$sw" status --scope first-cut
```

## 隔离演练报告导出

正式切换前，在独立 PG 集群与独立演练目录中完成一次在线切回演练和一次离线切回演练，使用 `export-drill` 从演练目录导出带 `handoff.db` 完整哈希链的报告，复制到生产 `control/drills/<cut_id>.json`（权限 0600，root 持有）。生产门槛核对发行版本 `release`、控制程序摘要 `supervisor_sha256`、主区/公共区及 12 个旧账号清单、24 小时时效与完整回退操作链，不要求演练 PG `system_identifier` 或目录路径与生产一致。

```sh
/Users/Shared/nexbot-local/ops/core-admin switch-export-drill --scope first-cut --root /path/to/drill/control /Users/Shared/nexbot-local/control/drills/<drill_id>.json
```

## 安装与保护

- 只有 launchd 的 legacy 作业可以启动 Node。提前按交接记录安装 root 持有的 permits/node-mode，0644。legacy-only 使用 service.js 的签名通道。node-safe、node-active 使用现场安装的受信模式入口 node/core/return.js，root 持有、0444 或 0644，消费 CORE_NODE_MODE_FILE。它须核对模式文件和交接记录的 cut、代次和 boot，缺失时拒绝启动。切换时先卸载旧模式再原子更新文件。node-return 钩子只做验证和控制，禁止另起第二个 Node。旧版默认自动恢复全部定时器，严禁替用。
- 旧区从 G 停止至 route_legacy 经核验前有短暂中断，包含必要的停机与租约到期等待。此外单次切回会依次将 `permits/node-mode` 从 `legacy-only` 切至 `node-safe` 再切至 `node-active`，每次变更均先卸载重启 `cn.nexorai.core.legacy`，因此其余 12 个旧账号在单次切回中会经历三次短暂断连抖动，上线前须在目标 Mac 上实测每次中断时长。route_legacy 由站点适配器核对公共凭据并向 N 签发请求，必须验证旧区实际可用和主区返回 503，随后才恢复主区副本。旧区进程只接受签名请求，禁止将浏览器直接转发给它。切回前须实测这段时间，未安装适配器或无法证明隔离时保持 HOLD。
- 同机 PG 的私有 socket 组为 _nex_pg_clients。将 PG、Edge、Workspace、导入、影子与备份的本机账号加入此组，确认目录属组和 0750。预建日志目录和 startup.log，归 PG 用户、0600。核对 newsyslog 与按大小轮转的数据库日志保留期限。备份角色须授予 pg_read_all_data 和 BYPASSRLS；控制角色 nex_controller 仅保留只读 SELECT（及 authority/freeze 控制权限）并授予 BYPASSRLS（`ALTER ROLE nex_controller BYPASSRLS`），以便在 `SET LOCAL row_security=off` 下核对两张 protection_commit 与在途计数；权限或 RLS 配置错误（SQLSTATE 42501/28*）会立即报 `invalid_config` 停下，绝不视为数据库离线。备份按 pg_export_snapshot 同一快照从目录枚举 `app` 与 `control` 的全部表做逐表行数与内容 SHA-256 摘要，并记录两 schema 下全部序列的 `(last_value, is_called)` 与仅角色清单。恢复时不执行 globals.sql，只在全新隔离集群创建必要的无登录角色，跳过初始化角色，拒绝表空间路径。恢复角色须能切换为受限 runtime 与 edge，核实本区与跨区 RLS。

- 模板根为 /Users/Shared/nexbot-local，父目录仅管理员可写。ops 内放入同一次签核的 core-admin、core-switch、core-launch、core-site，均须使用 LF。core-site 由控制器核摘要，root 持有、0700。钩子只由 root 安装在 ops/hooks，0700，每个同名 .sha256 文件仅写 64 位小写散列，0600。安装器须独立校验整个发行清单和本工具，不允许服务进程改写。
- control 为 root 独占的 0700 目录，包含 site.json、switch.lock 和 handoff.db。配置只填固定本机路径、身份编号、发行清单摘要、控制器证据程序摘要与实测预算，按 site.example.json 替换全部示例。首次选用未占用且高于两个 PG 目标代次的 initial_epoch。开始后固定配置指纹。交接日志不跟发行物、PG 或 SQLite 业务快照一起回滚。目录需要独立备份。缺失或冲突不能就地重新 init。
- permits 为 root 持有且服务不可写的 0755 目录。许可文件只有模式、cut_id、代次、系统启动号和启动标识。主机重启必须重新核验旧代退出及交接状态。没有相符许可，启动器不会创建 G/W。运行中的两个进程还要由组 0 接入本地控制通道和 PgStore Permit，控制通道丢失立即停新工作。PG 进程租约 15 秒，每 5 秒续约。禁止单凭心跳超时改写交接记录。
- 为 G、W、N、数据库和备份维护分别安排身份。G/W 配置按各自用户设置 0400 或 0600，内容仅引用各自可读的密钥文件。保护日志目录拆为两个独立的 0700 目录：`/Users/Shared/nexbot-local/recovery/edge`（归 `_nex_edge`）与 `/Users/Shared/nexbot-local/recovery/workspace`（归 `_nex_work`）；`root` 仅在激活前预建日志文件并 `fchown` 交给对应服务用户（0600），切回时由 `root` 只读扫描，绝不共享同一 0700 目录。N 配置只列非主账号、已派生的分区钥匙和签名文件。禁止给 N 根钥，禁止给 W 旧库、其他账号、公共控制表、交接目录或对象存储跨区凭据。不要把密钥写进模板、argv、控制台或备份包。对照本机 ACL 实测错误用户拒读。
- inventory 由受信导出方明确枚举。main 和 runtime 对应主区 core.db、runtime.db。accounts 对应 12 个旧区的 core.db。databases 枚举对应 runtime.db、N 目录库、其他 SQLite 账本。files 枚举脱密配置、对象版本和引用、注销意图、交接记录导出、保护文件及其他需要保留的文件。名称仅允许 ASCII 字母数字与下划线。不能放入设备私钥或可用口令。源为无链接私有文件，活库必须进入数据库清单。备份和主区冻结快照分别生成，不用文件复制代替 SQLite 在线备份。
- PostgreSQL 17 使用全新数据目录和本机私有 socket，PGDATA 与备份 0700、socket 目录 0750。核实 Homebrew 安装路径，禁止重复初始化默认实例。将示例 postgresql.conf、pg_hba.conf、pg_ident.conf 适配独立数据库角色。控制角色必须能查状态、按代次改两条 authority、调用 control.freeze 及读取 import_batch。备份角色需能完整读取，不可用单区角色代替。主机维护身份映射须另行核实，禁止 trust。恢复演练使用另一个空实例、不同 socket、端口和初始化角色，隔离网络并禁止业务连接。预先核对 globals.sql 的角色及表空间，禁止指向既有数据路径。每次新演练准备全新空实例，不能清空原实例。
- 把 launchd/ 中四个模板交由发布流程安装在 /Library/LaunchDaemons，root 持有、0644。PG 前台运行，G 与 W 分作业，旧 N 只服务旧区。核对上游 8799、G 8800 与内部 socket。先就绪 PG 与权限探针，再取得 Node 主区冻结和公共独占交接证据，再开放 G 和旧 N，最后开放 W。关停先撤许可，再停 W/Pi 子树，最后隔离 G，保留 N。异常退出由 launchd 限频重启，不能自动改变归属。job 已卸载不代表退出证明充分。
- 连接池起始上限 W 6、G 2、导入 2、影子 2、备份与维护 2，PG 总量 24。16 GiB 机器初始软预算为系统 5 GiB、Node 2.5 GiB、PG 2 GiB、G 384 MiB、W 640 MiB、Pi 总计 3.5 GiB、突发保留 2 GiB。RSS 限制为提示，组 0 仍须消费预算、控制并发和限流。主区 Pi 槽位在同机测量前为零。两端共享许可，旧用户保留量优先。先停影子和导入，再限制新增 Pi，持续越线应执行 rollback。
- 各角色私有日志目录提前创建，newsyslog.conf 仅轮转脱敏启动记录。PG 轮转置于专有日志目录。进程业务输出不送到共享日志。诊断只取随机交接号、动作、耗时、状态、计数和发行标识。严禁粘贴原始响应、正文、凭据、路径参数或恢复台账。

## 切换与演练

用同一 core-switch 入口，子命令均须跟 --scope first-cut。

1. init 独占创建控制库。保存 cut_id、cut_epoch、发行清单和主区及公共 wid。确认四道门槛的原始证据、独立终端及旧发行物可用。导入目标由受信维护者提供空白 HOLD 或 NODE_ACTIVE 作用域。
2. cut 逐步执行或从意图恢复。先整套备份和恢复验证，后停主区新派发。先核对工人、附件、设备和收据，再冻主区、导入。此期间旧公共服务继续。另起公共窗口后停止旧连接和重连，重读公共快照，核对目录、登录与共享 inbox。以公共行优先的顺序锁住两个 PG 目标，在同一事务复查各自的已封存批次并交接。先 G 后 W。最后核对主区旧端零写、零回落以及另外 12 区正常。
3. 每次动作开始前将 pending 写入 SQLite，FULL 同步及哈希链复查。中断后重跑同一次 cut 或 rollback。已完成的操作要先查收据。检查出其他代次、文件损坏或不明写者时先排障。公共窗口受 public_timeout_ms 约束，主区按 600 秒约束。不要把这两个时间相加当作登录超时。
4. rollback 首先持久化更高代次与唯一 rollback_id。激活应答丢失按可能已写处理。核实自动重启已禁、进程及子树退出、socket 关闭。PG 可用时两行一起 freeze，离线时要求独立证明到期与不可重启。只在独立候选副本中准备回退。先写保护记录，再按域处理旧任务和回执，初次启动 NODE_SAFE，换启动号和隐私代次。接管失败保持 HOLD 或已核实的受限服务。禁止客户端缓存回灌。
5. preserve 在 PG 恢复后冻结原代、保留 PG 并补做归档。next 只接受已核实、无整域暂停、已封存且候选库中零未决对象（`cut_effect` 无 `unknown`/`conflict`、`cut_protection` 无 `pending`、`incomplete_protections` 为空）的旧端。重新切换须另备空目标和新一套证据，不能覆盖旧批次。另注意公共窗口内 `SnapshotPublic` 复用 `primary/runtime.db` 前会快速核对活 `runtime.db` 头与 `-wal` 零变更，而主区（T1 `primary/core.db`）与公共域（T2 `public/core.db`）在身份镜像表上存在受公共窗口约束的短暂时间差。
6. backup 在低负载时生成独立日常恢复点。restore-check 在独立实例验证最新日常副本。备份含 PG custom 归档和不带密码的角色定义，恢复运行 pg_restore 的出错即停单事务模式，再由导入核对方复查内容、密文、权限和业务链。保留最近五套已验证的日常点，切前、手工及未核实点单独保留。本工具不自动删除旧备份。磁盘准入按实测六项开销之和另留 10 GiB 或总盘 15% 的较高值，每分钟查 status 监控空间，不手删 WAL。

具体接口见 [本机控制合同](control-contract.md)。模板尚未在 Mac 安装或运行。
