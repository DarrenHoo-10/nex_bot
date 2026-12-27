# 首次切换与一键切回

在独立终端使用发行目录之外的控制程序。旧 Node 使用同一线上版本，正常入口始终由原用户作业启动。Rust 入口直接接管 127.0.0.1 的 8799。业务方的导入、导出、探针及离线整理程序须按[控制合同](control-contract.md)安装并完成隔离演练，模板不能直接用于生产。

## 值班操作

```sh
sw=/Users/Shared/nexbot-local/ops/core-switch
"$sw" status --scope first-cut
"$sw" rollback --scope first-cut
```

| 退出码 | 操作 |
|---|---|
| 0 | 已完成。切回后检查 pg_preservation_pending，PG 恢复后用 preserve 补封存。 |
| 20 | 未核实。保持停机边界，检查 status 返回的 traffic、recorded_route、pending、next_step 和 pg_error，修复后重跑同一命令。 |
| 30 | 切换失败，控制器已退回并核实正常 Node。核查错误和演练证据后再准备新一轮。 |

无有效 JSON、无退出码或其他退出码均按 20 处理。先核实实际流量与写权，交接记录只能说明上次意图。不能凭端口空闲就启动，不能手动清理 WAL、绕过许可、重置交接记录或覆盖整个数据目录。

若正常整理或核验失败，控制器不会启动旧端。优先等 PG 恢复后重跑 rollback。只有经人明确确认才执行下列应急操作。此操作使主账号全部登录和设备凭据失效，关闭主账号及共享飞书对外通道，需重新登录并逐项开启。仍须通过完整性、撤销和防重放核验。

```sh
"$sw" rollback --scope first-cut --confirm-emergency
```

## 安装与演练

- 将 ops、hooks、控制库和交接锁放在独立的管理员目录。使用签核版本的 core-admin、core-switch、core-site 和 core-launch。安装 Unix LF 脚本。hooks 目录及脚本为 root 0700，每个脚本的同名 .sha256 文件为 root 0600，仅包含 64 位小写摘要。按 site.example.json 和 operations.example.json 准备私有配置，替换全部示例值，计算实际 operations.json 和 core-site 的摘要，最后固定 site.json。控制目录 0700，文件 0600。
- 按模板安装系统 PG、旧区、入口、主区和五分钟导出作业。旧区只用私有签名通道，不能接触主区双库。两份保护日志分属入口和主区用户。原 Node 用户作业及其配置原样保留。确认原密钥、入口派生根、路由密钥、独立导出加密密钥均到位。密钥和账号均不进入仓库。
- 同机 PG 的私有 socket 组为 _nex_pg_clients。将 PG、Edge、Workspace、导入、影子与备份的本机账号加入此组，确认目录属组和 0750。预建日志目录和 startup.log，归 PG 用户、0600。核对 newsyslog 与按大小轮转的数据库日志保留期限。备份角色须授予 pg_read_all_data 和 BYPASSRLS；控制角色 nex_controller 保留只读 SELECT（含 control.import_chunk）、authority/freeze 控制权限以及 app 与 control 表的 MAINTAIN 权限，并授予 BYPASSRLS（`ALTER ROLE nex_controller BYPASSRLS`），以便在 `SET LOCAL row_security=off` 下核对两张 protection_commit 与在途计数；权限或 RLS 配置错误（SQLSTATE 42501/28*）会立即报 `invalid_config` 停下，绝不视为数据库离线。备份按 pg_export_snapshot 同一快照从目录枚举 `app` 与 `control` 的全部表做逐表行数与内容 SHA-256 摘要，并记录两 schema 下全部序列的 `(last_value, is_called)` 与仅角色清单。恢复时不执行 globals.sql，只在全新隔离集群创建必要的无登录角色，跳过初始化角色，拒绝表空间路径。恢复角色须能切换为受限 runtime 与 edge，核实本区与跨区 RLS。

在隔离 PG 和独立数据目录中分别完成 PG 在线、离线切回演练。用 switch-export-drill 从演练目录导出完整交接链，把报告放入受保护的 control/drills/<演练号>.json。两次均须在 24 小时内、60 秒内完整恢复、零重发，版本、控制程序、工作区与账号清单一致。应急结果不能代替正常演练。

```sh
"$sw" init --scope first-cut
"$sw" backup --scope first-cut
"$sw" restore-check --scope first-cut
"$sw" cut --scope first-cut
"$sw" status --scope first-cut
```

init 只初始化一次。backup 与 restore-check 可独立执行。保留最近五套核实过的日常备份，切前、手工及待核实点单独保留。磁盘按六项预算之外另留 10 GiB 或总盘 15% 的较高值。切回完成后用 preserve 补做 PG 封存，确认独立的新导入目标已就绪后才可用 next 生成新代次。

