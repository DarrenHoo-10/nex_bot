# 旧账号入口运维

旧账号只支持配置的公网域名。G 经本机套接字转发时保留原始 Host，N 独立核对 publicOrigin。本机地址、localhost、IP 和 LAN 别名访问旧账号会被拒绝。排查时使用正式域名或在隔离环境配置匹配的测试域名，不要扩大 N 的 Host 白名单。只信任配置中的直连代理，代理须覆盖客户端来源头。

切换前，控制器核对 deleted-workspaces 删除意图，排除隔离与待删除工作区。只将已核实的分区加入 N 白名单。N 的签名密钥与分区密钥使用独立受限文件，不能放在环境或命令行中。

## 冻结目录导入

保护记录按切换批次和分区核对。G 使用 `ProtectionLog::open(dir, cut, edge_wid)`，W 使用 `open_workspace(dir, cut, wid)`。只读核对分别使用 `open_existing_edge(dir, cut, edge_wid)` 和 `open_existing(dir, cut, Some(wid))`，不创建文件或截断尾部。遇到 `Tail::Incomplete` 需保留已读记录，并暂停受影响的恢复操作。

用绑定本分区的 edge 或 runtime 连接池调用 `log.reconcile(&pool, &record).await`。只有同批次同分区已冻结、日志记录完整且数据库确认没有对应封存行，才会返回 `CommitStatus::NotCommitted`。命中封存行返回 `Committed`。旧格式、错分区、数据库不可用等返回 `Unverifiable`，继续保留保护。账号注销和工作区停用均保留封存证据，不提供行删除命令。

切换控制器应先建好分区和写权，将关闭的 SQLite 备份与分区 UUID、批准的账号目录键交给 `core_admin::mapping::identity::directory::prepare_directory`。账号键取旧版 JSON 数组 [issuer, subject] 的 SHA-256 小写十六进制值。参数依次为独占且权限受限的新目录、主账号 Frozen、旧区 Frozen 列表、独立批准的旧区 (UUID, 账号键) 清单、issuer、冻结时间毫秒和 G 短码索引密钥。清单须非空且与备份逐项匹配，禁止重复分区或账号。输入不能带未合并的 WAL。禁止使用运行中数据库。

- G 导入用 `Prepared::snapshots(g_mappings)`，其中 g_mappings 是完整 G 源表映射，含 identity::TABLES。沿用导入内核的 Plan 和原主库密文校验。对照 Counts 的 expired、missing、sessions、resources。保存同一批次的两个文件与计数直至导入封存，续跑沿用已有文件，不重建。一次失败后不能采用半成品。
- W 导入在原主账号快照的映射列表加入 identity::WORKSPACE，提供 app.users、memberships、user_sessions、client_sessions，均带本区 wid。G 独占身份密文，W 不导入账户令牌摘要。0990 的 APNs 外键和 app.apns_revoke 触发器定义见 0203 末尾的接入说明。
- 旧区只读取在线路由需要的字段，不导入旧区业务表和会话密文。设备现存绑定与 Bot 令牌不轮换。旧版进程内存里的未完成 Linux 配对和连接器 OAuth 不在备份中，切换前应等用户操作结束。已绑定设备不受这项限制。

## 进程组合

构造 `Network::new` 时，最后一个参数按 `(HTTP 方法, W 路径模板)` 列出已注册的路由，包括与参数路径同级的静态路径。同一路径接受多个方法时逐项列出。G 按方法选择匹配表，签名仍覆盖原始 URI。

手机号登录默认关闭。需要时在 G 启动前设置 `NEXBOT_ENABLE_PHONE_LOGIN=1`，并配置与用户中心共用的服务认证密钥。仅已启用且上游支持时才在登录方式中列出短信。

G 通过已签名的 `/internal/legacy/accept` 传递新账号引导参数。邮箱注册自动登录时 `options` 为 `{"isNewAccount":true,"suggestedNickname":""}`，选择新建账号时建议名取上游显示名，其他情况省略 `options`。N 接收端需在校验签名和请求摘要后将它作为第三个参数交给 `acceptVerified`，与授权回执在同一事务提交。导入 G 时只取主账号的 `user.nickname.onboarding` 偏好。

