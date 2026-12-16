# Agent 区：关注排序、负责 Bot 与输入避让（第二期）

第一期见 [main-bot-agent-link.md](main-bot-agent-link.md)。本期让 Agent 区按「哪件事要用户处理」组织会话，并把会话的负责 Bot 和派活状态放到 Agent 区里。Web 和 Apple 端（iOS、Mac）都已实现。

## 1. 关注阶段

阶段由 Core 统一计算，并推送给客户端。

每个会话按下面的顺序取第一个命中的阶段。隐藏和已归档的会话不参与计算。

| 阶段 | 条件 | rank | 计入角标 |
|---|---|---|---|
| `needs_you` | 电脑在线，且会话在等待用户，或有未处理的权限、问题、密钥卡片 | 10 | 是 |
| `error` | 上一轮出错、用户还没看过、由用户发起、会话不在运行 | 0 | 是 |
| `dispatched` | 有进行中的派活（`running`） | 31 | 否 |
| `working` | 会话在运行（优先于 `decide`，运行中不以待决定压过运行态） | 30 | 否 |
| `decide` | 最新一单派活等用户决定（`needs_user`）且会话未在运行 | 11 | 是 |
| `reviewing` | 派活结果等 Bot 验收 | 32 | 否 |
| `done` | 上一轮已结束、用户还没看过、由用户发起、会话不在运行 | 20 | 否 |
| `idle` | 以上都不是 | 40 | 否 |

- **是否自动轮次（`turn_by_bot`）**：按这一轮的实际发送发起者（`isHumanSendActor`）判断，而不是按当时有没有派活判断。协作工人、`team:*`、supervisor、密钥自动继续、以及不带 title 的 Bot 发送结束一轮时不产生「新结果」未读，失败也不计入 `needsYou`；派活进行中用户自己发送跑完的一轮仍按用户轮次计算。
- **用户直接答复 `decide`**：会话存在 `needs_user` 派活时，若用户自己在会话里发消息，该派活单立即置为 `cancelled`（并向派活 Bot 投一条不唤醒提示），不再显示 `decide` 或计入 `needsYou`。
- **没看过**：Core 记录的这一轮结束时间晚于 `seen_at`。
- 同一轮重放时（设备上报的 `endedAt` 相同），不改变已读状态。
- `since` 是进入当前阶段的 Core 时间，阶段不变时 `since` 也不变。
- 角标数 `needsYou` 等于处于 error、needs_you、decide 阶段的会话数。`unread` 等于处于 done 阶段的会话数。

## 2. 推送与接口

### 推送
订阅会话列表后，Core 推一条完整快照：

```
{ type: "attention", sessions, needsYou, unread }
```

- `sessions` 包含：阶段不是 idle 的会话、有进行中派活或显式负责 Bot 的会话、当前正在打开查看的会话，以及 48 小时内活跃的项目归属 idle 会话（避免全量推送大量久未活动的空闲会话）。
- 快照有变化才推，变化去抖约 300ms 并设最长等待上限（约 1.2s）；只有 `needsYou` 变化时才触发全局 `/api/state` 广播（避免无谓 SSE 与连接器扫描）。
- 重算按可见会话 key 分批查库，会话删除时同步清理 `cli_session_attention` 对应行。

每条会话的字段：
- 必有：`key`、`phase`、`rank`、`counted`、`since`。
- 可选：`owner`，含 `botId`、`name`、`origin`。`origin` 为 `project` 时，表示按项目目录推导出的负责人。
- 可选：`dispatch`，含 `id`、`botId`、`title`、`status`、`reworkCount`、`question`、`doneWhen`。
- 可选：`error`，只在 error 阶段出现。

### 状态
`cliAgents.needsYou` 供 Agent 角标使用。

### 接口
以下接口只对工作区主人开放：
- `POST /api/cli-agents/seen`：传 `{ key }` 或 `{ all: true }`，按 Core 时间记已读；未知会话 key 直接忽略，不写入数据库。
- `POST /api/cli-agents/draft`：传 `{ key, active }`。
  - `active` 为 true 时，有效期 20 秒，客户端仅在最近 30 秒内有编辑且页面/窗口可见时每 10 秒续一次。
  - 传 false 时立即清除。

## 3. Bot 发送避让用户

适用范围：Bot 的 `cli.send`（开单、续派、答复）和 `cli.review` 的返工。

**判定**：满足下面任一条件即为用户正在使用该会话：
- 该会话有有效的草稿；
- 30 秒内用户往该会话发过消息。

