# iOS 远程提醒（APNs）

个人版 Core 直接向 Apple 发送可见通知。iPhone 登录、授权并成功注册一次后，即使 App 已被系统回收，也无需维持到 Core 的长连接。服务端未配置时默认关闭。Mac 继续使用本地通知，Android 在线时使用本地通知。

## 项目作者需要完成的配置

1. 在 Apple Developer 为正式 iOS App ID 开启 Push Notifications，更新签名描述文件。创建可用于目标团队、应用和环境的 APNs Auth Key，下载并妥善保管 `.p8`，记录 Key ID 和 Team ID。参见 Apple 的[注册说明](https://developer.apple.com/documentation/usernotifications/registering-your-app-with-apns)和[令牌签名说明](https://developer.apple.com/documentation/UserNotifications/establishing-a-token-based-connection-to-apns)。
2. 将私钥放在 Mac Air 生产 Core 的发布目录之外，仅限 Core 服务账号读取。由 `~/nexbot/run-core.py` 所在的 launchd 服务环境向 Core 进程提供下表中的变量。不要将私钥写入仓库、安装包、启动参数或日志。确认服务可以通过 HTTPS / HTTP/2 访问相应的 APNs 主机。
3. 按仓库发布流程从已推送的 `release/*` 分支部署 Core。先在各工作区数据库的隔离副本上演练迁移 102、112、113、118 和 123。配置在进程启动时读取，更换密钥后需重启 Core。
4. 用 XcodeGen 重新生成工程，为应用和 `<Bundle ID>.activity`、`<Bundle ID>.notification`、`<Bundle ID>.notification-content` 三个扩展分别签名，再发布 iOS 客户端。使用手动签名时还需指定三个扩展各自的描述文件（变量见 `apps/apple/Config/Release.local.env.example`）；主应用的 App ID 要开启 Communication Notifications，并重新生成描述文件。核对最终签名中的 `aps-environment` 与 Info.plist 的 `NexBotAPNsEnvironment` 一致。Debug 使用 development（sandbox），Release / TestFlight 使用 production。一个 Core 进程只配置一个 topic 和一把签名密钥，若密钥仅适用单个环境，应分别配置测试与生产 Core。
5. 用隔离账号和已签名的真机验证。首次登录后允许系统通知，核对「我的 → 消息通知」默认已开启且覆盖全部 Bot 与 Agent 主会话；验证 Agent 主会话完成、Bot 后台任务/定时汇报完成时锁屏实时活动更新并同时展示一条独立静音可见通知；验证长按单个 Bot 静音/恢复、关闭总开关（审批/完成/本地兜底全停且实时活动独立）、权限被拒提示、旧自定义白名单一键切全部、点击路由、令牌轮换、退出及换号。不要用生产会话制造测试审批。

| 环境变量 | 内容 |
| --- | --- |
| `NEXBOT_APNS_KEY_FILE` | APNs Auth Key 的绝对路径 |
| `NEXBOT_APNS_KEY_ID` | Apple 签发的 Key ID |
| `NEXBOT_APNS_TEAM_ID` | 开发者团队 Team ID |
| `NEXBOT_APNS_TOPIC` | 实际签名的 Bundle ID，项目默认 `cn.nexorai.nexbot.ios` |

缺少任一项、文件无法读取或私钥类型不符时，启动仅输出一行停用提示。Core 不广播推送能力，不记录新令牌，不连接 APNs，iOS 使用相同的每工作区偏好和按 Bot 静音配置发送在线本地提醒。配置齐全仍需要真机验证签名、topic 和环境授权。

## 接口与隔离

`GET /api/state` 在功能启用时为工作区主人登录的客户端返回 `apnsTopic`。iOS 仅在其匹配当前 Bundle ID 且系统已授权通知时调用 `registerForRemoteNotifications()`。每次启动向系统获取令牌，令牌、提醒偏好或连接恢复变化时重新上报。

下列接口使用 JSON 和当前登录的 Bearer 凭据。Core 根据登录会话选择账号数据库，校验工作区主人和客户端会话，读完请求体后再次鉴权。客户端不传账号、工作区或注销目标。成功返回 `{"enabled":true}`，未配置返回 `{"enabled":false}`。

| POST 路径 | 请求体及作用 |
| --- | --- |
| `/api/client/push/register` | `platform` 固定 ios，`token` 为十六进制设备令牌，`environment` 为 sandbox 或 production，`bundleId` 必须匹配 topic，`cliEnabled` 为布尔值，`replyBotIds` 为允许回复提醒的 Bot ID 数组（旧客户端或旧自定义范围使用，新客户端全开模式同时附带当前未静音列表以兼容旧版 Core），`notificationsEnabled` 为可选总开关布尔值（省略按旧客户端兼容为 `true`；为 `false` 时关闭全部普通推送含审批），`replyMode` 为可选 `"all"` 或 `"selected"`（省略按旧客户端兼容为 `"selected"`；`"all"` 模式下服务端默认覆盖全部及后续新建 Bot），`mutedBotIds` 为 `"all"` 模式下的单 Bot 回复静音列表，可选 `appearance` 只接受 `system`、`light`、`dark`，省略时保存为 `system`，其他值返回 400。`activityToken` 是当前实时活动的可选十六进制令牌，`activityBotEnabled` / `activityCliEnabled` 为可选布尔值（控制实时活动的 Bot 与 Agent 主会话投影；旧客户端省略 `activityCliEnabled` 时回退到 `cliEnabled`） |
| `/api/client/push/unregister` | 空对象，仅删除本次登录绑定的令牌。iOS 登出前调用，发现系统撤权时也会调用 |

迁移 102 在各工作区创建 `apns_devices`。迁移 118 新增 `alerts_enabled`（默认 `1`）、`reply_all_bots`（默认 `0`）、`muted_bot_ids`（默认 `'[]'`）和 `activity_cli_enabled`（迁移时回填为既有 `cli_enabled`），确保升级后旧设备与旧注册行不会被自动扩大通知范围。令牌用工作区密钥加密，按 SHA-256 去重，安装标识取登录时已有的 `client_instance_hash`，旧客户端回退到会话 ID。同安装、同应用和环境下轮换令牌会替换旧值。会话被撤销时触发器删除绑定。多工作区服务在同一应用、环境及令牌换号注册时清理旧绑定，即使安装标识已变化，避免离线退出后继续收到原账号消息。发送前再次校验登录有效性和绑定版本。

## 触发和展示

- Core 在会话列表和增量里下发 `mobileNotify`，并在 APNs 请求卡和[关注阶段](agent-area-attention.md)入口复查。仅提醒独立主会话。原生分支、侧聊、工作台子节点、协作工人、Bot 派活、已被接替的会话片段、隐藏及归档会话保持静默。协作面板和桌面端仍保留原有信息。手机端拿不到明确标记时不提醒 Agent，升级时先更新 Core。
- 协作由主会话统一通知。派单后和中途汇总时仍有工作，主会话保持 `working`。协作收尾后只通知主会话最后一轮答复。主会话直接提问或发生未由 supervisor 接手的错误时立即提醒。工人汇报、向主会话提问和代审均静默。工人交给用户处理的审批、提问和密钥卡按卡片 ID 去重，使用主会话标题、以「工人 api：」等开头的安全摘要，点击进入主会话。
- iOS「我的」与「设置 → 通用」共享同一个「消息通知」总开关（说明覆盖 Bot 与 Agent 主会话，结束后通知），按工作区 `coreId` 持久化保存，换号不串号、重启不重置。首次安装以及从未显式配置过的升级用户，在允许系统通知后默认全开（`replyMode: "all"`，含今后新建的 Bot）；不改变 macOS、普通浏览器或 Windows 桌面端默认。升级时尊重旧版明确关闭（`nexbot.cliNotify = "0"`）与已有 Bot 白名单，不擅自扩大范围，并在同一设置处提供「切换到全部通知」一键切换。系统通知权限被拒时如实提示并提供前往系统设置入口，不误报已开启。总开关关闭时关闭全部普通消息提醒（含审批、完成通知与在线本地兜底），但不联动改变「实时活动」。
- iOS 联系人列表保留长按单个 Bot 的「静音回复提醒 / 恢复回复提醒」能力（`all` 模式下写入 `mutedBotIds`，旧自定义白名单模式下维护 `replyBotIds`）。审批、提问、密钥卡、等待和错误保持及时提醒（`interruption-level: "active"` + `sound: "default"`），同一设备和会话 30 秒内的后续紧急事件仍为 `active`，只去掉声音。Core 的首份快照不补发通知，代审中的卡不提醒。同一会话有待处理卡时跳过通用等待提醒。
- Agent 主会话最终答复（沿用 20 秒已读宽限期）与 Bot 后台任务/定时汇报完成（`job-report` / `routine-report` 正常结束）在更新锁屏实时活动的同时，各自额外发送一条独立、可在锁屏展示的标准系统通知：iOS 远程 APNs 与本地兜底统一使用 `interruption-level: "active"` 且不带 `sound`（可见但不响铃，也不消耗紧急提醒的 30 秒响铃冷却），不再因实时活动存在而吞掉完成通知，也不再经由实时活动失败回退重复发送。同一事件仅发送一次（按事件 ID 去重）。Bot 报告通知按事件独立折叠，避免被后续普通聊天覆盖；Bot 普通聊天（`answer:*`）使用 `active` 且无声，按 Bot 合并，不上岛。知识提醒（`knowledge-reminder:*`）保持 `passive`。流式增量和系统内部消息不触发。
- Bot 的失败、受阻和提问汇报在 `/api/state` 标记 `notification_urgent: true`，后台/定时汇报标记 `notification_report: true` 与 `notification_report_title`，本地通知与 APNs 使用相同的安全投影和提醒级别。
- 普通通知附带简洁可认的标题和一段最多 140 个 Unicode 码点的脱敏结论摘要。Agent 主会话标题优先取未删除的工作台标题，其次对会话首条消息执行 `summarizeUserMessage`、去除冗长寒暄前缀并在句末或 28 字内截断；Bot 汇报标题复用 `Bot 名 · 任务标题` 投影，普通聊天与审批使用 `notification_title`，缺失或涉密时回退固定标题，不回退到原始名称。摘要优先从本轮完整答复（而非仅取 400 字尾截断的账本摘录）提取最终结论；仅有尾截断账本时先裁去开头残缺半句或半截代码围栏；跳过空洞的「已完成」首行，不可用时回退中性文字「查看最新回复」，不把未读一律标为成功。在移除代码块、链接目标和格式标记前后都检查保险库和常见凭据，最后截断。密钥卡仅发固定提示。通知可能显示在锁屏，敏感场景请在系统设置中限制预览。
- 自定义字段使用 `cliSessionKey` 或 `botID` 和 `kind`，另带 `pushSession` 校验点击时的登录会话。正在查看对应会话或 Bot 时抑制本地及远程回复提醒。后台注册成功后由 APNs 展示，本地兜底按序列号与事件 ID 去重且在 APNs 注册成功时跳过，避免远端/本地重复。冷启动时暂存点击目标，恢复相同登录后进入会话或 Bot。
- 进程共享按环境区分的 HTTP/2 连接和约 50 分钟更新一次的 ES256 JWT。按事件 ID 去重，`apns-collapse-id` 对 Agent 会话与 Bot 普通聊天使用会话线程哈希，对审批和 Bot 汇报使用事件哈希。410、BadDeviceToken、Unregistered 删除对应绑定。其他失败仅记 `last_error` 并暂停该设备后续发送 60 秒，5xx 暂停 15 分钟。旧响应不会清理新注册。参见 [Apple 返回码说明](https://developer.apple.com/documentation/usernotifications/handling-notification-responses-from-apns)。

## 通知样式

横幅的外框和毛玻璃由 iOS 绘制，应用只能选择发送者头像。推送带 `mutable-content` 和可选的 `look`（毛绒形象或外部 Bot 标识，NexAgent 固定为 `green`），由 `NexNotificationService` 转成通信通知，左侧显示对应形象。用户上传的头像不离开 Core，这类 Bot 不带 `look`，仍显示应用图标。交给系统的意图不含消息正文，退出登录时清除。长按展开由 `NexNotificationContent` 绘制，类别固定为 `nexbot.message`。旧客户端忽略这些字段。

锁屏卡使用 60% 不透明度的底色，由系统模糊壁纸；常亮显示和「降低透明度」下改为实色。

## 灵动岛与锁屏

参考 [Persona 的聚合展示](https://github.com/nwverse/persona/blob/main/docs/apple/live-activity.md)，「我的 → 实时活动」独立于「消息通知」总开关，互不误开；关闭「消息通知」后，实时活动仍可独立在灵动岛和锁屏展示进行中与待处理状态，同时所有普通推送、审批通知和本地兜底均不触发。App 在前台存在运行中或待处理项（Agent 主会话、Bot 后台任务或待确认审批）时创建一张卡；普通聊天对话和纯未读普通汇报不会触发启动，不新增远程 push-to-start。

Widget 扩展统一为 NexBot 品牌，仅打包原版蓝色毛毡形象（`blue.webp` 与 `blue-eyes.webp`，按 `PlushTabIcon` 的 bot 眼部坐标与倾角并按 `@3x` 目标尺寸缩略解码），所有状态（包括单纯 Agent 工作）均以蓝色毛毡作为固定左侧主角，用不同表情区分工作中（专注目光下移）、等确认（微歪头睁眼）、收到结果（开心弯眼）、异常（困惑）与过期休眠（闭眼）。

紧凑态和展开态按任务计数、首项标识、阶段和起始时间触发一次[系统过渡动画](https://developer.apple.com/documentation/widgetkit/animating-data-updates-in-widgets-and-live-activities)。工作中和待确认时，蓝毛毡先向右看、轻跳，眨眼后看向左侧，约 1.32 秒回正。只剩未读结果时，弯眼随身体轻跳。只修改标题或摘要不重播。锁屏、最小态、异常、过期、开启「减弱动态效果」或屏幕降低亮度进入常亮模式时不播放这组动作。首次展示和实际播放由系统控制，不增加实时活动更新或推送。

紧凑灵动岛左侧固定蓝毛毡，右侧展示优先级最高的状态与计数（待处理优先，超窄或共享最小态按原生约束降级为高优计数/环标或回退蓝毛毡）；展开与锁屏显示非零计数及优先级最高的两条 Bot / Agent 混排行：仅在确定的纯报错计数时显示红色「出错 N」，混合待处理使用中性琥珀「待处理 N」（无障碍朗读标明含异常），`done` 阶段以蓝色圆点与「未读 N」表示本轮已结束待查而非宣称成功。展开态右上计数通过 `ViewThatFits` 在大数字下自动紧缩或保留高优两类；锁屏在双两行且溢出时将 `+N` 收至顶栏右侧，控制总高度留在系统约 160pt 展示上限内。标题和摘要标记为隐私内容。

同一张实时活动同时聚合 Agent 主会话与 Core 生成的脱敏 Bot 条目（`/api/state` 可选字段 `activityItems` 与服务端 `LiveActivities` 共用同一份投影）：覆盖 Bot 待确认审批、进行中或受阻的后台任务、以及未读且近期内的 `job-report` / `routine-report`；同一后台任务与其审批或汇报去重计数，已读或过期历史内容不上岛，普通聊天 `answer` 不上岛。按行点击准确跳转对应 Bot 或 Agent 主会话（URL 区分 `kind=bot&botId=` 与 `kind=cli&key=`，兼容旧版 `key=`），冷启动时暂存并核对登录会话 SHA-256 摘要防串号。

协作进度只显示主会话一行，条目的 `team` 只含工人总数 `total` 和已完成数 `done`，进行中条目不带摘要。工人卡片需要用户处理时，主会话显示 `needs_you`。迁移 123 在 `apns_devices` 中保存每台设备的 `appearance`。Core 在生成共享内容后为指定浅色或深色的设备加入 `content-state.theme`（`light` 或 `dark`），跟随系统时省略。主题参与设备的内容指纹，单独切换主题也会更新实时活动。

迁移 112 新增实时活动令牌密文及散列，迁移 113 新增 `activity_bot_enabled`，迁移 118 新增 `activity_cli_enabled` 以区分新旧客户端与独立开关（旧客户端不接收 Bot 条目且仍随 `cli_enabled` 生效），和普通设备令牌的失效处理相互独立。后台通过 [ActivityKit APNs](https://developer.apple.com/documentation/activitykit/starting-and-updating-live-activities-with-activitykit-push-notifications) 按设备偏好分别投影并更新已有卡片，发送汇总数量和最多两条会话的安全摘要并限制在 APNs 4KB 上限内，合并 1.5 秒内变化。无进行中或待处理项时，如有未读完成汇报先保留约 180 秒便于查看再收起，清空或进入 20 秒已读宽限期时先以「暂无活跃任务」平和过渡约 60 秒后结束；30 分钟未更新时毛毡角色闭眼休眠并仅显示「等待同步…」，隐藏过时计数与任务行。同一活动的更新串行发送，结束前复查当前内容和宽限期。完成汇报与 Agent 最终答复已独立发送锁屏可见通知，不再依赖实时活动失败回退，避免重复推送。无 APNs 配置时只能在客户端仍有执行时间且连接可用时刷新。

发布前在隔离工作区用已签名的真机核对以下情形。

1. 主会话开启任务，同时派发两个协作工人，确认数量为一。核对工人代审、分支提问、侧聊报错保持静默，转交用户的工人审批只提醒主会话。
2. 仅保留「实时活动」开启并关闭「消息通知」，发起 Bot 后台任务、待确认审批、普通聊天和定时汇报：核对普通聊天不上岛，后台任务与审批合并去重、读后即消，且不弹出任何普通系统通知（含审批与本地兜底），点击 Bot 行含冷启动准确进入对应 Bot 对话。
3. 前台发起长任务后锁屏，等待 Agent 主会话完成或 Bot 后台/定时汇报完成。检查锁屏实时活动更新并同时出现一条独立、可见但不响铃的标准完成通知（含简洁标题与脱敏结论，无重复），审批与错误仍及时响铃并按 30 秒冷却，点击跳转准确。
4. 关闭实时活动但保留消息通知，核对完成提醒仍独立展示在锁屏且不响铃。分别测试关闭总开关、长按静音/恢复单个 Bot、新建 Bot 自动通知、旧自定义范围一键切换全部、撤销权限、过期令牌、换号和冷启动点击。旧活动不能跳入新账号。
5. 核对普通聊天锁屏可见且无声，知识提醒保持 passive，每段流式输出只在完成后产生一条提醒，不补发历史。
6. 在灵动岛紧凑态和展开态分别让工作数从 1 增至 2，再转入待确认、未读和过期状态。核对图标始终可见，动作结束后双眼回到对应表情，计数和点按跳转正常。开启「减弱动态效果」及切换至常亮显示后复查静态回退。

## Android 本地提醒

Android 使用同一份 Core 主会话标记与脱敏 Bot 投影。「设置 → 设备 → 消息通知」作为唯一总开关（覆盖 Bot 与 Agent 主会话，结束后通知；Android 端隐藏「设置 → 通用」中仅用于浏览器的旧开关，不影响普通浏览器与桌面端）。默认开启，偏好按登录账号工作区维度持久化在原生存储中，重启不重置、登出与换号不串号，并兼容迁移旧版 `localStorage` 中的显式关闭记录。系统通知权限被拒时如实提示并提供前往系统设置入口。关闭总开关时同时停止 Agent 主会话监听以及 Bot 审批、回复与汇报提醒，并继续推进已读序列号基线避免重新开启后补发历史。

原生层保留系统规定的单色状态栏小图标（`ic_notification`）并按 Agent / Bot 区分主题色，大图标（`setLargeIcon`）合成内置毛毡角色（Agent 用绿毛毡，Bot 用蓝毛毡），文案直接以任务名或 Bot 汇报标题作标题、脱敏结论或精炼请求作正文。原生层按 `notification_seq`、事件 ID 与账号摘要负责去重与隔离，正在查看的会话或 Bot 不弹通知。Bot 普通回复与完成汇报、Agent 主会话完成均默认可见但不响铃（`IMPORTANCE_DEFAULT` + `setSilent(true)`），审批、问题和异常每会话 30 秒内最多响一次。展开通知可阅读摘要。点击后核对登录会话，等待内嵌页面就绪再跳转。首次连接或重连时只同步已有状态。

提醒依赖前台连接和退到后台后默认约 60 秒的连接保留期。系统可能提前暂停进程。未接入 FCM 或厂商推送，连接断开、进程退出后无法收取新提醒。

## 已知限制

这是尽力送达的可见通知，网络状况、系统通知设置、专注模式和签名都会影响展示。Core 不持久化待发队列，不补发退避期间的消息。消息在 APNs 的有效期设为一小时。登出无法撤回已提交给 Apple 的消息，离线时也无法保证 Core 立即收到注销请求。登录过期、撤权或身份校验不可用时停止投递。重新授权或更换设备后需要再次打开 App 并联网完成注册。

<!-- author: 张佳预; last_modified_by: 张佳预 -->
