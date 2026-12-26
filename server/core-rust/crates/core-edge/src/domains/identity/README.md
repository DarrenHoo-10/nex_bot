# 旧账号入口运维

旧账号只支持配置的公网域名。G 经本机套接字转发时保留原始 Host，N 独立核对 publicOrigin。本机地址、localhost、IP 和 LAN 别名访问旧账号会被拒绝。排查时使用正式域名或在隔离环境配置匹配的测试域名，不要扩大 N 的 Host 白名单。只信任配置中的直连代理，代理须覆盖客户端来源头。

切换前，控制器核对 deleted-workspaces 删除意图，排除隔离与待删除工作区。只将已核实的分区加入 N 白名单。N 的签名密钥与分区密钥使用独立受限文件，不能放在环境或命令行中。

## 冻结目录导入

切换控制器应先建好分区和写权，将关闭的 SQLite 备份与分区 UUID、批准的账号目录键交给 `core_admin::mapping::identity::directory::prepare_directory`。账号键取旧版 JSON 数组 [issuer, subject] 的 SHA-256 小写十六进制值。参数依次为独占且权限受限的新目录、主账号 Frozen、12 份旧区 Frozen、issuer、冻结时间毫秒和 G 短码索引密钥。输入不能带未合并的 WAL。禁止使用运行中数据库。目标分区须与切换清单一致。

- G 导入用 `Prepared::snapshots(g_mappings)`，其中 g_mappings 是完整 G 源表映射，含 identity::TABLES。沿用导入内核的 Plan 和原主库密文校验。对照 Counts 的 expired、missing、sessions、resources。保存同一批次的两个文件与计数直至导入封存，续跑沿用已有文件，不重建。一次失败后不能采用半成品。
- W 导入在原主账号快照的映射列表加入 identity::WORKSPACE，提供 app.users、memberships、user_sessions、client_sessions，均带本区 wid。G 独占身份密文，W 不导入账户令牌摘要。0990 的 APNs 外键和 app.apns_revoke 触发器定义见 0203 末尾的接入说明。
- 旧区只读取在线路由需要的字段，不导入旧区业务表和会话密文。设备现存绑定与 Bot 令牌不轮换。旧版进程内存里的未完成 Linux 配对和连接器 OAuth 不在备份中，切换前应等用户操作结束。已绑定设备不受这项限制。

## 进程组合

G 通过 `network.changes(control)` 构造主工作区的 IdentityChanges 发送端。切勿把其他账号的删除与隔离事件发给 W，公共控制事件应由 G 处理。W 的 WorkspaceAuth 注入同一个工作区的 PgStore。G 与 W 之间分别使用独立签名密钥和受限私有套接字，禁止将 /internal 路由挂到公网。

W 组装 DeviceIdentity 与 RemoteDirectory，后者的 nodes 由设备域实现本地 Node 和 Bootstrap。授权复核和回执人工处理使用 pending_reviews、resolve_review。用 WorkspaceAuth 构造 Publisher 服务，注册 identity.callbacks。用 W 的后台任务上下文、设备 Gateway、连接器 Runtime 以及幂等事件消费者构造 WorkspaceChanges 并包装为 ChangeReceiver。投递确认以 W 提交为准。模型和连接器分别使用 ModelLinks、ConnectorLinks，其他业务回调由相应域实现 ModelEvents、ConnectorEvents。

## 结果不明和恢复

- 不在恢复任务中重发注册、短信、换票、账号绑定、注销等对外请求。异常中断的 sending 由进程恢复或 120 秒超时扫描处理。明确未发送的尝试记为 not_dispatched。unknown 不能解释为失败或未发送。
- 同一对象由用户重新发起时，原交互尝试保留原编号并审计为 closed。注册邮箱和绑定票据使用目录密钥生成摘要。登录挑战耗尽有效期、已取消或已消费时，关联尝试也按 closed 结清。旧令牌刷新使用原回执，不因超时换第二套令牌。
- 注销单独隔离受影响的旧分区，禁止用活跃会话、HTTP 超时或普通登录状态推断删除结果。G 的可信控制层可注入 DeletionVerifier，查询必须独立于注销命令并匹配原分区、操作 UUID 和非空凭据。查询间隔由 Core 从 5 秒起指数退避，最多十次。不提供核对源时只允许受信控制器带证据调用 Gateway::reconcile_deleted 或 reconcile_not_deleted。后者先确认 N 已解除对应隔离，再在 G 结清。两者都不能向公网开放。
- 身份内部事件与 W 回调目录允许幂等投递。失败从 1 秒起指数退避，单项连续十次失败后暂停，保留原键和记录。运维确认对端恢复后，在原分区写权事务用 PgWrite::resume_identity_check(id) 重开一条内部投递或一条注销查询。W 用 PgWrite::resume_callback(kind,digest) 恢复单条发布。用户更新或删除同一个监视也会重置旧代次的失败计数。任何操作都不清除其他分区的限制。
- 上游退出仍按三次、间隔一分钟处理。达到次数后保留本地封禁和远端未确认的审计，清理本地密文。只读查询不会触发补发。
