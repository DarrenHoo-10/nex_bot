---
name: computer
description: 在获准的设备上观察、操控并验证桌面应用界面（macOS 默认用 NexComputer，Windows / Linux 用 cua-driver）。
---

# 电脑界面操控（Computer Use）

优先直接调用一等 Pi 插件工具 `computer_use(deviceId, operation, parameters)`（同时兼容 `broker(action="device.computer", ...)`）。macOS 默认使用 NexComputer，Windows / Linux 使用 cua-driver。两者支持后台无抢焦点输入、无障碍树 + 截图联合定位与批量步骤执行。

## 1. 前置检查
- 先调用 `device.inventory` 确认目标设备在线且 `granted.computer === true`（未指定设备时优先 `currentClient.deviceId`）。
- macOS 若无障碍树为空或截图黑屏，先调用 `operation="check_permissions"` 检查辅助功能（Accessibility）与屏幕录制（Screen Recording）授权；未授权时引导用户在「设置 → 设备 → 电脑控制」中开启并重启生效。
- 需要查看具体参数细节时，调用 `operation="tools"` 获取当前设备的实时工具 schema。

## 2. 高效执行闭环（Observe → Act → Verify）
1. **定位或启动应用**：先用 `list_apps` / `list_windows` 找到真实 `pid` 与 `window_id`；应用未启动时用 `launch_app`（支持 `name`、`bundle_id`、`aumid`、`path`、`urls` 等），冷启动后重试 `list_windows` 等待窗口就绪。窗口最小化时用 `bring_to_front` 恢复。
2. **精准窄观测**：调用 `get_window_state({ pid, window_id, query })`，用 `query` 过滤目标控件（大幅缩减无障碍树体积）并用 `max_elements` / `max_depth` 控制范围。返回中每行 `[N]` 对应 `element_token = "<snapshot_id>:N"`（例如 `"s0000002a:11"`）。绝不凭空编造 `pid`、`window_id`、索引或坐标。
3. **优先元素与批处理**：
   - 优先使用 `element_token` 执行 `click`、`double_click`、`right_click`、`type_text`、`set_value`、`press_key`、`hotkey`、`scroll`、`drag`、`invoke_menu`；仅在无障碍树缺失时用同一次截图的像素坐标 `x, y`（局部看不清时用 `zoom` 放大）；用截图坐标点击时带上该截图的 `screenshot_id`。
   - **连续已知步骤合并为一次 `run_steps`**：例如填表后点击提交，使用 `run_steps({ pid, window_id, steps: [...], observe: {} })`，遇错即停并在同一次调用里返回最新状态变化，避免每步往返。
4. **增量复读与节点验证**：
   - 复读同一窗口时传 `since: "latest"` 只看增量差异；纯查看画面可传 `include_accessibility_tree: false`。
   - 仅在关键状态变更或结束前核验：使用 `verify_state({ pid, window_id, expect })` 或一次窄 `get_window_state`。
5. **后台优先与前台升级**：
   - 默认 `delivery_mode: "background"`，不抢占用户焦点、不移动用户鼠标。
   - 只有执行器明确返回 `background_unavailable` 后，才在重新观察窗口后使用 `delivery_mode: "foreground"`（或窗口级 `run_steps` 的 `foreground_fallback: true`）。
6. **整屏桌面模式（必要时）**：
   - 涉及系统弹窗、右键上下文菜单、顶部菜单栏、任务栏或跨窗口拖拽时，先调用 `get_desktop_state()` 获取全屏截图，再传 `target: { kind: "desktop", display_id: "primary" }` 或 `scope: "desktop"` 执行输入。
   - 剪贴板读写优先用 `clipboard_read` / `clipboard_write`；精确调整窗口位置大小用 `set_window_frame`。

## 3. 安全与可靠性边界
- 禁止操作 NexBot 自身窗口，禁止通过 `device.exec` / 系统脚本绕过窗口执行器。
- 涉及密码管理器、系统登录或安全授权对话框时，不要擅自输入凭据或代替用户点击系统安全授权。
- 若输入调用返回 `unknown: true`（中途断开或结果未知），不得自动重放，先说明并重新核实界面状态。
- 截图会发送给当前配置的视觉模型；若模型不支持图片输入，提示用户切换支持视觉的模型。
