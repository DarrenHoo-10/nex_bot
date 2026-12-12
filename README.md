# NexBot

**Vibe Coding Anywhere**

用 NexBot 的个人助理整理行程、查找文件，也可以把几位助手拉进群组，发起「讨论一轮」，指定一位助手汇总建议。

电脑端保持登录并在线时，用同一个账号在手机或网页上切到 NexAgent，就能新建或接手电脑上的编程会话。需要分工时，在对话中提出协作，主会话会分派任务并汇总结果。

[打开网页版](https://bot.nexorai.com.cn) · [下载客户端](https://bot.nexorai.com.cn/#platforms) · [注册账号](https://user.nexorai.com.cn/register/nexbot) · [查看版本发布](https://github.com/DarrenHoo-10/nex_bot/releases)

![NexBot 对话界面](doc/ui/account-menu-light.png)

## 可以用 NexBot 做什么

- **创建专属助手**：给助手起名字、设置身份和职责，分别处理写作、研究、工作整理等事情。
- **继续之前的工作**：每个助手保留自己的对话记录，用同一账号在不同设备上接着聊。
- **上传文件**：通过输入框的「＋ → 文件」添加材料，让助手阅读、总结或协助处理。
- **操作电脑**：Windows 和 Mac 客户端登录后自动连接本机，助手可在任务中读取文件、运行命令和保存结果；Windows 还支持操作窗口。
- **接手电脑上的编程 Agent**：在网页和 Windows 客户端左上角切换到 NexAgent（Android、Mac 和 iPhone 在「Agent 会话」入口），按电脑和 Agent 查看 Claude Code、Codex 会话，实时操作终端、继续已停止的会话、处理审批，也可以交给助手接着做。电脑端需要 Windows 或 Mac 客户端保持登录。
- **连接工具**：在设置中添加 MCP 连接器，为助手配置可用工具。
- **交给后台**：长任务在后台执行，主对话可以继续聊天；完成、需要你回答或无法继续时回到对话汇报。
- **安排例行任务**：设置重复执行的工作，在对话里查看结果。
- **管理待办**：按日、周、月安排事项，自己推进或交给助手执行，完成后确认验收。
- **选择模型**：连接自己的模型服务，获取可用模型列表，调整上下文窗口和最大输出。

## 选择使用方式

| 方式 | 适合什么场景 | 当前状态 |
| --- | --- | --- |
| Windows EXE | 日常对话、完整设置，以及让助手操作这台电脑 | x64 桌面客户端，安装版 |
| Mac 应用 | 原生 macOS 客户端：对话、完整设置，以及让助手读取文件、运行命令 | Apple Silicon，macOS 14 及以上，Developer ID 签名和 Apple 公证 |
| iPhone 应用 | 原生 iOS 客户端：对话、附件、审批与设置 | iOS 17 及以上，App Store 正式上架（非中国大陆区），中国大陆区可通过 TestFlight 安装预览版 |
| Android APK | 随时查看消息、发送任务、上传文件和处理审批 | Android 8.0 及以上，测试版 |
| 网页版 | 不安装应用，直接开始对话和管理助手 | 浏览器访问即可 |

Android 与 Windows 共用账号设置、模型、记忆服务、连接器、设备和助手管理界面。Mac 应用暂不支持操作窗口，iPhone 暂不支持控制手机。通过手机或网页向助手安排电脑任务时，目标电脑需要保持 NexBot 登录并在线。

**Android 手机独立控制（开发版）** 需要配套的 Core 和 Android 客户端，无需电脑、ADB 或 Root。在 Android 端「设置 → 设备 → 手机控制」选择应用，允许通知并开启 NexBot 无障碍服务。解锁后可在 NexBot 私聊中请助手打开指定应用、读取页面和滚动。点击、输入、滑动、导航和截图需要在手机上逐次确认，单窗口截图要求 Android 14 或更高版本。页面内容会发送给 Core 和模型，并可能保留在会话记录中。部分应用不提供可读控件，敏感操作请自行完成。可从手机通知或设备设置撤销授权，退出登录也会停止控制。

## 下载与安装

飞书可以接入多个应用，每个机器人对应一个助手；连接器里点开应用，可以为每个群设置触发方式（必须 @、话题内免 @、默认应答、全部回复）、回复方式（默认直接回复，可选开话题回复）和只对该群生效的系统上下文；引用他人消息 @ 助手时会自动附带引用内容并可按需拉取群聊前后文。助手支持预设角色与上传不超过 10 MB 的自定义头像，并自动同步到各端与飞书应用资料。飞书里的话题对应 NexBot 话题，网页上接收飞书的助手会像金融助手一样显示话题卡片。网页和 Windows 的左上角可切换 NexBot / NexAgent，NexAgent 按电脑 → 项目 → 会话整理 Claude Code、Codex、ZCode 和 Antigravity CLI 会话。NexAgent 的项目可拖动排序（新项目排在最前），时钟按钮按时间列出全部会话，放大镜可按标题和会话内容搜索；输入框可选模型和推理强度，支持粘贴图片；发往 Claude 桌面端或终端会话（含跳过权限模式）的消息由该电脑上的客户端送达。模型菜单列出所选运行工具在这台电脑上可用的模型；新建会话直接在右侧的输入框里写第一条消息，上方可浏览或新建目录、选运行工具和工作树，提交后会话立即出现；侧栏置顶「进行中」，输入框在圆环左侧显示当前模型，圆环按会话实际使用的模型以 K / M 显示上下文用量，历史记录可一直往前翻，新建会话勾选 Worktree 即在新的工作树里运行。NexAgent 可在「设置 → 模型 → 翻译服务」选择已连接的模型，异步翻译已完成的英文回复。Jev 判定超时或不可用时，继续按本地规则筛选。助手设置中的长 Token 用量显示为 4.2M 一类的简写。NexAgent 回复可复制或从该处创建私人聊天分支，选区菜单支持复制，后台任务显示简称。发送的消息立即显示，发出 20 秒内可编辑后重发（模型输出中点击会立即中断并回显文字与附件）；模型调用失败时居中提示原因。Claude、Codex 需要确认或提问时，各端在消息流下方显示悬浮毛玻璃动作岛，支持一键允许、本会话总是允许、拒绝以及单选/多选与「其他」自定义输入，工具调用以无框时间轴展示；新建会话默认完全访问，也可切换为「每次询问」。Windows 客户端关闭窗口默认最小化到系统托盘，可在托盘菜单恢复窗口、暂停/恢复本机控制或彻底退出。NexAgent 现支持多 Agent 协作与无感实时流式解码 TPS / 分位分布统计（中位数 P50、均值与 P99），并完整兼容 Claude `reply` 与 Antigravity `Quote` 引用渲染：电脑端随 Windows / Mac 客户端内置 `nex` CLI、`nex-mcp`（Codex 单次启动隔离挂载）与 Claude Code 技能插件，主控会话可并行派发多个协作工人并按 `--after` 串接依赖；Web、Windows、Android、Mac 与 iPhone 侧栏均在主会话下折叠展示协作工人，支持顶部快速切换、协作简报与审查分级标签、暂停/恢复协作及「设置 → NexAgent 协作」策略配置。每个工作区都有一个金融助手，在 NexBot 或已连接的 `nex_stock` 中新建对话，会在同一个助手下生成独立话题。

在 NexAgent 的「运行工具」选择 Antigravity CLI，即可在已登录 AGY 的 Windows 或 Mac 电脑上新建会话。需要 Antigravity CLI 1.5.15 或更新版本。可续接已退出的本机 CLI 会话、按内容搜索 AGY 会话，也可在有终端组件的电脑上打开这段会话。

NexAgent 新建会话时，输入框上方依次是项目、运行工具和会话选项；会话选项里可开 Worktree、改分支名，并按所选运行工具选择权限模式：Claude Code 有计划模式、每次询问、自动接受编辑、自动审批、完全访问，Codex 有只读、默认、完全访问，Antigravity 有每次询问、自动接受编辑、完全访问。已有会话可在输入框的 + 号里切换权限模式，终端里运行的 CLI 在下次启动时生效。过程流式输出与工具步骤默认在助手标识下方折叠为「用时 X分钟 >」，点击可展开查看。

| 平台 | 下载 | 安装方式 |
| --- | --- | --- |
| Windows x64 · 0.9.89 | [下载 EXE](https://github.com/DarrenHoo-10/nex_bot/releases/download/nexbot-v0.9.89-preview.1/NexBot-0.9.89-x64-Client-Setup.exe) | 运行安装向导，升级沿用原目录 |
| Android 8.0+ · 0.2.88 | [下载 APK](https://github.com/DarrenHoo-10/nex_bot/releases/download/nexbot-v0.9.89-preview.1/nexbot-0.2.88-debug.apk) | 可覆盖安装 0.2.87 |
| Mac（Apple 芯片）· 0.2.82 | [下载 DMG](https://github.com/DarrenHoo-10/nex_bot/releases/download/nexbot-v0.9.89-preview.1/NexBot-0.2.82-mac-arm64.dmg) | 打开已通过 Apple 公证的 DMG，把 NexBot 拖入「应用程序」 |
| iPhone（iOS 17+）· 0.2.82 预览版 | [App Store（外区）](https://apps.apple.com/app/id6842043105) · [TestFlight（国区）](https://testflight.apple.com/join/HZTgGRER) · [侧载 IPA](https://github.com/DarrenHoo-10/nex_bot/releases/download/nexbot-v0.9.89-preview.1/NexBot-0.2.82-ios-unsigned.ipa) | 正式版见 App Store，预览版以 TestFlight 邀请页为准，侧载 IPA 需自行重签 |
| 校验文件 | [下载 SHA256SUMS.txt](https://github.com/DarrenHoo-10/nex_bot/releases/download/nexbot-v0.9.89-preview.1/SHA256SUMS.txt) | 用 SHA-256 核对安装包 |

本版同步落地 NexAgent 暖石极简皮肤、长按语音实时居中编辑、时间线管理员门控、四引擎专属思考动效（Claude 余烬呼吸、Codex 经典 ChatGPT 图标 60° 步进、Antigravity Gemini 四色星钻、NexAgent 绿精灵眨眼）与样式 1 实时命令流光、NexBot 蓝精灵思考动效，以及回复底部行内图文操作栏与真 CLI 会话分支。Windows 安装包尚无发布者签名。[0.9.89 四端发布说明](https://github.com/DarrenHoo-10/nex_bot/releases/tag/nexbot-v0.9.89-preview.1)

Android 已包含完整设置和助手管理。自行构建请参阅 [Android 安装包说明](android/README.md)。

### Windows 安装

1. 下载 `NexBot-<版本>-x64-Client-Setup.exe`。从便携版迁移时，先关闭正在运行的 NexBot。
2. 运行安装向导。首次安装可选择新目录或空目录，覆盖安装沿用已登记的目录。安装版沿用当前 Windows 用户的 NexBot 配置。
3. 使用 NexorAI 账号的邮箱和密码登录。客户端默认连接 NexBot 正式服务。
4. 进入助手对话，或点击左上角「＋」创建助手。

安装向导会创建开始菜单和桌面快捷方式。

安装版会检查新版并提示更新，也可以手动运行新版 Setup。更新沿用原安装目录和当前用户的配置。

### Android：安装 APK

1. 获取可安装的 APK。当前测试包名称为 `nexbot-<版本>-debug.apk`。
2. 将 APK 下载或传到手机，在浏览器下载列表或文件管理器里点开。
3. 如果系统要求，允许当前浏览器或文件管理器「安装未知应用」，然后返回完成安装。
4. 打开 NexBot，使用与电脑端相同的账号登录。
5. 选择助手即可继续对话；消息通知可按需开启。

**更新方式：** 安装由同一发布者、使用相同签名提供的新版 APK，覆盖现有版本。若系统提示签名不一致，请向发布者索取匹配的安装包。文件名带 `unsigned` 的 APK 尚未签名，不能直接安装。

Android 当前为测试版，尚未上架应用商店。

### Mac：安装 DMG

1. 下载 `NexBot-<版本>-mac-arm64.dmg`（Apple 芯片，macOS 14 及以上），双击打开。
2. 把 NexBot 拖到「应用程序」文件夹。
3. 在「应用程序」里打开 NexBot。这版应用和 DMG 都已通过 Apple 公证。
4. 使用 NexorAI 账号登录，默认连接 NexBot 正式服务。登录期间，这台 Mac 会自动提供本机执行能力，退出登录后停止。

**更新方式：** 退出 NexBot，用新版 DMG 里的应用替换「应用程序」中的旧版，再打开。使用同一账号登录后继续查看原有助手和消息。下载后可用 `shasum -a 256` 对照校验文件核对完整性。

### 在 iPhone 上安装

- **App Store（非中国大陆区）**：使用非中国大陆区 Apple ID 在商店搜索 **Nexbot**，或打开 [App Store 页面](https://apps.apple.com/app/id6842043105) 安装与自动更新。
- **TestFlight（中国大陆区与预览版）**：先在 App Store 安装 Apple 官方的 **TestFlight**，然后在 iPhone 上打开邀请链接安装并自动接收后续预览版更新。[加入 NexBot TestFlight](https://testflight.apple.com/join/HZTgGRER)

旧侧载用户也可下载本版侧载 IPA，用 AltStore 或 Sideloadly 重签后覆盖安装。发布页中的 `ios-signed.ipa` 是提交给 Apple 的正式分发归档。[下载侧载 IPA](https://github.com/DarrenHoo-10/nex_bot/releases/download/nexbot-v0.9.89-preview.1/NexBot-0.2.82-ios-unsigned.ipa)

## 第一次使用

### 1. 登录或注册

已有 NexorAI 账号，可直接使用邮箱和密码登录。没有账号，点击登录页下方的「去注册」，按页面填写信息和邀请码。邀请码由服务运营方提供。

### 2. 连接你的模型

在 Windows、Android 或网页版点击账号，进入「设置 → 模型」：

1. 选择 API 协议，填写服务商提供的 API 基础地址和 API Key。
2. 点击「获取模型列表」，选择模型；也可以手动填写模型 ID。
3. 保存配置，返回对话开始使用。

在会话输入框点击「＋ → 模型」，可搜索并切换当前助手使用的模型，不影响其他助手。

「联网识别」从公共模型目录查找上下文和输出参数。服务商自定义的模型名称可能无法匹配，此时可以手动填写。未识别到参数时，默认上下文为 **256,000 Token**，最大输出为 **32,000 Token**；手动设置优先。

### 3. 创建助手并发送任务

点击左上角「＋」创建助手，例如「写作助手」或「工作助理」。在助手设置的「关于」里点击身份信息，可以直接编辑职责。

你可以从这些任务开始：

- 「读一下这份文档，整理出待办事项。」
- 「把刚才的内容保存成 Markdown 文件到桌面。」
- 「每天早上帮我整理今天要处理的工作。」

文件通过聊天输入框的「＋ → 文件」上传，每条消息最多 5 个文件，每个文件不超过 5 MiB。当前支持读取文本、PDF 和 PNG／JPEG／WebP 图片；其他格式可以上传和下载，暂不直接解析。

## 电脑控制与权限

Windows 和 Mac 客户端登录后自动启用本机控制，不需要手动配对。在「设置 → 设备」查看设备的在线状态，通过「暂停控制／恢复控制」管理本机。退出应用或账号后，本机停止接受操作。

输入框下方可以切换权限，设置按助手分别保存：

| 模式 | 行为 |
| --- | --- |
| 标准权限 | 普通文件创建、保存和只读查询直接执行；删除、覆盖重要文件、发消息、付款等危险操作需要批准 |
| 完全权限 | 已授权能力范围内的操作无需逐次审批 |

两种模式都可以停止当前任务，也都受设备暂停、退出登录和工具授权范围约束。

## 常见问题

**模型列表能获取，为什么参数识别不到？**

模型列表来自你配置的服务商；参数识别来自公共目录。服务商使用别名、添加后缀或目录尚未收录时，可能无法匹配，不影响手动配置后使用。

**助手提示电脑离线怎么办？**

打开目标电脑上的 NexBot 并登录，在「设置 → 设备」确认在线且未暂停控制。只打开网页或 Android 客户端，不会让一台未连接的电脑上线。

**关闭电脑端后，手机还能聊天吗？**

可以。助手和消息由服务端管理；需要操作那台电脑的任务，要等电脑端重新上线。

**一定要配置记忆服务吗？**

不需要。未配置也可以聊天和查看记录。如需长期记忆，可在「设置 → 记忆服务」连接 Hindsight。

## 开发与自行部署

本地开发使用 Node.js 24 和 pnpm。运行 `pnpm install --frozen-lockfile` 后，可使用以下命令。

| 命令 | 用途 |
| --- | --- |
| `pnpm dev` | 启动本地 Core 和可热更新的 NexBot 网页。打开终端打印的链接即可使用演示账号和模拟模型，输入 `quit` 退出并清除临时数据。 |
| `pnpm build` | 检查类型并构建 Core 与发布用网页，输出到 `dist-personal/server/`。 |
| `pnpm preview` | 用临时账号和数据预览上一次构建的 Core 和网页。 |
| `pnpm package` | 打包当前系统和架构的 NexBot Core，产物在 `release/core/`。 |
| `pnpm package:client:win` | 在 Windows 上构建 NexBot 桌面客户端安装包。 |

Mac 和 iPhone 使用原生 Apple 工程。各平台的构建与部署说明如下。

- [服务端部署说明](deploy/core/README.md)
- [Android 构建说明](android/README.md)
- [Mac／iPhone 原生客户端构建](apps/apple/README.md)与[验证记录](docs/verification/native-clients.md)
- [Windows／Mac 客户端构建与验证](docs/verification/client-device-executor.md)
- [界面截图与跨端参考](doc/ui/README.md)
- [发布验证规范](docs/verification/README.md)

## 开源与致谢

NexBot 基于 [OpenMausBot](https://github.com/milind-soni/OpenMausBot) 演进，保留上游提交历史、[Apache-2.0 授权](LICENSE)、[第三方声明](NOTICE)与[原版 README](docs/upstream/OpenMausBot-README.md)。