### 每轮使用新库

安装时的 nex_core 只提供初始配置。init 或 next 生成切换号后，首次 backup 或 cut 在交接锁下用 template0 建立 以 nexbot_ 为前缀、后接去掉连字符的完整切换号的数据库，由本机 PG 管理用户运行当前版本的全部迁移。控制器记录库的 OID、集群编号和切换号，更新 site.json 中的目标库，并为入口、工作区分别生成带切换号的服务配置。已存在同名库但没有创建回执时禁止接用。

preflight 在只读快照里验证 control.import_batch 没有任何批次，并逐表确认 app 没有数据。准备写入前再查一次。只有同一切换号可以续做已登记的尝试。切换失败或切回后，旧目标库设为默认只读，撤掉各写入角色的连接权并断开残留连接，保留数据供核查。PG 不可用时先恢复旧服务，按 status 提示运行 preserve，完成后才可 next。不删除数据库，也不用清表恢复空库。

status 的 target_database、database_oid 标识已登记的目标库。整理和核对各允许 15 分钟，解密探针允许 30 秒。故障时查看 cleaner_logs 中的私有日志路径。只记录固定步骤、计数、进度和错误码。

### 安装五分钟导出作业

1. 在 operations.json 填入与 PG 作业 `-D` 一致的 pg_data（模板为 `/Users/Shared/nexbot-local/pg17`），在其外预建独立的 export_directory（0700），在两者之外保管单独随机生成的 32 字节二进制 export_key（0600）。用绝对路径，禁止软链接和复用业务密钥。将 exporter 固定到含 `export-return` 子命令的同版 core-admin 及其 SHA-256。
2. 在源库为 export_role 单独创建 `nex_return_reader`，按 pg_hba.conf、pg_ident.conf 的模板配置本机 root 经私有 socket 的 peer 映射。授予 LOGIN、BYPASSRLS、源库 CONNECT、app 与 control 的 USAGE 和两区表 SELECT。禁止超级用户、管理权限、业务写权限及复用控制或备份角色。迁移后重新核对新增表权限。按[导出合同](control-contract.md)验收预检。
3. 在隔离演练机上先执行控制器 init，再由管理员在已签核的 ops 目录安装系统作业。首次安装命令如下。

```sh
job=cn.nexorai.core.export
plist="/Library/LaunchDaemons/$job.plist"
/usr/bin/plutil -lint "launchd/$job.plist" &&
  /usr/bin/install -o root -g wheel -m 0644 "launchd/$job.plist" "$plist" &&
  /bin/launchctl bootstrap system "$plist" &&
  /bin/launchctl print "system/$job"
```

检查任务每 300 秒运行一次。未交出公共区写权或已开始切回时，定时入口直接退出。其余时间每次调用 `core-admin export-return <配置文件绝对路径>`，非零退出丢弃输出。在线和定时导出按本次返回的文件核对密文摘要，最多保留三代。在线切回在冻结两区后重新导出，要求导出事务对两区给出的冻结证明 frozen 为真。离线切回按当前批次索引读取，年龄须在 0 到 900000 毫秒之间（含端点），损坏或超时不向前回退。

## 账号核对

