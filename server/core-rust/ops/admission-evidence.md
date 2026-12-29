# 切换准入证据 v1

`core-site doctor` 只向标准输出返回自检数据。管理员在本批备份、还原和隔离演练完成后运行 `core-site admission`。命令重跑只读自检，核对演练产物，并在 `batch_root/evidence/` 发布 `drills.json` 与 `resources.json`。目录为 root 0700，文件为 root 0600 单链接普通文件。每份文件在同目录写临时文件、刷盘、原子改名并同步目录。读取方同时验证两份的批次及采集号。发布中断后重跑 admission。

每份为单个 UTF-8 JSON 对象，无额外字段。两份使用相同的顶层字段，只有 `kind` 和 `payload` 不同。

|字段|约定|
|---|---|
|version|整数 1|
|kind|字符串 drills 或 resources，须与文件名一致|
|capture_id|本次发布新生成的非零 UUID|
|cut_id、wid、edge|本批切换号、主区、公共域的 UUID 字符串|
|epoch|正整数，取交接记录当前代次|
|host_sha256|从本机 IOPlatformUUID 经固定域前缀 nexbot-site-v1/ 及 SHA-256 得到的小写十六进制摘要。禁止保存原机器编号。|
|release、config_digest、backup_hash、pg_hash|64 位小写十六进制，依次取发行摘要、站点配置指纹、旧库备份摘要、切前 PG 备份摘要|
|pg_system_id|目标 PG 系统标识，非零十进制字符串，保留 64 位精度|
|database_oid|本批目标库 OID，正整数|
|observed_ms|两份核实完毕时的 Unix 毫秒数，允许向未来偏差 5 秒，有效期 30 秒|
|payload|下表列出的对象|

|文件|payload 必填字段|
|---|---|
|drills.json|facts、restored_files、restore_errors、flows、isolation、isolation_ms、drills、scenarios|
|resources.json|resources、active_workers、unconfirmed_starts|

`facts` 是已经实测的 `switch::Fact` 的 snake_case 字符串数组，按集合校验并拒绝重复值。除 scenarios 外，其他字段的类型与 `switch::Audit` 同名字段完全相同。数组元素按现有 `FlowSample`、`IsolationSample`、`Drill`、`ResourceSample` 序列化。嵌套 `Drill.pg_system_id` 沿用 Rust 的 i64 整数，解析时不得经浮点数中转。两次正常切回演练分别为在线和离线，带有可复核的隔离库编号及交接链摘要。应急切回不能代替任何一次正常演练。

探针只读两份证据。文件缺失、读取异常、格式不符、采集号不同、绑定字段与当前切换记录不符、过期或测量失败都要拒绝并指出文件及原因。不能用当前时间替换原始测量时间。认证后的两份 payload 去掉 facts 和 scenarios 并合并，再加顶层 backup_hash、pg_hash、config_digest，得到 Audit。向控制器返回 cut_id、epoch、release、observed_ms、facts 和 audit，字段沿用 `site::actions::Admission`。控制器仍负责验证各项门槛和原始演练交接链。

## 现场与演练的边界