G 通过 `network.changes(control)` 构造主工作区的 IdentityChanges 发送端。切勿把其他账号的删除与隔离事件发给 W，公共控制事件应由 G 处理。W 的 WorkspaceAuth 注入同一个工作区的 PgStore。G 与 W 之间分别使用独立签名密钥和受限私有套接字，禁止将 /internal 路由挂到公网。

W 组装 DeviceIdentity 与 RemoteDirectory，主区与旧版多工作区模式一致，禁用本机 Node 配置和对账，已登录请求返回 403。采集器通过当前 DCP 连接请求 Bootstrap，W 对照数据库中的绑定、连接和凭据代次，设备名取自绑定记录。未配置 TokenDance 时直接返回 not_configured，不登记出箱。授权复核和回执人工处理使用 pending_reviews、resolve_review。用 WorkspaceAuth 构造 Publisher 服务，注册 identity.callbacks。用 W 的后台任务上下文、设备 Gateway、连接器 Runtime 以及幂等事件消费者构造 WorkspaceChanges 并包装为 ChangeReceiver。投递确认以 W 提交为准。模型和连接器分别使用 ModelLinks、ConnectorLinks，其他业务回调由相应域实现 ModelEvents、ConnectorEvents。

## 结果不明和恢复

- 不在恢复任务中重发注册、短信、换票、账号绑定、注销等对外请求。异常中断的 sending 由进程恢复或 120 秒超时扫描处理。明确未发送的尝试记为 not_dispatched。unknown 不能解释为失败或未发送。
- 注册回执丢失时提示直接登录。同一邮箱随后成功的密码登录会结清未决注册和自动登录尝试。自动登录失败后的上游撤销单独记录为 register_revoke，结果不明时不补发，原会话过期后结清。
- 同一对象由用户重新发起时，原交互尝试保留原编号并审计为 closed。注册邮箱和绑定票据使用目录密钥生成摘要。登录挑战耗尽有效期、已取消或已消费时，关联尝试也按 closed 结清。旧令牌刷新使用原回执，不因超时换第二套令牌。
- 注销单独隔离受影响的旧分区，禁止用活跃会话、HTTP 超时或普通登录状态推断删除结果。G 的可信控制层可注入 DeletionVerifier，查询必须独立于注销命令并匹配原分区、操作 UUID 和非空凭据。查询间隔由 Core 从 5 秒起指数退避，最多十次。不提供核对源时只允许受信控制器带证据调用 Gateway::reconcile_deleted 或 reconcile_not_deleted。后者先确认 N 已解除对应隔离，再在 G 结清。两者都不能向公网开放。
- 上游退出仍按三次、间隔一分钟处理。达到次数后保留本地封禁和远端未确认的审计，清理本地密文。只读查询不会触发补发。

## 内部服务身份

推送目录、企微登记和采集器所有者查询只在 G 的内部监听器受理。W 沿用 D02 回签密钥和工作区代次，签名覆盖确切的 POST 方法、路径、发送方工作区和请求正文。禁止附带用户会话、Cookie、Authorization 或查询参数。正文摘要取实际发送字节的 SHA-256 小写十六进制值。沿用目录请求的 nonce 结构 `随机串~身份~正文摘要.路径摘要`。

| 签名身份 | 允许的 POST 路径 | 授权范围 |
| --- | --- | --- |
| `push` | `/internal/push/bind`、`/internal/push/check` | 仅签名工作区的推送绑定，正文 target 必须一致 |
| `wecom` | `/internal/wecom/registry` | 目标只取自已核验的工作区，登记写入仍要求该区已参加切换 |
| `collector` | `/internal/collector/owner` | 正文只能包含与签名工作区一致的 target。G 通过 cli_stats_binding 读取当前主区所有者的 subject 和 display，未绑定时返回空值 |

