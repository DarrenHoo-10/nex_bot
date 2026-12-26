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
