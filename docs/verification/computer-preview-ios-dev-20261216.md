# iPhone 实时查看 bot 操作 Mac：开发隔离验证记录（2026-12-16）

- 分支：`feat/mac-native-computer`（基于 `f417e3c3a` 的 NexComputer 驱动）
- 范围：Mac 设备端取帧推流、Core 只读观看通道、iOS 入口条与全屏查看器、停止链路。Web 端未做。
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

## 未覆盖

- 真机 iPhone、真实 NexBot.app 内嵌 NexComputer 的权限继承。
- 后台像素点击文本区域后不切换焦点：端到端中点击备注区再输入，文字落在原先聚焦的名字框。属于 NexComputer 后台输入行为，与预览无关。
- Web 查看器、点击位置标记。