G 校验身份、签名、路径、代次和期限，消费一次性 nonce。随后以 G 自身的数据库分区和写权处理控制表。业务处理前再次按原始字节核对正文。推送 check 只读绑定，不改变归属。任何其他服务身份或路径组合均拒绝。

## 内部投递

G 收到停机信号时停止领取，已发出的通知和撤销请求按原先的超时等待回执。0209 的 dispatch_id 标识单次领取，dispatch_result 只记录受控的结果分类。回执写入使用 register_result，数据库忙时只重试登记。同一回执可重复登记，结果冲突或旧尝试的回执不能覆盖新尝试。若停机发生在领取提交后、实际撤销发出前，归还任务并退还两处重试次数。

账号绑定按上游账号和绑定方式归口。0210 保存绑定票据的带密钥摘要，以便换设备或换票据后仍能结清同一绑定方式的未决操作。没有匹配发起记录的票据需重新开始绑定。外部请求发出后，回执登记和旧区隔离使用独立时限。

组装 W 的 `ConnectorLinks` 时，`events` 提供原有的领域回调，`auth` 使用同分区的 `Arc<WorkspaceAuth>`。授权回调和后台换票在确认本地会话版本后，还需经私有签名接口向 G 核对。明确被撤销时终止授权，G 暂不可用时保留可重试状态。

G 分开投递 W 会话和资料变更、N 旧区命令、控制事件及本地保护记录。W 单独向 G 发布回调目录。连接失败、超时、认证失败、限流、对端繁忙、确认丢失或错配时，保留原队首，每轮只探测该接收方一次。下轮自动重试，恢复后按入队编号依次补投。重启无需人工解锁。W 在授权和流操作复核时仍向 G 核实会话，拒绝已撤销的会话，无法确认时拒绝放行。

只有单条内容无效（invalid）、内容不匹配（mismatch）或过大（too_large）才计次。明确拒绝的条目从 1 秒起指数退避，累计十次暂停，其他条目继续投递。首次启动会重开旧版没有拒绝原因的积压。更新或删除监视会给新版本分配新编号，旧确认不会清除新版本。

本机受信控制器用受限的 edge 或 runtime 登录，通过环境变量 `CORE_RUST_IDENTITY_DATABASE_URL` 指定对应分区的连接。只读状态命令返回暂停总数和各条目的队列编号、类型、拒绝次数与原因。edge 使用 G 自己的 wid，workspace 使用 W 的 wid。

    core-admin identity-status edge <wid>
    core-admin identity-status workspace <wid>

修复单条原因后，控制器通过 `CORE_RUST_IDENTITY_WRITER` 传入当前写权的 JSON 对象，字段为 cut_id、cut_epoch、boot、epoch。仅在本次命令的进程环境中提供这些值。命令核对分区和有效租约，不会申请新租约或切换写者。成功后下一轮自动投递。

    core-admin identity-resume edge <wid> <queue_no>
    core-admin identity-resume workspace <wid> <queue_no>

命令只处理暂停的内部投递。注销回执查询仍由受信控制器在原分区写权事务调用 `PgWrite::resume_identity_check(id)` 恢复。

### G 进程核对注销结果

组合根从已有的私有 `protection` 目录读取可信控制器的独立回执。控制器取得上游的明确结论后，在该目录原子发布 `deletion-{cut}-{target}-{operation}.json`。三个值分别是切换 UUID、受影响分区 UUID、原操作 UUID。文件为单个 JSON 对象，含相同的 `cut`、`target`、`operation`，布尔字段 `deleted` 和非空证据编号 `reference`。文件上限 4096 字节。Unix 下目录和文件仅所有者可访问，属主一致，文件不得有链接。回执不含令牌或个人信息。

未取得确定结论时不写回执。启动时目录不可用会阻止 G 启动。缺回执、标识不匹配、读取失败都会保留隔离，原有退避和人工复核流程继续有效。
