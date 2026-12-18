# 手机与网页实时查看 bot 操作 Mac：开发隔离验证记录（2026-12-16～17）

- 分支：`feat/mac-native-computer`（基于 `f417e3c3a` 的 NexComputer 驱动）
- 范围：Mac 设备端取帧推流、Core 只读观看通道、iOS 与网页的入口条和全屏查看器、点击位置标记、停止链路；NexComputer 后台点击文本框的焦点修复。
- 环境：Core 测试在 231 开发机；Swift、iOS 构建与端到端在 Mac mini（macOS 27.0、Xcode 27.2、iOS 27.2 模拟器）。

## 链路

1. bot 每次调用 `computer_use` 时，设备端记下目标窗口（`callId`、`pid`、`window_id`）。
2. 手机打开查看器后连 `WS /api/computer/stream?taskId=`。Core 校验本人会话与任务状态后，经 DCP 向设备发 `computer.preview`（10 秒续期，没人看就停）。
3. 设备每 250ms 最多取一帧（`frame/capture`，960px、JPEG 0.55），画面没变只发心跳。Core 按 `callId` 过滤到对应任务，用二进制帧转给手机；观看端只允许发 `ping`。
4. 停止：`cancelTask` → DCP `cancel` → 设备中止 → NexComputer 按请求取消正在执行的工具。排队中的电脑调用在下发前会复查任务状态。
5. 帧只在内存流转，不落库、不写日志。

## 自动化检查

| 检查 | 结果 |
|---|---|
| 231：`pnpm typecheck`、`pnpm lint`、`pnpm i18n:check` | 通过 |
| 231：`vitest run server/personal-os shared` 全量 | 2526 通过、8 跳过、1 失败。失败项 `cli-agents-node/launch.test.ts`「finds a CLI in the home folders…」在改动前的 `nex_bot` 检出上同样失败，原因是 231 上存在 `/usr/local/bin/claude` |
| 231：预览相关 12 个测试文件（computer、node、devices、computer-preview、store、agents、tool-catalog、pi-extensions、workspaces、app） | 140 通过、2 跳过 |
| Mac mini：NexComputer `swift test`（含 `frame/capture` 参数校验、按请求取消） | 通过 |
| Mac mini：NexClientKit `ComputerPreviewTests` | 13/13 通过 |
| Mac mini：NexClientKit 全量 | 仅 `CliAgentStreamTests.testPingAndSilenceTimeout` 3 条断言超时，改动前的代码同样失败 |
| Mac mini：NexBotiOS 模拟器构建、RenderiOS 截图测试 | 通过（入口条浅/深色，查看器各状态，16 Pro 竖横屏与 SE 竖屏） |

## 端到端（夹具 Core + 已安装 NexComputer + iOS 模拟器）

夹具 `scripts/fixture-native-client.mjs` 以本机 host 设备运行，用 `computer-script` 让夹具模型按脚本调用 `computer_use`，操作 NexComputer Fixture 窗口。另用只读探针连同一观看通道记录消息。

| 场景 | 结果 |
|---|---|
| 锁屏 | 入口条显示「正在操作 {设备名}」；查看器显示「已暂停」（`screen_locked`），步骤实时更新；停止后显示「已结束」，Core 观看者与推流归零 |
| 解锁、bot 连续点击/输入/滚动 | 查看器「实时」，画面随操作变化（输入文字、Greet 结果、勾选、滚动）；约 28 秒 17 帧、平均约 25KB、采集到 Core 转发延迟 1–2ms；画面不变时只发心跳 |
| 中途停止 | 任务取消，查看器与探针收到 `ended/cancelled`，Core `streams=0` |
| 原生取消 | 直接对已安装守护进程发起 25 秒 `wait_for`，3 秒后发 `cancel`：立即返回 `user_aborted` |
| 系统弹窗遮挡 | 通知授权弹窗在上时查看器仍保持连接（只在退到后台时断开） |

## 第二轮：点击标记、网页查看器、后台焦点修复