- 本批现场重新核对 SQLite 备份和恢复副本、切前 PG 备份、目标数据库编号、角色、进程、作业、端口和资源写权。只有控制器的导入预检及现场检查都通过后才自动调用发布程序。发布使用独立的 120 秒预算，控制器给整个预检预留至少 570 秒。
- 提前演练的输入是 control/drills/measurements.json 和 control/drills/<演练号>.json。前者为私有的版本 1 JSON 对象，字段为 version、host_sha256、release、template_sha256、bootstrap_count、pg_system_id、wid、edge、scenarios、flows、isolation、isolation_ms、drills、facts。后者是控制器从演练站点导出的 DrillReport。
- 机器硬件摘要、发行摘要和配置模板摘要须与目标一致。template_sha256 使用 site/template.rs 的 sha256 计算，覆盖发行、限时、预算、清单槽位、角色、签发方、提供程序摘要和调度脚本模板。安装路径、端口、作业名、实例和账号编号不参与计算。每个站点另有完整配置指纹，覆盖 mode 和 operations.json 摘要。目标顶层的 config_digest、pg_system_id 始终来自当前目标记录。
- 演练集群编号用非零十进制字符串表示，必须与正式集群不同，且与演练回执、明细和交接链一致。正式命令核验本地调度脚本实际字节，按同版模板将安装根替换为演练根后再核对演练脚本摘要。脚本安装时使用 LF。
- 演练独立随机生成 wid、edge 和旧账号编号，绝不复制正式站点身份。演练标记与演练站点配置相符才能启动和导出。交接记录、报告及演练头的工作区编号必须一致。演练旧账号数和隔离实测数均须覆盖正式停稳名单。若准备后又有新增，停稳时重新核对覆盖数量。
- 只有已核验的演练站点首次预检可在 scenarios 和 drills 均为空、bootstrap_count 为 0 时登记一次 bootstrap。此时仍要求本轮真实资源、备份还原、五项业务流与隔离样本。演练站点使用本机该演练实例的身份和集群编号。交接记录的证据目录保存 bootstrap.json，记录缺项、轮次和配置指纹。最终证据中 bootstrap_count 只能是 0 或 1，单独的引导记录不算切回成功。正式站点永远要求全套实测和两份成功的正常切回报告。
- scenarios 是数组。各项包含 route、run_id、measured_ms、before、after、boundaries、failed、violations、ledger_sha256。route 必须完整覆盖 cut、auto_return、online、offline、emergency、late_grant、resume_online、timeout 各一次。run_id 是不重复的非零 UUID。boundaries 是实测边界总数，正整数。before 和 after 各为已通过的注入数，均须等于 boundaries。failed 和 violations 均为零。ledger_sha256 是该次演练明细的原始字节摘要。
- 演练在 72 小时内有效，向未来最多容差 5 秒。scenarios[].measured_ms、flows[].observed_ms、isolation_ms、drills[].completed_ms 均保留原始时间。顶层 observed_ms 只用于发布的 30 秒有效期。切换时不得补写缺项、替换任一演练时间或借用另一台机器的报告。
- 证据文件中不含账号名、用户名、绝对路径、业务内容、原始上游错误或密钥。错误输出只列出固定原因和相关演练号。

## 演练明细

每次演练同时写入 control/drills/<run_id>.matrix.json，按原始字节计算 ledger_sha256。文件须为 root 0600 单链接普通文件，JSON 顶层严格包含 version、run_id、route、measured_ms、host_sha256、release、template_sha256、pg_system_id、points 和 trials。

points 按基准执行顺序记录每个边界，元素为 journal 或 action，两类均须出现。trials 严格覆盖每个从零起算的 ordinal 在 before、after 两侧的一次注入。每个元素须包含 ordinal、boundary、side、injected、resumed、peak_writers、stuck_states、automatic_after_grant、surviving_children、restored_logins 和 restored_accounts。boundary 与 points 中对应位置一致。injected 和 resumed 为布尔真，peak_writers 不超过 1，其余计数均为零。缺项、重复或检测到任何违规均拒绝发布。

## 调用

在管理员终端执行 `/Users/Shared/nexbot-local/ops/core-site doctor`，标准错误逐项列出结果和修复方法，标准输出为单份 JSON。若未通过，先解决对应问题。自检只读，不生成准入证据，不对正在服务的 SQLite 执行 WAL 检查点。

`/Users/Shared/nexbot-local/ops/core-site admission` 只在当前轮次已完成正式备份且处于 preflight 时可用。独立调用不生成新备份，也不替代切换命令。正常切换由控制器在读取证据前自动发起，父进程验证子进程返回的固定字段和交接代次。正常操作不要传内部参数。手动执行通过返回 0，拒绝返回 20。
