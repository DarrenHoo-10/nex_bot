---
name: mac-computer
description: 在这台 Mac 上用 nex-computer 观察和操作应用窗口
---

# mac-computer

使用 `nex-computer` 观察和操控当前 Mac 上的应用窗口。

## 前置检查

开始操作前先运行一次自检，确认守护进程在线且已具备辅助功能与录屏权限：

```bash
nex-computer doctor
```

若提示缺少权限，按输出中的修复说明引导用户在「系统设置 → 隐私与安全性」中为 `NexComputer.app` 开启权限后再继续。

## 标准闭环：观察 → 操作 → 核实

1. **定位目标**：先用 `list_apps` 或 `list_windows` 找到目标应用的 `pid` 和 `window_id`（需要时可用 `launch_app` 后台启动）。
2. **窄范围观察**：调 `get_window_state` 读取窗口控件树和截图；控件较多时优先用 `query`（关键词过滤）或 `max_depth` 收窄输出，拿到 `snapshot_id` 和目标控件的 `element_token`（如 `s0000002a:11`）。
3. **精准操作**：
   - 优先使用 `element_token` 调用 `click`、`type_text`、`set_value`、`press_key` 等工具。
   - 连续多步操作优先合并为一次 `run_steps`，并附上 `observe:{}` 在结束后直接拿回变化摘要，减少往返次数。
4. **增量核实**：
   - 复读窗口时使用 `get_window_state` 并传 `"since":"latest"`，只看自上次观察后的增删改。
   - 需要明确判断条件是否达成时，使用 `verify_state`。

## 后台优先与桌面范围

- **后台优先**：所有窗口操作默认都在后台执行，不抢前台焦点、不移动用户的真实鼠标。
- **仅在必要时切前台**：只有当工具明确返回 `background_unavailable` 时，才先重新观察确认状态，再对这一步使用 `"delivery_mode":"foreground"`（或视需要调用 `bring_to_front`）。典型情况：App 在后台时，macOS 会禁用「保存」这类文档菜单命令，`hotkey` 的 cmd+s 会返回 `background_unavailable`，改用前台重试即可（前台操作结束后会恢复原来的前台应用）。
- **后台像素操作要复核**：没有 `element_token` 时才用像素坐标。后台像素点击、拖拽、滚动会直接投给目标进程，结果标为 `unverifiable`；操作后用 `"since":"latest"` 或截图确认，没有生效再对这一步改用前台。
- **菜单名是本地化的**：`invoke_menu` 的路径要用界面上的实际文字（中文系统是「文件 → 保存」）；路径不对时，报错会列出当前层级的可选项。
- **桌面范围操作**：如果要点击菜单栏图标或跨窗口的桌面区域，必须先调用 `get_desktop_state` 获取整屏观察，再传 `"scope":"desktop"` 执行坐标操作。

## 截图使用

- CLI 执行 `get_window_state`、`get_desktop_state`、`zoom` 返回截图时，会自动将图片保存到临时目录并在输出中打印 `image: /path/to/file.jpg`。
- 只有控件树信息不足或需要确认视觉细节时再读取该图片文件；小区域看不清时可调用 `zoom` 局部放大。
- 没有录屏权限时，`get_window_state` 仍返回控件树，表头会标 `degraded=screen_recording_permission_missing`；此时用 `element_token` 操作，不要用像素坐标。
- **锁屏时停下**：返回 `screen_locked` 说明 Mac 已锁屏，此时读不到窗口内容，也不能发送输入。请用户解锁，不要反复重试。

## 安全边界

- **绝不输入密码或敏感凭证**（密码框内容也会被自动脱敏，不要尝试读取或代填）。
- **绝不点击系统安全与授权弹窗**（如隐私授权、Touch ID、密码确认、钥匙串放行等系统对话框），遇到时停下来请用户本人处理。
- **结果未知不盲目重放**：当工具返回 `completion: 2`（输入可能已部分送达、结果未知）时，禁止直接重试原操作，应先重新观察窗口确认当前状态。CLI 会打印 `completion: unknown ...` 一行；MCP 结果在 `structuredContent.completion`。
- **随时急停**：操作进行中，用户只需在 1 秒内连按两次 `Esc` 即可立刻中止正在执行的输入操作。

## 常用示例

查看当前屏幕上的窗口列表：

```bash
nex-computer call list_windows '{"on_screen_only":true}'
```

按关键词收窄观察某个窗口（省去不必要的截图可设 `include_screenshot:false`）：

```bash
nex-computer call get_window_state '{"pid":12345,"window_id":678,"query":"Search"}'
```

连续执行输入并点击按钮，结束后自动增量观察结果：

```bash
nex-computer call run_steps '{"pid":12345,"window_id":678,"steps":[{"tool":"type_text","args":{"element_token":"s0000002a:4","text":"hello"}},{"tool":"click","args":{"element_token":"s0000002a:3"}}],"observe":{"since":"latest","include_screenshot":false}}'
```

操作后用增量模式复读窗口变化，或用 `verify_state` 核实文本出现：

```bash
nex-computer call get_window_state '{"pid":12345,"window_id":678,"since":"latest","include_screenshot":false}'
nex-computer call verify_state '{"pid":12345,"window_id":678,"expect":[{"text_present":"Done"}],"timeout_ms":2000}'
```

后台启动应用并读取其窗口（不打扰当前前台应用）：

```bash
nex-computer call launch_app '{"bundle_id":"com.apple.calculator"}'
```
