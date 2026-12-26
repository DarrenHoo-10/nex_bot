# 本机控制合同 v1

控制面程序在独立运维身份下工作。应用不能写 handoff.db、修改钩子、分配代次或在命令行传凭据。所有探针都对实际状态取证，不能从上次指令推测结果。

## 安装边界

随组 9 交付的 core-site 是受信本机分发器。以下站点钩子由拥有相应操作和数据的模块或部署方提供。当前共享基线不能直接在现场启用。任何缺项都必须明确暴露，禁止以恒真程序替代。

| 钩子 | 责任与必须具备的证据 |
|---|---|
| inspect | 独立读取服务监管、当前代理、进程身份和两项写权，报 N 的未结任务及外发数。故障也能返回 unknown。不能启动或修改服务。 |
| evidence | 运维与各组的四项门槛、内容和密文复核、角色授权、恢复点和演练编号。activate 阶段只读预检，PG 写权事务由 core-admin 执行。 |
| import | 组 1 主区及公共域的全量导入与复核。复用导入内核和已有报告。不得再次实现表转换、内容核对或跳过密文检查。 |
| node-fence | 主区和公共区分别排空，入口只排队公共请求，旧业务排除主区联动，保留其他账号。cancel 须证明 PG 从未交出写权，旧端重新独占。 |
| traffic | 受控更新实际反代的 upstream、重查流量，先恢复公共入口，再允许 W 接收业务。W 未就绪仍要能处理 N。 |
| offline | 本机封锁、进程树及 socket 退出、自动重启禁用、受限文件与已过租期证据。不得依赖 G/W、NexAgent、在线 PG 的应答。 |
| node-return | 从新候选目录启动 NODE_SAFE，应用保护与去重，按原协议换 bootId 并推进隐私代次。核对共享通道、原账号与其他账号探针，最后按已证实范围解封。 |
| return-<域名> | 对应映射域的 prepare_return。域名与 core-admin/src/mapping/mod.rs 一致。读取最终账本，不能补发操作。也可先写受保护的回退证据文件。 |

组 0 需接入进程许可、启动配置、健康与资源上限。组 2 需提供完整旧端的分阶段排空与 NODE_SAFE 运行接口，不能用当前默认会自动恢复所有计划的旧版替代。组 6 等需提供通道切断、接收和未决证明。尚未发布这些接口时，只有隔离演练可运行。

## 请求和答复

控制器先验证 site.json 全部字段的固定指纹和 core-site 的 SHA-256。分发器以绝对目录查找预装钩子，验证所有者、模式和摘要。三个 argv 分别为操作名、步骤名、域名，其他信息只通过标准输入传递。程序仅允许访问本机私有文件和系统控制接口。标准输出为一份大小不超过 16 MiB 的 UTF-8 JSON。非零退出、超时、解析错误一律视为未证实。不可把子进程原始输出记入诊断日志。

输入字段为 version、scope、command、state、domain、epoch、root。version 固定为 1，scope 固定为 first-cut。state 结构见 switch/plan.rs 的 State。域名为空时 JSON 为 null，argv 用 none。回退阶段 state.cut_epoch 仍是原 Rust 代次，epoch 为新代次。每个动作使用 (cut_id, epoch, step) 作稳定键。每项工作开始前再次检查 handoff.db 的最后一条记录仍授权当前代次和步骤。旧进程迟到时不许直接执行。

| command | 输出 |
|---|---|
| probe | 已完成返回 {"result":"applied","proof":...}，proof 必须是刚观测的 Evidence。确定从未开始才返回 {"result":"absent","cut_id":"...","epoch":1,"step":"..."}。未决或缺失可信记录返回 {"result":"unknown"}。 |
| perform | 对已证实未开始的动作执行一次，持久化收据后返回 true。控制器一定再次 probe，单个布尔结果不能开写。 |
| status | 返回 switch/host.rs 的 Health，含当前实际进程、写权、流量、其他账号健康数量和观测时间。禁止调用业务写 API。 |
| prepare_return | 返回 switch/returning.rs 的 ReturnProof。也可预先在 control/<cut_id>/receipts/<域名>.json 写同一数据，权限 0600。只接受相同 cut_id、cut_epoch、wid 和 rollback_id。 |

## 四项硬门槛

Evidence 绑定当前操作、版本、代次和观测时间，字段名以 switch/evidence.rs 为准。全局事实、域名、步骤名使用 snake_case，阶段使用 SCREAMING_SNAKE_CASE。现场必须保存原始证据，程序另将结构化结果存于本次交接的 evidence 目录。

