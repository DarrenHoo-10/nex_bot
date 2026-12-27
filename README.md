# NexBot

**Vibe Coding Anywhere**

NexBot 是面向个人与开发者的跨端 AI 工作台，集成了**多助手协作（NexBot）**与**跨设备远程编程会话（NexAgent）**。全端采用 **Bot / Agent / 我的** 三 Tab 主导航，同一账号在电脑、手机与网页间无缝衔接。

[打开网页版](https://bot.nexorai.com.cn) · [下载客户端](https://bot.nexorai.com.cn/#platforms) · [注册账号](https://bot.nexorai.com.cn/#register) · [查看版本发布](https://github.com/DarrenHoo-10/nex_bot/releases)

[网页版登录](https://bot.nexorai.com.cn/#login)和注册采用统一入口，支持在登录方式下拉框中切换邮箱、Google 和 Apple。邮箱支持自动识别登录或注册（输入两遍密码与邮件验证码，无需邀请码），登录后再设置昵称；已有邮箱账号的用户首次使用第三方登录时，可选择绑定原账号，保留原来的工作区。

![NexBot 对话界面](doc/ui/account-menu-light.png)

## 核心能力

### NexBot · 个人 AI 助手与群组
- **多助手与专属形象**：点击「＋」创建助手或新建群组，自定义名称、职责与形象（内置毛绒伴侣或上传自定义头像），每个助手拥有独立对话与长期记忆。
- **多助手群聊协作**：把多位助手拉进同一群组，支持自动分派回复、发起「讨论一轮」并指定一位助手汇总结论。
- **后台任务、例行任务与待办**：长任务转入后台执行，完成后回传结果；支持定时例行任务与按日／周／月推进的待办清单。
- **本机控制与手机控制**：Windows 和 Mac 客户端登录后自动连接本机，助手可按授权读写文件、执行命令（Windows 支持窗口操作）；Android 支持无电脑／无 Root 的独立手机控制（开发版）。
- **多协议模型与工具生态**：支持跨供应商配置对话、记忆、翻译与备用模型，接入 MCP 连接器、飞书多应用与金融话题助手。

### NexAgent · 随时接管电脑上的编程 Agent

每场协作最多可同时保留 20 个工人。主会话和工人共享每小时 1000 条协作消息的额度，按最近 60 分钟滚动计算。

- **统一管理主流 CLI**：支持 **Claude Code、Codex、Antigravity CLI、ZCode**，按「电脑 → 项目 → 会话」整理，支持项目拖动排序、按时间浏览与全文搜索。
- **随时新建与接管**：直接选择目录、运行工具、模型、推理强度、权限模式与 Git Worktree 发起新会话，或随时续接已停止的本机 CLI 与终端会话。
- **统一协作**：NexBot 托管会话和能被准确识别的原生 Claude Code、Codex、Antigravity、ZCode 会话都能用 `nex start` 派工、`nex send` 跟进。原生入口只开放团队命令：Codex 可用 `nexbot_native` MCP，终端用 `~/.nexbot/bin/nex`（PowerShell：`& "$HOME\.nexbot\bin\nex.cmd"`）代替 `nex`。无法主动推送时，启用了提示钩子的 Codex 和 Claude Code 会在下一轮用户发言时拉取未送达的汇报；也可用 `nex inbox` 查看。
- **跨设备派发**：先用 `nex devices` 查看同账号在线电脑，再用 `nex start agy --device "Mac Air" --cwd "~/Projects/app" --title "检查改动" --file .nex-team/plan.md`。重名时用设备 ID。`--file` 在发起端读取，`--cwd` 是目标电脑的已有目录，`~/` 需加引号；`--in <工人名>` 可复用该工人的设备和目录。工人以完全访问（`full`）启动，不自动同步本机文件或执行 `git pull`，跨设备不增加 NexBot 确认卡，发起工具自身的权限规则仍然有效。
- **独立审批与多 Agent 协作**：权限确认与多选提问以独立弹窗展示，支持长选项详情查看与收起对照上下文；内置 `nex` CLI 与多 Agent 协作编排，主会话下折叠展示协作工人与进度。
- **媒体预览与用量洞察**：支持图片一键复制／上下张切换预览、本地大视频应用内流式播放、流式过程 Markdown 完整渲染，以及跨设备额度切换、TPS 分位分布与 Token 用量统计。

## 平台支持

| 平台 | 适用场景 | 当前形态 |
| --- | --- | --- |
| **Windows** | 完整工作台 + 本机执行能力 + 电脑端 NexAgent 宿主 | x64 安装版（支持托盘常驻与自动检查更新） |
| **Mac** | 原生 SwiftUI 客户端 + 本机执行能力 + 电脑端 NexAgent 宿主 | Apple Silicon，macOS 14+，Developer ID 签名与 Apple 公证 |
| **iPhone** | 随时对话、附件预览、审批处理与远程 NexAgent | 原生 iOS 17+，App Store（非国区）／TestFlight（国区） |
| **Android** | 移动端完整对话、设置、远程 NexAgent 与手机控制 | Android 8.0+，测试版 APK |
| **网页版** | 免安装，浏览器直接访问全部云端能力 | 现代浏览器直接访问 |

> 通过手机或网页调度电脑任务或操控 NexAgent 时，目标电脑上的 Windows 或 Mac 客户端需保持登录在线。Mac 暂不支持窗口控制，iPhone 暂不支持控制本机。

## 下载与安装

| 平台 | 下载 | 安装方式 |
| --- | --- | --- |
| Windows x64 · 0.9.119 | [下载 EXE](https://github.com/DarrenHoo-10/nex_bot/releases/download/nexbot-v0.9.119-preview.1/NexBot-0.9.119-x64-Client-Setup.exe) | 运行安装向导，升级沿用原目录。旧版若提示更新已延后，请在任务结束后重试 |
| Android 8.0+ · 0.2.118 | [下载 APK](https://github.com/DarrenHoo-10/nex_bot/releases/download/nexbot-v0.9.119-preview.1/nexbot-0.2.118-debug.apk) | 可覆盖安装同签名的 0.2.117 / 0.2.116 |
| Mac（Apple 芯片）· 0.2.108 | [下载 DMG](https://github.com/DarrenHoo-10/nex_bot/releases/download/nexbot-v0.9.118-preview.1/NexBot-0.2.108-mac-arm64.dmg) | 打开已通过 Apple 公证的 DMG，把 NexBot 拖入「应用程序」 |
| iPhone（iOS 17+）· 0.2.108 预览版 | [App Store（外区）](https://apps.apple.com/app/id6842043105) · [TestFlight（国区）](https://testflight.apple.com/join/HZTgGRER) · [侧载 IPA](https://github.com/DarrenHoo-10/nex_bot/releases/download/nexbot-v0.9.118-preview.1/NexBot-0.2.108-ios-unsigned.ipa) | 正式版见 App Store，预览版以 TestFlight 邀请页为准，侧载 IPA 需自行重签 |
| 校验文件 | [Windows 0.9.119 和 Android 0.2.118](https://github.com/DarrenHoo-10/nex_bot/releases/download/nexbot-v0.9.119-preview.1/SHA256SUMS.txt) · [Mac 和 iPhone 0.2.108](https://github.com/DarrenHoo-10/nex_bot/releases/download/nexbot-v0.9.118-preview.1/SHA256SUMS.txt) | 用 SHA-256 核对安装包 |

当前最新预览版：[Windows 0.9.119 和 Android 0.2.118 发布说明](https://github.com/DarrenHoo-10/nex_bot/releases/tag/nexbot-v0.9.119-preview.1) · [Mac 和 iPhone 0.2.108 发布说明](https://github.com/DarrenHoo-10/nex_bot/releases/tag/nexbot-v0.9.118-preview.1)。Windows 安装包尚无发布者签名。Android 自行构建见 [Android 说明](android/README.md)。

### Windows
1. 下载并运行 `NexBot-<版本>-x64-Client-Setup.exe`（从便携版迁移前先退出旧进程）。
2. 使用 NexorAI 账号登录，默认连接 NexBot 正式服务。
3. 登录后自动启用本机控制；关闭窗口默认最小化到系统托盘，退出登录即停止本机控制。

### Mac
1. 下载 `NexBot-<版本>-mac-arm64.dmg`（Apple 芯片，macOS 14+），将 **NexBot** 拖入「应用程序」。
2. 打开并登录 NexorAI 账号，登录期间自动提供本机执行能力，退出登录后停止。
3. 升级时退出旧版并用新版 DMG 替换应用即可；可用 `shasum -a 256` 对照校验文件核对。

### iPhone
- **App Store（非中国大陆区）**：在商店搜索 **Nexbot** 或打开 [App Store 页面](https://apps.apple.com/app/id6842043105) 安装。
- **TestFlight（中国大陆区与预览版）**：安装 Apple 官方 **TestFlight** 后打开 [NexBot TestFlight 邀请链接](https://testflight.apple.com/join/HZTgGRER)。
- **侧载**：可使用发布页中的 [无签名 IPA](https://github.com/DarrenHoo-10/nex_bot/releases/download/nexbot-v0.9.118-preview.1/NexBot-0.2.108-ios-unsigned.ipa) 自行重签安装。

### Android
1. 下载 `nexbot-<版本>-debug.apk`，在浏览器下载列表或文件管理器中打开并允许「安装未知应用」。
2. 使用同一账号登录即可同步对话、设置与 NexAgent 会话；后续用同签名新版 APK 覆盖安装即可。
3. 如需开启**手机独立控制（开发版）**：在「设置 → 设备 → 手机控制」选择允许的应用并开启无障碍服务（单窗口截图需 Android 14+，退出登录自动停止）。

## 快速上手

1. **登录或注册**：统一入口支持邮箱、Google 或 Apple 账号，新用户可直接完成注册并在进入工作台前设置昵称。
2. **配置模型**：在「我的 → 设置 → 模型」选择 API 协议并填入接口地址与 Key，点击「获取模型列表」保存即可；也可按需配置跨供应商的记忆模型、翻译模型与备用模型。
3. **开始使用**：
   - 在 **Bot** 页点击「＋」创建专属助手或新建群组，支持上传文档、图片与视频。
   - 切到 **Agent** 页查看在线电脑上的编程会话，或直接新建 Claude Code／Codex／Antigravity 会话（Antigravity 需 CLI `1.5.15+`）。

## 权限与安全

Windows 与 Mac 客户端登录后自动启用本机控制，退出登录即停止。每个助手可在输入框下方独立切换权限模式：

| 模式 | 行为 |
| --- | --- |
| **标准权限** | 助手可以直接使用全部工具。删除密钥或技能前会先问你；如果是在你已批准的计划里执行，就不再单独询问。 |
| **完全权限** | 不再单独询问删除密钥或技能。 |

两种模式下都要你确认的：助手提出的计划；把密钥发往没有登记过的网站。点「始终允许」后，同一个助手的同类操作不再询问，可以在输入框的权限菜单里撤销。

NexAgent 会话同样支持按运行工具切换权限模式（如计划模式、每次询问、自动接受编辑、完全访问等），所有执行任务均可随时中断。

## 常见问题

- **模型列表能获取，但上下文／输出参数未自动识别？** 服务商使用自定义别名时可能无法匹配公共目录，可直接手动填写（默认上下文 256K、最大输出 32K，手动设置优先）。
- **提示电脑离线怎么办？** 在目标电脑打开并登录 NexBot 客户端，并在「设置 → 设备」确认在线；仅打开网页或手机端不会让电脑上线。
- **关闭电脑端后，手机还能聊天吗？** 可以，助手和消息由服务端维护；涉及操作该电脑的任务会待电脑重新上线后继续。
- **一定要配置记忆服务吗？** 不需要。服务端自带长期记忆，可在「设置 → 模型」选择记忆模型。

## 开发与自部署

本地开发需要 **Node.js 24** 与 **pnpm**，执行 `pnpm install --frozen-lockfile` 后可使用：

| 命令 | 用途 |
| --- | --- |
| `pnpm dev` | 启动本地 Core 与热更新网页（内置演示账号与模拟模型） |
| `pnpm build` | 类型检查并构建 Core 与网页产物到 `dist-personal/server/` |
| `pnpm preview` | 用临时数据预览构建产物 |
| `pnpm package` | 打包当前平台 Core（输出到 `release/core/`） |
| `pnpm package:client:win` | 构建 Windows 桌面客户端安装包 |

更多开发与部署文档：
- [服务端部署说明](deploy/core/README.md)
- [Android 构建说明](android/README.md)
- [Mac／iPhone 原生客户端构建](apps/apple/README.md) 与 [验证记录](docs/verification/native-clients.md)
- [Windows／Mac 客户端构建与验证](docs/verification/client-device-executor.md)
- [界面截图与跨端参考](doc/ui/README.md)
- [发布验证规范](docs/verification/README.md)

## 许可协议

本项目采用 [Apache-2.0 许可协议](LICENSE)，第三方组件归属见 [NOTICE](NOTICE)。
