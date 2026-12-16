# NexAgent 消息修订、命令选择与 Hooks 审核 · 0.9.91 四端发布（2026-12-13）

[四端安装包与校验文件](https://github.com/DarrenHoo-10/nex_bot/releases/tag/nexbot-v0.9.91-preview.1) · [官网下载](https://bot.nexorai.com.cn/#platforms) · [构建提交](https://github.com/DarrenHoo-10/nex_bot/commit/db815a3eae3a3845518e62137e5a5336959d40ae)

Core、网页和四端客户端均来自已推送到 `main` 的 `db815a3eae3a3845518e62137e5a5336959d40ae`。本版包含上次发布后合入的 Windows 悬浮窗、会话提醒和语音回复，以及记忆设置、上下文压缩、导航和标题调整。

## 会话与统计

- 点击已发送的历史消息可复制。正在处理的请求还可修订，确认后通过中断或即时引导继续。保留会话历史和已经执行的操作。回归覆盖消息身份、过期请求、重复提交、引导前后的回复顺序、注释渲染、仅含注释时按 Enter 发送，以及本地回显切换到服务端消息时的等待状态。
- 输入 `/` 可同时查找当前工具提供的命令和技能。首个候选 `688225f7` 有两条键盘用例失败，测试环境的 `:enabled` 没有匹配可点击的按钮。`db815a3e` 统一排除禁用按钮，补充方向键用例。输入框 31 项全部通过，包括按 Enter 补全 `/compare` 和 `/compact` 时不提前发送。早期候选未上线，所有包均从修复后的提交重新构建。
- Codex 启动时的 Hooks 审核卡保留原始警告和三个选项。验证了初次输入等待期间答题、光标变化、对话框失效和重复答题。没有对真实终端执行信任操作。
- 推送前 lint、类型检查和 10 种语言的 3,686 个英文源词条校验通过。19 个相关 Vitest 文件通过 769 项，跳过 1 项需显式启用的 ConPTY 用例。启用 `NEX_HC_REAL=1` 后，在隔离环境下补跑的集成文件 7 项全部通过，其中包含该用例。
- 用共享 `control-omb` 在独立的临时 Core 和模拟 CLI 上依次执行 `doctor`、`new-bot`、`send`、`wait`、`messages`，确认 `settled` 和模拟回复，结束后删除临时数据。原启动器仅剥离 TypeScript 类型，遇到构造参数属性会报错。这次只对临时服务子进程启用 `--experimental-transform-types`，未修改仓库启动器。
- 在禁止联网的 Chrome 回放页使用 4 条真实用户消息和模拟回复。390 × 760 与 1120 × 670 两种视口下，操作默认隐藏，当前请求显示两个操作，历史消息只显示复制。滚到列表中段时滚动偏移分别为 453 和 473 像素。检查了编辑、取消、点击空白收起和注释弹层边界，取消没有提交。已删除本地回放内容和截图。
- 用合成数据在 390 × 844 和 1120 × 800 下检查统计页。趋势图没有横向溢出，点击后不显示外框，按方向键时能看到焦点，选中点的 `aria-valuenow` 从 6 变为 5。

## 持续集成

- [首个候选的 CI](https://github.com/DarrenHoo-10/nex_bot/actions/runs/49092919453) 复现了两条命令补全失败。Android 作业在 Robolectric 获取 Maven 依赖时出现 `IOException`，5 个测试类初始化失败。
- [发布提交的 CI](https://github.com/DarrenHoo-10/nex_bot/actions/runs/49093703799) 的静态检查、Kotlin 和 Android 协议样本、核心测试及最终检查均通过。Linux 上的 Vitest 共 250 个文件通过、2 个文件跳过，3,226 项通过、8 项跳过、0 项失败。

- Windows 本地全套首轮 3,222 项通过、9 项跳过、3 项失败。`episodes.test.ts` 报 `FETCH_BAD_PORT`，`memory-topics.test.ts` 的模拟请求数为 0（预期 2），`cli-agents/fork.test.ts` 等待后续模型请求超时。保留发布提交的原始代码，单独重跑三项均通过。后两项首次失败的具体原因未确认。
- 本机 TCP 动态端口范围包含 6679。独立回环服务能监听该端口，但 Node 24.18 的 `fetch` 会拒绝访问。发布后的测试修复在模拟记忆服务启动时探测静态模型列表，仅在 `bad port` 时重新绑定，最多尝试 8 次。定向分配 6679 后，服务换端口一次即返回 200，未产生聊天请求。这项改动只影响测试设施，线上 Core 和四端安装包仍为上述构建提交。
- 测试服务修复后，在 Windows 重跑了上述三个完整文件及新增的 3 项启动回归检查，合计 62 项全部通过。未重新执行整套 Windows 测试。

## Core 和网页

- Mac Air 上对 9 个工作区分别做 SQLite `.backup`，用副本演练启动和旧版回退。数据库结构版本保持 94，完整性检查通过，外键错误为 0。已有启动逻辑会关闭未结束的统计区间、清理超过 8 天的轮次记录。独立候选服务另用合成数据核对权限、WebSocket 和资源。
- 切换前后检查任务和队列。沿用上次发布对一条历史占用记录的精确判断，核对关联会话已停止、没有关联操作且之后至少有 25 次成功送达。未更改该记录。数据、配置和启动脚本已私密备份并逐字节校验。
- 独立部署进程切换至 `main-db815a3e-20261213`。设备重连期间首次核对发现一个工作区的 `cli_agent_workbench` 哈希有差异，重连稳定后 9 个工作区的 12 组业务数据哈希全部与备份一致。另核对了记忆插件地址，未触发自动回退。
- 从 Mac 和 Windows 核对公网 HTML 和 47 个静态资源，均与构建文件逐字节一致。发布更新清单后再次复查通过。首页 SHA-256 为 `f6fb5a830611c098e33208276845e1f8a11b6e3a0e1fcaf6d109e5ab3bd158f6`。`/health` 返回 200，匿名访问 14 个受保护接口均返回 401。

## 安装包核验

| 平台 | 版本 | 文件 | 字节 | SHA-256 |
| --- | --- | --- | ---: | --- |
| Windows x64 | 0.9.91 | `NexBot-0.9.91-x64-Client-Setup.exe` | 128,536,671 | `a354e7475a8507e38b9b7903a476474c3951326dca6c7e0519899eedf38299cf` |
| Android | 0.2.90（290） | `nexbot-0.2.90-debug.apk` | 17,626,945 | `21bc61781dd5866a99c3883ee881271eb78bc666c2348cb51cfd9c28ad14f687` |
| Mac arm64 | 0.2.84（87） | `NexBot-0.2.84-mac-arm64.dmg` | 101,509,149 | `4fb17b37a339b5fb997417bb34995dda08c1a9e8201fa1948a2d914afd82320b` |
| iPhone 侧载 | 0.2.84（87） | `NexBot-0.2.84-ios-unsigned.ipa` | 17,751,530 | `885a8715f0ec49a708f2967f4d960cf4f8ae47b6c50b5542862ad1468439e8bb` |
| iPhone 分发 | 0.2.84（87） | `NexBot-0.2.84-ios-signed.ipa` | 26,588,187 | `42e0ddc9304781e41cc0e28965bbef85ca821801e6179491c065bbdb82ac11b9` |

- Windows 的 NSIS 安装包中 736 个文件与 `win-unpacked` 逐一相符，包括 63 个网页文件。核对客户端版本 `0.9.91.0`、悬浮窗模块和内置执行器。隔离登录和账号工作区检查 24 项通过。Setup 尚无发布者签名。
- Android 使用 JDK 17 和 SDK 36。核心模块 71 项、应用模块 33 项和 7 份协议样本通过。`aapt2` 确认应用标识 `com.nexorai.nexbot.debug`，包内 58 个网页文件一致。`apksigner` 确认测试签名与已发布的 0.2.89 相同，证书 SHA-256 为 `af012179efbcda655934c0a2400ad76a8ac32ac81598b4f4f3bd633b9073cb4b`。
- Apple 在 Mac Air 的全新克隆中核对提交、按锁文件安装依赖并生成图标。Mac、iOS 模拟器和设备三项预览构建成功，Swift `CliAgentsTests` 52 项通过。专用模拟器和临时克隆均已移除。
- 只读挂载 DMG，核验应用、内嵌执行器、Node、herdr-core 和采集器。应用和镜像的 Developer ID 签名、公证、`stapler` 与 Gatekeeper 检查通过。两份 IPA 均检查了构建号、资源、隐私清单和分发渠道。侧载包未签名，需自行重签。Xcode 27.2 导出的 Apple Distribution 包已核对描述文件和权限，仅用于 Apple 分发。

## 分发

- GitHub 预发布 `nexbot-v0.9.91-preview.1` 的远端标签指向构建提交。草稿和公开后分别验证了五个安装包、`SHA256SUMS.txt` 和 `SOURCE_COMMIT.txt` 共 7 个附件的大小及 SHA-256。README 中的 5 个文件下载地址和发布链接均与 GitHub 一致。
- 私密备份旧版清单，预演后再次核对原清单及预演摘要。四个更新包共 265,424,295 字节，均已上传并逐个回读校验。线上清单与预演结果逐字段一致，保留 Windows 便携版 0.9.51。iPhone 更新入口使用未签名侧载包。
- 通过公网 `/api/client/update` 检查 Windows Setup 0.9.90（`format=nsis`）、Android 0.2.89、Mac 和 iPhone 0.2.83，均收到对应新版本。四端当前版本均未收到更新。按接口提供的地址完整下载四个文件，逐个核对字节数和 SHA-256，均与发布包一致。
- 在独立 Chrome 配置中打开实际官网，逐项对照 `/api/client/downloads` 核对四端卡片版本、Windows、Android 和 Mac 的安装说明与下载地址、Mac 公证标记、iPhone 的中国大陆区 TestFlight 和其他地区 App Store 入口，以及 GitHub 预发布链接。
- 构建 87 经 `altool` 上传后，App Store Connect 返回 `VALID`。已分配现有内部和公开测试组，内部状态 `IN_BETA_TESTING`。外部测试已提交 Apple 审核，提交后状态为 `WAITING_FOR_BETA_REVIEW`。

## 验证边界

未在全新 Windows 系统上走完安装向导，未做 Android 或 iPhone 真机升级、Apple 原生渲染测试或真实账号用量对账。命令列表受各工具公开的元数据限制，未覆盖所有终端操作及 Hooks 逐项审核的后续界面。本次未提交 App Store 正式版审核。