- 备份清单与恢复。preflight、verify、ready、activate 要提交 audit，给出匹配本轮的 backup_hash 和 pg_hash、与清单完全相等的恢复文件数、零错误，并逐项满足 GATES。五条主链路（`login_refresh`、`history`、`message_ack`、`device_admission`、`worker_ack`）除布尔 Fact 外，还必须在 `audit.flows` 逐条提交结构化 `FlowSample`（`flow`、24 小时内的 `observed_ms`、`passed > 0`、`failed == 0`）。资源键、类别和预检一致，隔离样本绑定 config_digest 和最近一小时内的 isolation_ms。
- 每个资源提交一个 ResourceSample。class 依次为 1 定时、2 共享通道、3 私有通道、4 派活、5 设备、6 其他外发。key 是稳定别名的摘要。按 class 和 key 唯一。接管前 Node 独占，两端封锁后均为零。starting、派发未决、未核实的设备执行、活动工人均阻断。不能因为超时或进程离线就认定已停。
- 隔离样本逐项覆盖配置中的 12 个不同 wid。错身份拒读和拒写均须实测，越权成功数为零。W 停机期间登录、写入和事件接收均须有正样本，另需 W 挂死与公共入口恢复结论。
- audit.drills 提供最近 24 小时内各一次在线和离线切回演练，按 switch/evidence.rs 的 Drill 提交。演练使用独立 PG 实例和独立配置路径，演练完成后通过 `export-drill` 导出 `DrillReport`（含发行版本 `release`、控制程序摘要 `supervisor_sha256`、主区/公共区与 12 个旧账号清单、完成时间、退出码、暂停域以及可重算验证的 `handoff.db` 完整哈希链）到受限的 `control/drills/<id>.json`，`report_hash` 取文件 SHA-256。生产核对不要求演练 PG `system_identifier` 或配置文件路径与生产一致，但严禁混用错版本、错控制程序、错账号清单、过期或断链报告。不得拿业务标识或当前 cut_id 充当演练号。核心功能受限禁止激活。

## 导入结果

主区从 control/<cut_id>/primary/ 按 core.db、runtime.db 顺序取冻结文件。archive_primary 在公共停写之前复核早期快照、归档业务 PG 为 `primary_pg`。公共域封锁后只从 public/ 取 core.db。公共窗口结束并启用 W 后、observe 完成前，控制器在 `archive_sealed` 补做包含主区和公共区的完整 `sealed` PG 归档（不占用公共停写窗）。控制器按顺序拼接文件摘要的原始字节，重算 SHA-256 并与 source_hash 核对。原件禁止以普通复制替代 SQLite 在线备份。import_primary 和 import_public 的 Evidence.report 需要以下字段。

| 字段 | 含义 |
|---|---|
| cut_id、cut_epoch、wid | 当前交接号、原切换代次、目标。业务用 state.wid，公共用 state.edge。 |
| snapshot | 对应 manifest.json 的 SHA-256，小写十六进制。 |
| source_hash | 组 1 导入器在 control.import_batch.snapshot 实际保存的 32 字节标识的十六进制。与外层文件清单是两种标识。 |
| batch、tables、verified_tables、sealed | 从导入报告取得。非空批、表数大于零、逐表核对数相等、封存为真。 |
| mismatches、ciphertext、objects、projections、chains | 核对差异数须为零，后四项须有完整核对证据。禁止从导入命令退出码推断这些结论。 |

控制器在真实接写前再对两条 authority 按公共优先取排他锁，核对两个 sealed 批次的作用域、代次、批号、来源标识并同一事务提交。全局本机许可仍为必要条件，服务不得只看 PG 阶段开写。

## 旧端恢复约束

原端恢复候选为 control/<cut_id>/<rollback_id>/。只含主区两库及 return.json，绝不覆盖 N 目录。身份保护文件使用组 2 的 identity-<cut_id>.log 帧，先验证长度、内容校验值、事件号和版本，再按 event_id 去重写 cut_denied。session 同时失效主库对应凭据。N 启动或恢复目录时也必须先查该拒绝集。其他变更须从公开域的已核实回执补齐。身份未明即暂停对应授权，绝不从旧快照还原已撤销的令牌或解绑关系。

定时任务的回退证明还要携带冻结时的写权代次 `authority_epoch`、冻结时间 `frozen_at`（Unix 毫秒）和待跳过的 `skipped` 清单。每个清单项依次是执行记录 ID、计划 ID 和预定时间。控制器会在同一个 PostgreSQL 实例上锁定本次切换的写权行，独立核对代次、冻结状态及租约。首次回退或后续恢复时缺少这份证据，调度保持暂停。

