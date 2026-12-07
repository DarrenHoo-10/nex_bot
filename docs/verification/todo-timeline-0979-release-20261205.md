# 待办收件箱、会话时间线与会话摘要 · 0.9.79 四端发布

2026 年 12 月 5 日 23:55（北京时间）发布。Core、网页和四端安装包均来自已推送至 main 的提交 ec158b30。[发布页](https://github.com/DarrenHoo-10/nex_bot/releases/tag/nexbot-v0.9.79-preview.1) · [官网下载](https://bot.nexorai.com.cn/#platforms)

本版包含：

- 待办：收件箱、过期分组和每日面板，侧栏显示待办数量，助手详情显示助手自己的待办，对话里显示待办卡片。
- NexAgent：会话时间线。
- 会话摘要：使用单独配置的摘要模型，按会话生成。

方案见 [`docs/plans/2026-12-05-todo-redesign-and-session-timeline.md`](../plans/2026-12-05-todo-redesign-and-session-timeline.md)。合入时主线已占用迁移 70 至 73 并已上线，本版迁移因此顺延为 74 至 79。

## Core 与迁移

- **迁移演练：** 六个工作区分别在 SQLite 备份上演练，生产库只以只读方式读取，演练进程禁止联网。
  - 新 Core 把版本从 73 升到 79，新增 `user_preferences`、`cli_agent_spans`、`cli_agent_turns`、`cli_agent_summaries` 和 `cli_summary_settings` 五张表，没有改写任何待办的日期。
  - 迁移后的数据库再用上一版 Core（main-fbc35a81）打开，完整性检查通过，外键错误为零。
- **隔离 Core 验收：** 在空的合成工作区上通过七项检查：
  - 未登录请求返回 401；
  - 选「无日期」的待办进入收件箱，未填日期的待办记在今天；
  - 每日面板每天只弹一次；
  - 时间线的小时级和天级视图，以及 7 天上限；
  - 摘要默认关闭。
- **生产切换：**
  - 在生产空闲时完成，切换前逐字节核对了私有备份；
  - 切换后六个工作区都是版本 79，各工作区十二组业务数据的哈希保持一致；
  - 公网和本机的首页及 17 个静态资源与构建逐字节一致，健康检查返回 200，十一个受保护接口对匿名请求返回 401。
- **独立核对：** Windows 客户机经公网取得首页和 17 个静态资源，与生产版本目录中的文件逐字节一致。

## 安装包

| 平台 | 版本 | 核验结果 |
| --- | --- | --- |
| Windows x64 | 0.9.79 | 从 EXE 提取的 707 个文件与打包目录逐项一致，隔离多工作区通过 24 项登录和会话检查。herdr-core 0.1.21 和 TokenDance 采集器的摘要与固定值一致。安装程序未做 Authenticode 签名。 |
| Android | 0.2.78（278） | APK 的 v2 签名证书与 0.2.77 相同，包内 29 个网页资源与构建产物一致，包含待办面板、时间线和摘要设置。 |
| Mac，Apple 芯片 | 0.2.72（75） | 应用及 DMG 经 Developer ID 签名，两次公证均获 Apple 接受，公证票据与 Gatekeeper 验证通过。主程序包含时间线、每日待办面板、待办卡片和摘要模型设置。 |
| iPhone | 0.2.72（75） | 正式 IPA 通过 Apple Distribution 签名、分发描述文件和 App Store 分发渠道检查。Apple 已处理该构建并开放内部测试，已关联公开链接组并提交外部测试审核。提供可重签的侧载 IPA。[TestFlight](https://testflight.apple.com/join/HZTgGRER) |

- 本版的 Swift 改动在这次发布构建中第一次编译，包括合并主线时解决冲突的三个 Apple 文件。Mac Release、iOS 模拟器和 iOS 设备 Release 的预览构建都使用 Mac 上的全新克隆和专属模拟器，模拟器用后已删除。
- Windows 冒烟检查在用户正在使用的桌面上运行，测试窗口被前台窗口遮住。Windows 的窗口遮挡检测因此把页面报告为不可见，客户端暂停了后台刷新，「第二账号新建联系人」一项超时。给被测客户端加上 `--disable-features=CalculateNativeWinOcclusion` 后，24 项全部通过；仓库中的冒烟脚本未修改。
- Windows 和 Android 安装包在 Windows 检出上构建，其中的网页资源与 Mac 上构建的 Core 网页资源不是逐字节一致的，这与以往版本相同。

## 分发

- GitHub 发布标签指向 ec158b30。五个安装文件、SHA256SUMS.txt 和 SOURCE_COMMIT.txt 的大小及 SHA-256 均与本地文件一致。
- **OSS 更新清单：** 写入前在 Core 主机私下备份了旧清单（0.9.78），预演后写入 OSS 并回读比对，清单里保留的其他条目没有变化。
- **更新通道：**
  - 从公网查询，Windows 0.9.78、Android 0.2.77、Mac 和 iOS 0.2.71 都能拿到本次更新，四端新版本均显示已是最新；
  - 四个更新下载地址返回的文件大小和 SHA-256 都与清单一致。
- **官网：** 用全新的浏览器配置核对了四个版本、安装说明、实际链接和发布说明链接。Mac 提供已公证的 DMG，iPhone 显示官方 TestFlight 入口。README 的下载表在版本号提交中同步更新。
- **CI：** 合并主线的提交在 CI 中有 18 个网页用例失败，原因是时间线入口复用了新建会话按钮的类名，已由 192541d3 修复。发布提交的类型检查、lint、Core 与网页测试和 Kotlin 测试全部通过。[发布提交 CI](https://github.com/DarrenHoo-10/nex_bot/actions/runs/47534382472)

## 未验证

- 电脑端轮次记录尚未在真实的 Claude Code、Codex 会话上检验，包括：
  - 排队消息、中断、上下文压缩；
  - 长对话记录的扫描耗时；
  - 断线重放和时钟偏差。
- 会话摘要尚未用真实的小模型检验 JSON 合规率、400 token 内的中文完整度、超时和用量回执。
- Apple 客户端只完成了构建、签名和公证检查，时间线、待办角标和每日面板没有在 macOS 14、iOS 17 设备上实际操作。
- 没有在实体手机上覆盖安装，也没有在 Windows 虚拟机上运行安装向导。
