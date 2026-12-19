# iOS 远程提醒（APNs）

个人版 Core 直接向 Apple 发送可见通知。iPhone 登录、授权并成功注册一次后，即使 App 已被系统回收，也无需维持到 Core 的长连接。服务端未配置时默认关闭。Mac 继续使用本地通知，Android 在线时使用本地通知。

## 项目作者需要完成的配置

1. 在 Apple Developer 为正式 iOS App ID 开启 Push Notifications，更新签名描述文件。创建可用于目标团队、应用和环境的 APNs Auth Key，下载并妥善保管 `.p8`，记录 Key ID 和 Team ID。参见 Apple 的[注册说明](https://developer.apple.com/documentation/usernotifications/registering-your-app-with-apns)和[令牌签名说明](https://developer.apple.com/documentation/UserNotifications/establishing-a-token-based-connection-to-apns)。
2. 将私钥放在 Mac Air 生产 Core 的发布目录之外，仅限 Core 服务账号读取。由 `~/nexbot/run-core.py` 所在的 launchd 服务环境向 Core 进程提供下表中的变量。不要将私钥写入仓库、安装包、启动参数或日志。确认服务可以通过 HTTPS / HTTP/2 访问相应的 APNs 主机。
3. 按仓库发布流程从已推送的 main 提交部署 Core。先在各工作区数据库的隔离副本上演练迁移 102、110 和 111。配置在进程启动时读取，更换密钥后需重启 Core。
4. 用 XcodeGen 重新生成工程，为应用和 `<Bundle ID>.activity` Widget 扩展分别签名，再发布 iOS 客户端。使用手动签名时还需指定扩展的 `APPLE_IOS_ACTIVITY_PROVISIONING_PROFILE`。核对最终签名中的 `aps-environment` 与 Info.plist 的 `NexBotAPNsEnvironment` 一致。Debug 使用 development（sandbox），Release / TestFlight 使用 production。一个 Core 进程只配置一个 topic 和一把签名密钥，若密钥仅适用单个环境，应分别配置测试与生产 Core。
5. 用隔离账号和已签名的真机验证。首次登录后允许通知，打开 Agent 铃铛，长按需要提醒的 Bot 选择「开启回复提醒」。分前台、后台和进程被系统回收三种情况核对通知、点击路由、令牌轮换、撤权、退出及换号。不要用生产会话制造测试审批。

| 环境变量 | 内容 |
| --- | --- |
| `NEXBOT_APNS_KEY_FILE` | APNs Auth Key 的绝对路径 |
| `NEXBOT_APNS_KEY_ID` | Apple 签发的 Key ID |
| `NEXBOT_APNS_TEAM_ID` | 开发者团队 Team ID |
| `NEXBOT_APNS_TOPIC` | 实际签名的 Bundle ID，项目默认 `cn.nexorai.nexbot.ios` |

缺少任一项、文件无法读取或私钥类型不符时，启动仅输出一行停用提示。Core 不广播推送能力，不记录新令牌，不连接 APNs，iOS 使用相同回复白名单和主会话范围发送在线本地提醒。配置齐全仍需要真机验证签名、topic 和环境授权。

## 接口与隔离

`GET /api/state` 在功能启用时为工作区主人登录的客户端返回 `apnsTopic`。iOS 仅在其匹配当前 Bundle ID 且系统已授权通知时调用 `registerForRemoteNotifications()`。每次启动向系统获取令牌，令牌或提醒偏好变化时重新上报。

下列接口使用 JSON 和当前登录的 Bearer 凭据。Core 根据登录会话选择账号数据库，校验工作区主人和客户端会话，读完请求体后再次鉴权。客户端不传账号、工作区或注销目标。成功返回 `{"enabled":true}`，未配置返回 `{"enabled":false}`。

| POST 路径 | 请求体及作用 |
| --- | --- |
| `/api/client/push/register` | `platform` 固定 ios，`token` 为十六进制设备令牌，`environment` 为 sandbox 或 production，`bundleId` 必须匹配 topic，`cliEnabled` 为布尔值，`replyBotIds` 为允许回复提醒的 Bot ID 数组，`activityToken` 是当前实时活动的可选十六进制令牌，`activityBotEnabled` 为可选布尔值（声明客户端支持统一 Bot + Agent 实时活动；旧客户端省略时保持仅随 `cliEnabled` 生效） |
| `/api/client/push/unregister` | 空对象，仅删除本次登录绑定的令牌。iOS 登出前调用，发现系统撤权时也会调用 |

迁移 102 在各工作区创建 `apns_devices`。令牌用工作区密钥加密，按 SHA-256 去重，安装标识取登录时已有的 `client_instance_hash`，旧客户端回退到会话 ID。同安装、同应用和环境下轮换令牌会替换旧值。会话被撤销时触发器删除绑定。多工作区服务在同一应用、环境及令牌换号注册时清理旧绑定，即使安装标识已变化，避免离线退出后继续收到原账号消息。发送前再次校验登录有效性和绑定版本。

## 触发和展示

- Core 在会话列表和增量里下发 `mobileNotify`，并在 APNs 请求卡和[关注阶段](agent-area-attention.md)入口复查。仅提醒独立主会话。原生分支、侧聊、工作台子节点、协作工人、Bot 派活、已被接替的会话片段、隐藏及归档会话保持静默。协作面板和桌面端仍保留原有信息。手机端拿不到明确标记时不提醒 Agent，升级时先更新 Core。
- iOS「我的 → 主会话通知」沿用 Agent 铃铛。审批、提问、密钥卡、等待和错误可响铃，同一会话 30 秒内的后续事件改为静默。Core 的首份快照不补发通知，代审中的卡不提醒。同一会话有待处理卡时跳过通用等待提醒。普通完成沿用 20 秒已读宽限期，有实时活动时优先更新它，否则静默进入通知中心。Bot 普通回复同样静默，按 Bot 合并。
- 新审批随系统通知授权生效，始终保持重要提醒和 30 秒同会话冷却，不受回复白名单或实时活动抑制。响铃冷却按设备和会话独立计算。Bot 的失败、受阻和提问汇报在 `/api/state` 标记 `notification_urgent: true`，本地通知与 APNs 使用相同的重要性。原生个人版原先没有逐 Bot 回复开关。iPhone 按工作区在本机保存回复白名单，默认空。仅选中的 Bot 已入库、未读、非空的最终回答或任务报告（含 `system/error` 类型的失败或受阻 `job-report` / `routine-report`）会推送；普通聊天 `answer` 不上岛，仍走静默通知；普通完成汇报已展示在实时活动卡片中时跳过重复静默推送，否则静默兜底。流式增量和系统内部消息不触发。
- 普通通知附带标题和一段最多 140 个 Unicode 码点的摘要。Core 从本轮最终答复优先摘取结论，提问取问题，报错取简短原因，审批使用工具名和安全说明。Bot 只摘取未读的最终回复和报告。在移除代码块、链接目标和格式标记前后都检查保险库和常见凭据，最后截断。请求卡与关注阶段使用 `mobileTitle`，Bot 使用 `notification_title`，缺失时用固定标题，不回退到原始名称。摘要不可用时回退到状态文字。密钥卡仅发固定提示。通知可能显示在锁屏，敏感场景请在系统设置中限制预览。
- 自定义字段使用 `cliSessionKey` 或 `botID` 和 `kind`，另带 `pushSession` 校验点击时的登录会话。前台抑制本地及远程横幅和声音。后台注册成功后由 APNs 展示。冷启动时暂存点击目标，恢复相同登录后进入会话或 Bot。
- 进程共享按环境区分的 HTTP/2 连接和约 50 分钟更新一次的 ES256 JWT。按事件 ID 去重，`apns-collapse-id` 使用会话或事件的 SHA-256。410、BadDeviceToken、Unregistered 删除对应绑定。其他失败仅记 `last_error` 并暂停该设备后续发送 60 秒，5xx 暂停 15 分钟。旧响应不会清理新注册。参见 [Apple 返回码说明](https://developer.apple.com/documentation/usernotifications/handling-notification-responses-from-apns)。

## 灵动岛与锁屏

参考 [Persona 的聚合展示](https://github.com/nwverse/persona/blob/main/docs/apple/live-activity.md)，「我的 → 实时活动」独立于「主会话通知」开关，互不误开；关闭主会话通知后，Bot 的后台任务、主动汇报和待确认审批仍可单独使用实时活动。App 在前台存在运行中或待处理项（Agent 主会话、Bot 后台任务或待确认审批）时创建一张卡；普通聊天对话和纯未读普通汇报不会触发启动，不新增远程 push-to-start。

Widget 扩展统一为 NexBot 品牌，仅打包原版蓝色毛毡形象（`blue.webp` 与 `blue-eyes.webp`，按 `PlushTabIcon` 的 bot 眼部坐标与倾角并按 `@3x` 目标尺寸缩略解码），所有状态（包括单纯 Agent 工作）均以蓝色毛毡作为固定左侧主角，用克制的静态神态区分工作中（专注目光下移）、等确认（微歪头睁眼）、收到结果（开心弯眼）、异常（困惑）与过期休眠（闭眼）。紧凑灵动岛左侧固定蓝毛毡，右侧展示优先级最高的状态与计数（待处理优先，超窄或共享最小态按原生约束降级为高优计数/环标或回退蓝毛毡）；展开与锁屏显示非零计数及优先级最高的两条 Bot / Agent 混排行：仅在确定的纯报错计数时显示红色「出错 N」，混合待处理使用中性琥珀「待处理 N」（无障碍朗读标明含异常），`done` 阶段以蓝色圆点与「未读 N」表示本轮已结束待查而非宣称成功。展开态右上计数通过 `ViewThatFits` 在大数字下自动紧缩或保留高优两类；锁屏在双两行且溢出时将 `+N` 收至顶栏右侧，控制总高度留在系统约 160pt 展示上限内。标题和摘要标记为隐私内容。

同一张实时活动同时聚合 Agent 主会话与 Core 生成的脱敏 Bot 条目（`/api/state` 可选字段 `activityItems` 与服务端 `LiveActivities` 共用同一份投影）：覆盖 Bot 待确认审批、进行中或受阻的后台任务、以及未读且近期内的 `job-report` / `routine-report`；同一后台任务与其审批或汇报去重计数，已读或过期历史内容不上岛，普通聊天 `answer` 不上岛。按行点击准确跳转对应 Bot 或 Agent 主会话（URL 区分 `kind=bot&botId=` 与 `kind=cli&key=`，兼容旧版 `key=`），冷启动时暂存并核对登录会话 SHA-256 摘要防串号。

迁移 110 新增实时活动令牌密文及散列，迁移 111 新增 `activity_bot_enabled` 字段以区分新旧客户端（旧客户端不接收 Bot 条目，且活动令牌仍受 `cli_enabled` 约束），和普通设备令牌的失效处理相互独立。后台通过 [ActivityKit APNs](https://developer.apple.com/documentation/activitykit/starting-and-updating-live-activities-with-activitykit-push-notifications) 按设备偏好分别投影并更新已有卡片（关闭 `cli_enabled` 时只发送 Bot 条目），发送汇总数量和最多两条会话的安全摘要并限制在 APNs 4KB 上限内，合并 1.5 秒内变化。无进行中或待处理项时，如有未读完成汇报先保留约 180 秒便于查看再收起，清空或进入 20 秒已读宽限期时先以「暂无活跃任务」平和过渡约 60 秒后结束；30 分钟未更新时毛毡角色闭眼休眠并仅显示「等待同步…」，隐藏过时计数与任务行。同一活动的更新串行发送，结束前复查当前内容和宽限期。未能列出的普通完成汇报或活动更新失败时，按原消息或会话轮次复核未读状态，仅在原设备、原登录仍有效且订阅允许时静默回退到通知中心。无 APNs 配置时只能在客户端仍有执行时间且连接可用时刷新。

发布前在隔离工作区用已签名的真机核对以下情形。

1. 主会话开启任务，同时派发两个协作工人，确认数量为一。分别触发工人审批、分支提问、侧聊报错，核对没有系统通知和灵动岛增量。
2. 仅保留「实时活动」开启并关闭「主会话通知」，发起 Bot 后台任务、待确认审批、普通聊天和定时汇报：核对普通聊天不上岛，后台任务与审批合并去重、读后即消，点击 Bot 行含冷启动准确进入对应 Bot 对话。
3. 前台发起长任务后锁屏，等待完成、审批或错误。检查灵动岛、锁屏、同一会话连续提醒、完成汇报展示一段时间后自动收起和点击跳转。未打开客户端时从另一台设备开始的任务仅使用普通 APNs。
4. 关闭实时活动但保留主会话通知，核对完成提醒静默。分别测试关闭铃铛、撤销权限、过期令牌、换号和冷启动点击。旧活动不能跳入新账号。
5. 对同一个 Bot 分别关闭和开启回复提醒。确认每段流式输出只在完成后产生一条允许的提醒，已展示在实时活动的普通完成汇报不重复发静默推送，审批仍能收到。

## Android 本地提醒

Android 使用同一份 Core 主会话标记。「设备 → 主会话通知」控制 Agent 提醒，Bot 的新回复和审批独立处理。原生层保留系统规定的单色状态栏小图标（`ic_notification`）并按 Agent / Bot 区分主题色，大图标（`setLargeIcon`）合成内置毛毡角色（Agent 用绿毛毡，Bot 用蓝毛毡），文案直接以任务名或 Bot 名作标题、结论或精炼请求作正文，去掉冗余套话与长串中点。原生层负责发送和去重，正在查看的会话不弹通知。Bot 回复和普通完成静默，审批、问题和异常每会话 30 秒内最多响一次。展开通知可阅读摘要。点击后核对登录会话，等待内嵌页面就绪再跳转。首次连接或重连时只同步已有状态。

提醒依赖前台连接和退到后台后默认约 60 秒的连接保留期。系统可能提前暂停进程。未接入 FCM 或厂商推送，连接断开、进程退出后无法收取新提醒。

## 已知限制

这是尽力送达的可见通知，网络状况、系统通知设置、专注模式和签名都会影响展示。Core 不持久化待发队列，不补发退避期间的消息。消息在 APNs 的有效期设为一小时。登出无法撤回已提交给 Apple 的消息，离线时也无法保证 Core 立即收到注销请求。登录过期、撤权或身份校验不可用时停止投递。重新授权或更换设备后需要再次打开 App 并联网完成注册。