完整性不明的域写入 paused。routines 直接调用本仓库该域的 prepare_return。账本缺失时停计划，并取消待补跑项。其他域通过 ReturnProvider 获取按域分类的原稳定键、请求摘要、终态和可核实的回执引用。identity、public_assets、shared_feishu 使用公共 wid，其余用业务 wid。发送中按 unknown 处理。设备必须使用同一同步轮、原 assignment、round、设备和 opId，未证实的迟到动作不得创建新键。

NODE_SAFE 在开放前必须核实 return.json 及候选副本摘要，并用 policy 字段回传 return.json 文件摘要及准确的 paused 集合。所有恢复路径先应用 cut_denied、cut_effect 和 paused，包括设备回流、构造器、自动重连、定时器与启动恢复。已完成且摘要一致的同键请求只回旧收据。其他已有键全部禁止执行。新键只接受由可信端证明属于新 boot 且严格晚于 fresh_keys_after 的请求，不能使用客户端自报时间。对应判定见 returning::decide。未接入这些约束时禁止确认 start_safe 或 resume_node。

## 结果不明的单项核对

旧区恢复时，prepare_return 校验 cut_id、cut_epoch、rollback_id、分区和域，候选库 cut_scope 另绑定当前 boot。只在手持当前写权、退出或恢复已核实的前提下使用这份账本。清单缺失仍按域停用。已知原操作键的冲突只冻结该键，未涉及的键照常处理。若冲突涉及定时游标，继续使用定时域的保守核对规则。

对一个未决操作，可信的回执提供方应给出原操作键、请求摘要及以下一种经过核实的结果。receipt 使用真实非空标识符，最多 512 字节，禁止控制字符、正文、密钥、令牌或账号。可附 resource_ref（最小影响对象的稳定摘要）。用 decide_for 区分只读查询和写入，有未决资源时未指定资源的写入保守拒绝。逐项核对只登记有可信证据的现有键，涉及本地业务写入须先在原端用 settle 同事务完成。按域解除走独立的 `resume_domain` 步骤（交由 `node-return` 钩子处理，完成后直接进入 `Complete`，不再重跑 `preserve`），需提供新的完整清单和更新后策略摘要的 `resume_domain` 回执，钩子按 `(cut_id, epoch, step, state.policy)` 区分不同轮解封。

route_legacy 在确认 G、W、子树停机和租约到期后、恢复主区前运行。traffic 钩子须把旧区送往受保护的旧区入口，未恢复的主区统一 503，验证 legacy_responsive 和 primary_unavailable。旧区必须先加载本代 legacy-<rollback_id>.db 的 cut_denied 与未决对象。此时不得用普通 Node 直通公共路由。原生 legacy-only 只识别 G 的签名请求，入口认证与主区 503 必须由已验证的站点接管适配器提供。未接入时保持 HOLD。

两份保护文件分别为 identity-<cut_id>.log、workspace-<cut_id>-<wid>.log。激活前建好，服务重启只允许打开已有文件。切回逐帧核实并提交有效前缀，尾帧不完整仅暂停所涉域，损坏或缺失保持 HOLD。可访问冻结的 PG 时按 sealed 与操作记录核对；无法访问时 cut_protection 标 pending，仅屏蔽对象，不据此删除数据。

| outcome | 所需证据 | 旧键的处理 |
| --- | --- | --- |
| sending、unknown | 暂时无法确定，包括对方离线或查询超时 | 保持隔离，拒绝发出请求。已有终态不降级 |
| completed | 匹配的对方完成回执 | 只返回既有收据。无可核实收据时仍禁止执行 |
| not_executed | 对方在线且已明确确认此项未执行 | 结清未执行，禁止重用旧键 |
| closed_unknown | 经认证的用户主动取消、移除或重新发起的审计引用 | 释放原操作占用，保留结果不明，禁止重用旧键 |
| cancelled、revoked | 已确认的取消或撤销记录 | 保留终态，不能再次执行 |

回退准备中可以重复读取同一域的完整清单。接管后，可信旧端消费者用 returning::settle 提交只含一个操作的 ReturnProof，并传入仅写本地业务状态的事务回调。结清、cut_effect_audit 和业务写入在同一个 SQLite 事务提交。返回 false 表示已处理，不得再做业务动作。核对失败保持原状，禁止因网络错误、重启、换设备或等待超时而生成新操作。用户明确重新发起时，用新稳定键和本轮 Core 实际创建时间，不能用客户端时钟。不得在事务回调中调用外部系统。

这套接口只处理受信证据，不会自行轮询或联网。候选副本生成和 NODE_SAFE 启动核验之间不得修改候选文件。只有具备相同结清约束的旧端才能确认已接管。