只配置主账号摘要。控制器在准备时和停稳后各读取一次账号目录。查看 `status` 的 `accounts`，用 `prepared`、`stopped` 核对数量，用 `added`、`removed` 核对工作区编号。增减账号无需修改配置。若报告 `account` 错误，按编号核对目录归属、权限和双库，再按提示重试。切回后按 `expected` 核对必查账号数，已确认注销的不再计入。详见[本轮账号名单](control-contract.md#本轮账号名单)。

## 切换时序

| 步骤 | 8799 | 主区／旧区 | 重启核对 |
|---|---|---|---|
| 1 扫描准备名单，全量备份恢复并预检四关、空间、密钥和活跃任务 | 原 Node | 正常／正常 | 未停旧可重做预检 |
| 2 记录进程树，禁自启并整停旧作业，核实所有进程、监听和数据句柄 | 空 | 停／停 | 重验停机 |
| 3 重扫并固定名单，截断主区、各旧账号及附属库 WAL，备份主区双库和遗忘日志，补备新增账号双库 | 空 | 停／停 | 核清单、摘要和代次 |
| 4 提取身份目录，导入并核验公共域，执行 ANALYZE，复核统计后交权，启动私有旧区和入口 | Rust | 503／恢复 | 查公共写权和进程 |
| 5 导入并核验主区，执行 ANALYZE，复核统计后交权并启动 | Rust | 恢复／正常 | 查两区写权 |
| 6 核实路由和旧库未变，封存 PG | Rust | 正常／正常 | 仅重试缺失归档 |

第 2 步起，旧区目标 60 秒，主区目标 600 秒。主区交权前失败统一切回，公共域已接受的撤销随同一套日志恢复。锁冲突、过时代次与交权结果不明时停住。主区交权之后禁止自动切回，重跑已完成的 cut 仅观察。主区交权回执不明时可重跑 cut 核对同一笔交权，启动和状态探测有独立限时。

### 两次统计更新的预算与准入

第 2 步开始计时，两个时限都包含 ANALYZE。旧区恢复按停机 8 秒、快照 7 秒、公共导入核验 25 秒、统计更新 3 秒、启动与探测 15 秒规划，共 58 秒，留 2 秒余量。主区后续按导入核验 515 秒、统计更新 10 秒、启动与探测 15 秒规划，共 540 秒。这些数字用于演练分配。实际超时按原有的 60 秒和 600 秒总窗口判断，不能重新起表。

使用 PostgreSQL 17。预检要求 track_counts 开启，控制角色能读取导入分块，并对 app、control 中的目标表拥有 MAINTAIN。新增表或更新权限后重新预检。导出角色保持独立只读。status 和切换结果分别给出 public_analysis、primary_analysis，elapsed_ms 是该步实际耗时，tables 是核验表数。缺少统计、表集合变化或统计时间早于本次分析时禁止交权。先修复角色、配置或统计问题，再按 guidance.next_command 操作。

## 切回时序

| 步骤 | 8799 | 主区／旧区 | 重启核对 |
|---|---|---|---|
| A 停住。先撤许可，再并行停止主区、入口和旧区。冻结两区或证明停机并等待租约到期 | 空 | 停／停 | 每次重做 A 都重新探测 PG |
| B 备好候选。从冻结快照新建副本，选择本次导出，核对保护日志、两份报告、解密结果和候选摘要 | 空 | 停／停 | 失败后重跑 rollback，从 A 重新开始，另建目录 |
| C 换上并启动。预检后清理 WAL 和 SHM，逐文件替换，核对落盘结果，再启动原 Node 并探测所有账号 | Node | 恢复／恢复 | 按进度续完换入。记录启动许可后禁止再覆盖 |
| 接管后封存 PG | Node | 正常／正常 | 离线时待 PG 恢复后运行 preserve |

只有正常 B 段未完成且已有停机证明时才允许首次确认应急。重试应急时继续带上 `--confirm-emergency`。尚未授权启动时，普通 `rollback` 会放弃上次未完成的应急尝试并重新探测 PG。已授权启动后禁止改写已经接管的旧库。

PG 离线时按命令输出的时间段核对期间的解绑。切换后新内容保留在 PG，旧端只恢复约定的状态和删除记录。

## 目标 Mac 必测

1. 首先在隔离用户、独立端口环境核对 launchctl 的未加载返回、禁用状态、GUI 域、ps 进程路径和 lsof 的 IPv4、私有通道、跨用户可见性。注入孤儿 Pi、占用端口、打开数据文件、无法探测和作业自动拉起，任何一项未排除都不能落盘。
2. 验证系统重启后旧许可失效，逐步断电，尤其是公共已上线时主区导入失败、每次文件替换后、正常 Node 首条写入后丢回包。确认没有双写、二次覆盖或旧账号误开。
3. 使用同版真实结构的隔离副本核对 WAL、遗忘日志、投影、密钥解密、正常及新注册账号、注销和隔离、过期导出、停 PG、导出损坏及人工应急。逐个实测名单中旧账号的读写、主区 503 和恢复，检查请求重放与定时器。
4. 冷盘、热盘分别记录停旧到全部旧账号恢复、到主区恢复的耗时，并单列两次 ANALYZE 的表数和耗时，复核首批写入的触发器耗时。另记切回的退出、租约、恢复、导出、整理、复核、就位、启动各段耗时。Windows 合成数据不能作为目标机时限证明。

## 重试边界

- A 停住。每次准备候选前重新禁启、撤许可并并行停进程，重新探测 PG。在线时记录双区冻结完成时间，离线时复证退出并等待租约。旧端仍独占且从未交权时也要核目录、密钥、WAL 和 SHM 后才能重启。
- B 备好候选。每个尝试使用新目录，恢复、选取补充记录、整理、核验是一段操作。失败后普通 rollback 重新执行 A 和 B。可以明确追加 --confirm-emergency 进入应急整理，仍须通过 A 与全部安全核对。
- C 换入并启动。比较两个报告和三个文件的摘要，按 published.json 逐文件继续替换，再核实目标摘要。写入 armed 记录后只核对接管状态，禁止再次替换。完成后单独处理 PG 封存。

输出 guidance.availability 说明受影响账号，guidance.next_command 给出可复制命令。普通候选失败且已有停机证明，或正在重试已确认的应急切回时，额外提供 guidance.emergency_command。先阅读 guidance.emergency_effect 并明确确认后果。