**行为**：
- Bot 先等用户用完，每秒复查一次，最多等 90 秒。
- 超时报错「用户正在这个会话里输入，请稍后再发」，不开单，也不改动已有派活。
- 等待发生在写入派活之前；等待结束且准备写入前，在事务内复查会话归属与等待状态，且若发起调用的 Bot 任务已被停止则放弃发送。

**哪些发送算用户发的**：
- 用户本人的发送和工作台队列里的消息都算。
- 以下自动发送方不算：`bot:*`、`supervisor`、`team*`、`secret:*`、`system`、`bot-links`。

## 4. 界面（Web）

### 会话行
- 有负责 Bot 的会话，在标题后显示 16px 的 Bot 头像，悬停提示「X 负责」。
- 状态标签：
  - 出错：「出错」
  - 等你处理：「等你处理」
  - 待你决定：「待你决定」
  - 派活中：「派活中」；返工后显示「返工 n/2」
  - 待验收：「待验收」（与任务页、Bot 工作页统一）
- 新结果：显示 7px 蓝点。

### 「需要关注」区
- 原「进行中」区改为「需要关注」。
  - 区内是阶段不为 idle 的会话，以及原有的活跃会话（含团队负责人）。
  - 按 rank 升序排列，rank 相同时按 since 降序。
  - 选中的会话保持原位（含打开状态筛选时），即使标已读后阶段变为 idle 也不立即移出，直到切换选中；⌥⌘↓ / Ctrl+Alt+↓ 继续沿「需要关注」的可见顺序步进。
- 计数：展开时显示会话数；折叠时，若有需要你处理的会话，显示其数量。
- 有新结果时，区头出现「全部已读」。
- 收到 attention 快照之前（包括旧 Core），保持原「进行中」的行为。

### 窗格负责条
- 依次显示：负责 Bot（点击打开它的聊天）、派活标题、状态、「完成标准」（可展开）。
- 待你决定时，另起一行显示问题和「去回复」。
- 右侧 ⋯ 菜单：「改由…负责」、非项目推导的负责关系另有「取消关联」、有未结派活时另有「取消派活」。
  - 有进行中的派活时，改负责人先确认（标题「更换负责 Bot」，内容「当前派活会被取消，改由 X 负责？」）；取消关联先确认「当前派活会被取消，确认取消关联？」；取消派活先确认「取消派活「…」？」。
- 会话行菜单：没有负责 Bot 的会话显示「设置负责 Bot…」，已有的显示「改由…负责」；有未结派活时显示「取消派活」。

### 已读
同时满足以下条件时，对当前会话记一次已读：
- 当前会话阶段为 done 或 error；
- 窗格可见，页面可见，窗口有焦点。

每个 (会话, since) 只记一次。

### 其他
- **Agent 角标**：优先显示 `needsYou`，旧 Core 退回显示 `waiting`。
- **键盘**：按侧栏的可见顺序切换会话，到头后循环。
  - macOS：⌥⌘↓ / ⌥⌘↑。
  - 其他平台：Ctrl+Alt+↓ / Ctrl+Alt+↑。
- **草稿**：输入框仅在最近 30 秒内实际编辑过且页面/窗口可见时上报并每 10 秒续报；30 秒无编辑、切后台/失焦、清空、发送或切走时立即撤销，避免遗忘草稿长期阻塞 Bot 派活。

### Apple 端（iOS、Mac）
- 行为与 Web 相同，界面在 `Shared/AgentSessionsView.swift`、`AgentSessionDetail.swift` 和 `AgentAttentionViews.swift`，纯逻辑在 NexClientKit 的 `CliAttention.swift`。
- 选择负责 Bot 用弹出列表，主 Bot 排在第一，不列出当前负责的 Bot。
- 已读条件里的「页面可见」对应 iOS 场景处于前台，「窗口有焦点」对应 Mac 窗口为 key window。
- 键盘：两端都是 ⌥⌘↓ / ⌥⌘↑，在新建会话页屏蔽。iOS 在列表页由列表响应，进入会话后由会话页响应。
- Agent 角标依次取：实时推送的 `needsYou`、状态里的 `cliAgents.needsYou`、旧 Core 的等待数。

## 5. 数据（迁移 99）

新增表 `cli_session_attention`，字段如下：
- `session_key`
- `phase`、`phase_since`
- `turn_ended_at`：Core 时间
- `turn_device_ended_at`
- `turn_reason`、`turn_error`
- `turn_by_bot`
- `seen_at`