- 点击标记：NexComputer 的 click / double_click / right_click / scroll / drag / move_cursor 结果带 `structured.pointer`（目标窗口内 0~1 坐标）；Core 只在实时 `done` 步骤上转发 `pointer`，回放不带；iOS 与网页在画面对应位置画 1.2 秒的蓝点加波纹，减弱动态效果时只画圆点。
- 网页：聊天输入区上方的入口条与全屏查看器（`src/personal/computer-preview/`），桌面三段布局，手机竖屏/横屏与 iOS 一致。Android WebView 暂不显示入口。
- 焦点：后台像素点击命中文本框时，先用 AX 把焦点移过去，再投递点击放置光标。
- NexBot.app 启动本机执行器时透传 `NEXBOT_COMPUTER_PROVIDER`、`NEX_COMPUTER_APP`。

| 检查 | 结果 |
|---|---|
| 231：`pnpm typecheck`、`pnpm lint`、`pnpm i18n:check`（整合后的代码） | 通过 |
| 231：`vitest run server/personal-os shared src/personal` 全量 | 3318 通过、8 跳过、2 失败。`launch.test.ts` 同上为环境原因；`secrets-p1.test.ts` P1-8 单独重跑在本分支与改动前检出上均通过，属全量负载下偶发 |
| 231：预览相关（`shared/computer-preview`、`computer-preview`、`devices-preview`、`src/personal/computer-preview`） | 通过（含 pointer 校验、实时步骤带 pointer、回放不带、失败步骤不带） |
| Mac mini：NexComputer `swift test` | XCTest 59、Swift Testing 27 全部通过（含 pointer 坐标换算） |
| Mac mini：NexClientKit `ComputerPreviewTests` | 15/15 通过（含 pointer 解码与标记生命周期） |
| Mac mini：NexBotMac Debug 构建（执行器环境变量白名单） | 通过 |
| Mac mini：NexBotiOS 模拟器构建、RenderiOS `ComputerPreviewRenderingTests` | 通过；pointer 竖屏/横屏截图标记落在目标按钮中心 |
| 网页离线设计夹具 `scripts/preview-computer-design.mjs` | 桌面 1440×900、手机竖屏 390×844、横屏 844×390 各状态截图逐张核对，无遮挡与溢出 |

| 端到端（夹具 Core 的网页端 + 已安装新版 NexComputer，Mac 锁屏） | 结果 |
|---|---|
| 桌面 1440×900 | 任务执行中聊天区出现「正在操作 {设备名}」入口；查看器显示「Mac 已锁屏」与实时步骤；点停止后收到 `ended/cancelled`，显示「已停止」，Core 观看者与推流归零；关闭后入口消失 |
| 手机宽度 390×844 | 入口、查看器、停止同上 |

## 第三轮：解锁后的端到端（2026-12-17）

| 检查 | 结果 |
|---|---|
| `scripts/e2e.py`（已安装新版 NexComputer + 夹具 App） | 连续两轮 36/36 通过，含「像素点击报告落点」「后台像素点击文本框后输入进入该框、Name 不变」。刚解锁后的第一轮有 1 项前台点击被拒（`window_not_visible`，点击点被其他窗口遮挡），属于防护生效，重跑未复现 |
| 网页端实时查看（夹具 Core，桌面 1440×900） | bot 依次后台点击 Greet、点击备注框、输入、滚动画布：画面实时变化；标记圆点中心在画面内的位置与 `pointer` 完全一致（如 (312,133) → 0.4875/0.2262），分别落在 Greet、备注框中心、画布中心；输入进入备注框；停止后显示「已停止」，Core 观看者与推流归零 |
| iOS 模拟器实时查看（同一任务，网页端同时观看） | Greet、备注框两次点击的标记落在目标位置；输入追加进备注框；停止后显示「已结束」。滚动的标记被系统通知授权弹窗遮挡，网页端同一时刻已画出 |

- 夹具模型按队列回放回复，任务开始时有一次辅助请求会先取走第一条；脚本首步放一个观察即可。若被取走的是观察，紧接着的点击会被执行器以「窗口观察已过期」拒绝，这是预期防护。

## 未覆盖

- 真机 iPhone、真实 NexBot.app 内嵌 NexComputer 的权限继承。
- Android WebView 不显示网页查看入口。
