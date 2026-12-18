# iOS 远程提醒（APNs）

个人版 Core 直接向 Apple 发送可见通知。iPhone 登录、授权并成功注册一次后，即使 App 已被系统回收，也无需维持到 Core 的长连接。功能默认关闭。Mac 继续使用本地通知，Android 暂不接入，国内设备还需要厂商推送通道。

## 项目作者需要完成的配置

1. 在 Apple Developer 为正式 iOS App ID 开启 Push Notifications，更新签名描述文件。创建可用于目标团队、应用和环境的 APNs Auth Key，下载并妥善保管 `.p8`，记录 Key ID 和 Team ID。参见 Apple 的[注册说明](https://developer.apple.com/documentation/usernotifications/registering-your-app-with-apns)和[令牌签名说明](https://developer.apple.com/documentation/UserNotifications/establishing-a-token-based-connection-to-apns)。
2. 将私钥放在 Mac Air 生产 Core 的发布目录之外，仅限 Core 服务账号读取。由 `~/nexbot/run-core.py` 所在的 launchd 服务环境向 Core 进程提供下表中的变量。不要将私钥写入仓库、安装包、启动参数或日志。确认服务可以通过 HTTPS / HTTP/2 访问相应的 APNs 主机。
3. 按仓库发布流程从已推送的 main 提交部署 Core。先在各工作区数据库的隔离副本上演练迁移 102。配置在进程启动时读取，更换密钥后需重启 Core。
4. 用 XcodeGen 重新生成工程，重新签名并发布 iOS 客户端。核对最终签名中的 `aps-environment` 与 Info.plist 的 `NexBotAPNsEnvironment` 一致。Debug 使用 development（sandbox），Release / TestFlight 使用 production。一个 Core 进程只配置一个 topic 和一把签名密钥，若密钥仅适用单个环境，应分别配置测试与生产 Core。
5. 用隔离账号和已签名的真机验证。首次登录后允许通知，打开 Agent 铃铛，长按需要提醒的 Bot 选择「开启回复提醒」。分前台、后台和进程被系统回收三种情况核对通知、点击路由、令牌轮换、撤权、退出及换号。不要用生产会话制造测试审批。

| 环境变量 | 内容 |
| --- | --- |
| `NEXBOT_APNS_KEY_FILE` | APNs Auth Key 的绝对路径 |
| `NEXBOT_APNS_KEY_ID` | Apple 签发的 Key ID |
| `NEXBOT_APNS_TEAM_ID` | 开发者团队 Team ID |
| `NEXBOT_APNS_TOPIC` | 实际签名的 Bundle ID，项目默认 `cn.nexorai.nexbot.ios` |

缺少任一项、文件无法读取或私钥类型不符时，启动仅输出一行停用提示。Core 不广播推送能力，不记录新令牌，不连接 APNs，iOS 保留原有本地通知行为。配置齐全仍需要真机验证签名、topic 和环境授权。

## 接口与隔离

`GET /api/state` 在功能启用时为工作区主人登录的客户端返回 `apnsTopic`。iOS 仅在其匹配当前 Bundle ID 且系统已授权通知时调用 `registerForRemoteNotifications()`。每次启动向系统获取令牌，令牌或提醒偏好变化时重新上报。

下列接口使用 JSON 和当前登录的 Bearer 凭据。Core 根据登录会话选择账号数据库，校验工作区主人和客户端会话，读完请求体后再次鉴权。客户端不传账号、工作区或注销目标。成功返回 `{"enabled":true}`，未配置返回 `{"enabled":false}`。

| POST 路径 | 请求体及作用 |
| --- | --- |
| `/api/client/push/register` | `platform` 固定 ios，`token` 为十六进制设备令牌，`environment` 为 sandbox 或 production，`bundleId` 必须匹配 topic，`cliEnabled` 为布尔值，`replyBotIds` 为允许回复提醒的 Bot ID 数组 |
| `/api/client/push/unregister` | 空对象，仅删除本次登录绑定的令牌。iOS 登出前调用，发现系统撤权时也会调用 |

迁移 102 在各工作区创建 `apns_devices`。令牌用工作区密钥加密，按 SHA-256 去重，安装标识取登录时已有的 `client_instance_hash`，旧客户端回退到会话 ID。同安装、同应用和环境下轮换令牌会替换旧值。会话被撤销时触发器删除绑定。多工作区服务在同一应用、环境及令牌换号注册时清理旧绑定，即使安装标识已变化，避免离线退出后继续收到原账号消息。发送前再次校验登录有效性和绑定版本。

## 触发和展示

- NexAgent 沿用本机铃铛。Core 监听可见请求卡和[关注阶段](agent-area-attention.md)，仅处理新权限、提问、密钥卡和进入等待、待决定、出错的会话。初始快照不补发，隐藏、归档会话和代审中的卡不提醒。同一会话有待处理卡时跳过通用等待提醒。
- 新审批随系统通知授权生效。原生个人版原先没有逐 Bot 回复开关。启用 APNs 的 iPhone 按工作区在本机保存回复白名单，默认空。仅选中的 Bot 已入库、未读、非空的最终回答或任务报告会推送。流式增量不触发。
- 只发标题和一行摘要。通过现有保险库外发脱敏，去掉围栏代码块和换行，每项最多 140 个 Unicode 码点。密钥卡仅发固定提示。通知可能显示在锁屏，敏感场景请在系统设置中限制预览。
- 自定义字段使用 `cliSessionKey` 或 `botID` 和 `kind`，另带 `pushSession` 校验点击时的登录会话。前台由 AgentNotifier 处理本地通知，忽略远程横幅和声音；后台注册成功后由 APNs 展示。冷启动时暂存点击目标，恢复相同登录后进入会话或 Bot。
- 进程共享按环境区分的 HTTP/2 连接和约 50 分钟更新一次的 ES256 JWT。按事件 ID 去重，`apns-collapse-id` 使用会话或事件的 SHA-256。410、BadDeviceToken、Unregistered 删除对应绑定。其他失败仅记 `last_error` 并暂停该设备后续发送 60 秒，5xx 暂停 15 分钟。旧响应不会清理新注册。参见 [Apple 返回码说明](https://developer.apple.com/documentation/usernotifications/handling-notification-responses-from-apns)。

## 已知限制

这是尽力送达的可见通知，网络状况、系统通知设置、专注模式和签名都会影响展示。Core 不持久化待发队列，不补发退避期间的消息。消息在 APNs 的有效期设为一小时。登出无法撤回已提交给 Apple 的消息，离线时也无法保证 Core 立即收到注销请求。登录过期、撤权或身份校验不可用时停止投递。重新授权或更换设备后需要再次打开 App 并联网完成注册。
