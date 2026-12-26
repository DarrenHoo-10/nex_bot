# 共享应用交接与断点

一份应用凭据对应一个拨号者。切换控制器在旧进程关闭自动重连、停止外发并确认断开后才签发 Ownership。G 每次拨号先取当前写入租期和应用占位，再向飞书查询在线数。查询成功且在线数字段缺省时按零处理。查询失败、超时、字段格式无效或在线数非零时都不拨号。连接关闭后才释放占位。W 和仍在 N 的 12 个账号只使用 G 的签名收发接口。

| 场景 | 连接归属与操作 | 消息边界 | 可重复测试 |
|---|---|---|---|
| 切换 | N 先停，交接窗口无人，G 独占 | 冻结的入站键去重。缺失绑定版本的待转请求保留键并计数，禁止猜测接收人 | switch_single_owner_reports_missing_versions |
| 切回 | 控制器撤销 G 的授权，等待当前 generation 关闭和飞书在线数归零。核对未结发送、导回收据和路由断点后才由 N 重连 | 没有导回去重键或收据时禁止直接恢复旧快照，否则可能重复。未确认的发送保持待核对 | rollback_requires_closed_generation_and_keeps_boundary |
| W 崩溃 | G 保持连接，N 的账号继续收发 | 入站先持久化，按固定目标和相同摘要退避重交，十次后再按 20 和 40 分钟间隔各探测一次，随后暂停。收到恢复凭据或重启才继续。W 在业务提交时一起写收据，确认丢失可重取 | workspace_crash_pinned_replay_leaves_gateway_connected |
| G 崩溃 | W 和 N 都不接管。G 新写入租期接管，核实在线数为零后才重连 | 已提交的入站按键去重，旧租期外发转为 unknown，只查收据。旧连接不能清除新连接的占位 | gateway_crash_new_epoch_fences_old_socket_and_deduplicates |

交接和 G 宕机的空窗内，飞书若未补发尚未持久化的事件，仍可能丢消息。记录 last_key、first_key、latest_key、断开时间、重连时间及 catchup，核实前保留 unconfirmed。主账号管理视图的 legacyUnprocessed 和 handoff.missingBindingVersion 分别给出未处理总数与缺版本数量。legacySkipCounts 与 handoff.skipCounts 分列无版本绑定请求、普通缺版本消息、载荷无效和目标无法证明四类。切换器、N 端停机与回灌由集成侧执行。表中测试使用临时 PostgreSQL 和模拟事件，不连接真实应用。
