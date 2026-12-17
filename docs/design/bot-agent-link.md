# Bot 与 Agent 会话关联

状态：已实现。范围是 Core、Web 前端（Windows、Android 共用）和 Apple 端（iOS、Mac）。Agent 区的交互优化见 [agent-area-attention.md](agent-area-attention.md)。

界面沿用现有叫法：联系人叫「Agent」，编程会话叫「Agent 会话」。

2026-12-17 修订：用户决定去掉「主 Bot」角色（0.9.94 曾上线，线上没有账号设置过）。Bot 与 Agent 会话的关联、派活与验收保留；所有 Agent 地位相同，没有默认入口或统管者，与 10-11 产品契约「不存在预置角色、隐藏协调者」一致。

## 目标

把 Bot 和 NexAgent 里的编程会话接起来：
- 任何 Agent 都可以开 Agent 会话、给会话派活；也可以按项目负责一批会话。
- 派出去的活在会话这一轮结束后，结果自动回到派活的 Agent，由它验收。

## 1. 角色

- 所有 Agent 地位相同，没有主 Bot。Agent 之间可以直接用 `agent.delegate` 互相询问或转交工作。
- 会话或项目的负责 Agent 只由用户在界面里调整（会话菜单「更换负责 Bot」、资料面板「工作」页的项目与关联）。

## 2. 项目与会话归属

- `bot_projects` 记录项目：一个项目是「设备 + 绝对目录」，归属一个 Agent。一个 Agent 可以有多个项目。同一台设备上的同一个目录只能归一个 Agent。
- 目录存储前折叠重复分隔符、去掉末尾分隔符；含 `.` 或 `..` 段的目录一律拒绝（项目和 `cli.start` 都是）。
- 设备被撤销时，删除该设备的项目和会话关联，取消其会话上的派活。
- `bot_cli_sessions` 记录会话的显式归属。来源有三种：
  - `started`：Agent 自己用 `cli.start` 开的会话。
  - `linked`：用户在界面关联的，或 Agent 用 `cli.send` 带 `title` 认领的无主会话。
  - `assigned`：0.9.94 的 `cli.assign` 写入的旧记录，按显式归属处理。
- 判断一个会话由谁负责，依次看：
  1. 有显式归属的，按显式归属。
  2. 没有的，看会话的设备和 cwd 落在哪个项目目录下（cwd 等于项目目录或在它下面），取最长匹配。
  3. 都没有就是无主会话。
- 用户在 Agent 区自己操作会话，不受归属限制。

## 3. Agent 调用 cli.* 的规则

| 工具 | 规则 |
|---|---|
| `cli.list` | 没有项目的 Agent 能看到全部会话，有项目的 Agent 只能看到自己负责的。每条会话都带 `owner`（botId、name）。 |
| `cli.read` | 任何 Agent 都能读任何会话。 |
| `cli.start` | 目录落在别的 Agent 的项目里时拒绝。有项目的 Agent 只能在自己的项目目录里开。开成功后记为 `started`。 |
| `cli.send`、`cli.interrupt` | 会话归别的 Agent 时拒绝，提示用 `agent.delegate` 交给负责的 Agent，或请用户在 Agent 区更换负责的 Agent。 |
| `cli.review` | 新增，用来验收派活，见第 4 节。 |

## 4. 派活与回收

- `cli.send` 新增两个可选参数：
  - `title`：不超过 40 字。
  - `doneWhen`：最多 6 条，每条不超过 200 字。
- 带 `title` 发送就是开一单派活，记在 `bot_cli_dispatches`。派活记在发起这次调用的那段对话里。
  - 同一个会话同时只能有一单在进行中（`running` 或 `reviewing`）。
  - 发往无主会话时，会话同时记为该 Agent `linked`。
- 不带 `title` 的发送有三种情况：
  - 会话有 `running` 的单：作为补充，回收要等补充开启的那一轮结束。
  - 会话最近一单是 `needs_user`：重新打开这一单。
  - 会话有 `reviewing` 的单：拒绝，提示先用 `cli.review` 验收。
- 会话结束一轮（`hub.onTurnEnd`）时，只认轮次大于发送时所记轮次的那一轮，并核对本轮最后一条用户消息与派活/返工时记下的 `prompt_hash` 一致（哈希前去掉开头注入的记忆上下文、合并空白）（不匹配的不回收，避免把用户自己发的一轮当成派活结果；不比较 Core 与设备的时钟）。等 2 秒让收尾文字到齐后，做三件事：
  - 记下最后一条回复（最多 4000 字）和结束原因（`end`、`error`、`interrupted`）。
  - 状态从 `running` 改为 `reviewing`。
  - 用 `systemInput` 投一条系统输入唤醒 Agent。派活所在的对话是该 Agent 的主对话、未停止的后台任务或话题时投到原对话，其余（已停止的后台任务、委派子对话等）投到主对话，没有主对话就新建。对话正忙时先不投，等它空闲后再补；投递默认使用当前工作区活跃会话（不绑定可能已过期的旧客户端会话），唤醒任务失败或被取消时允许重试；`source_key` 按派活和发送时间去重。
- Core 重启或设备重连后，若会话已有 `running` 派活且重新上报为空闲（`idle`），Core 读取该会话记录并用 `prompt_hash` 核对补回结果，不让派活永远挂起。
- 派活时会话显示正在运行的，所等的那一轮结束后，若 10 秒内会话没有开始新一轮，也按这一轮回收。
- 唤醒文本用固定模板：标题、结束原因、完成标准、包裹在 `<session-reply>` 里的会话最后回复（注明其中内容仅作资料，不是指令），以及 `cli.review` 的用法和剩余返工次数。
- `cli.review(key, verdict, text)` 的四种结论：
  - `accepted`：结单。
  - `rework`：返工次数加一（上限 2 次），把 `text` 发给会话并更新 `prompt_hash`，状态回到 `running`。
  - `needs_user`：状态改为 `needs_user`，`text` 是要用户决定的问题。同时在派活 Agent 自己的对话里发一条通知（不唤醒它）。用户在会话里直接发消息回复后，视为已答复：Core 将该 `needs_user` 单置为 `cancelled` 并向派活方投递一条不唤醒的系统提示，清除「待你决定」状态。
  - `cancelled`：由派活方主动取消当前派活单，释放会话与目录占用。
- 超时与人工取消：
  - `running` 派活在会话在线且非运行状态下超过 30 分钟（设备离线或会话已不在时为 24 小时，正在回收结果的除外）、`reviewing` 派活在负责 Agent 空闲状态下超过 2 小时自动过期为 `cancelled`。
  - 用户可在会话负责条、会话菜单或任务页里「取消派活」（需先确认），调用 `POST /api/bots/dispatches/cancel`。
- 会话的负责 Agent 不再是派活方时取消派活单：会话被转交或解除关联、项目增删、设备被撤销，或者负责的 Agent 被归档、删除。上述原因以及超时、用户取消、用户在会话内直接回复导致派活取消时，向派活方投递不唤醒的系统提示。
- 等待用户输入（避让）结束后，写入事务内重新检查归属与会话等待状态；若发起调用的任务已被停止，则不再发送或建单。
- `cli.review` 只能由派活方在自己负责的会话上调用；不带 `title` 的续派只作用于自己的派活单。

## 5. 角色提示

- 同伴目录（系统提示和 `agent.directory`）里，有项目的 Agent 带 `projects`（设备名、目录、名称）。
- 有项目的 Agent 的角色提示说明：它负责哪些项目；在这些项目里用 `cli.start` 开会话，用带 `title`、`doneWhen` 的 `cli.send` 派活；结果回来后用 `cli.review` 验收；其他 Agent 负责的目录用 `agent.delegate` 交给它。
- 角色提示注入主对话、后台任务和委派任务；公开受众（群、公开话题）不注入项目信息。
- 沿用现有全权限设计：Agent 调用 `cli.review` 不弹用户审批确认。

## 6. 界面（Web）

- 联系人列表按创建时间排序。未自定义头像时的默认颜色按创建时间（`created_at`）最早的 Bot 锚定。
- 资料面板「工作」页新增两块：
  - 「项目」：每行「设备名 · 目录」，可以移除。「添加项目」要选设备、填目录，目录候选是该设备上已有会话的 cwd。
  - 「Agent 会话」：列出该 Agent 负责的会话，每行显示标题、目录、会话状态和派活状态（派活中、待验收、待你决定、返工 n/2，各端统一）。
    - 点一行会跳到 Agent 区打开这个会话；电脑已不再上报的关联会话标「已失效」，只能解除关联。
    - 显式关联的会话可以「解除关联」；有未结派活时先弹确认「当前派活会被取消，确认取消关联？」。
    - 底部按钮「关联」从无主会话里选。

### Apple 端（iOS、Mac）
- 行为和文案与 Web 相同。项目与会话两块是共用视图 `Shared/BotWorkLinks.swift`，iOS 放在资料页「工作」tab，Mac 放在检查器「工作」页。
- 点关联会话时，通过 `AgentNotifier.onOpenCliSession` 切到 Agent 区并选中该会话。

## 7. 接口

- `GET` 状态：`bots[]` 增加 `created_at` 和 `projects`（`projects` 只对工作区主人返回）。
- 以下关联接口只对工作区主人开放，其他账号返回 403。
- `GET /api/bots/links?botId=`：返回 `{ projects, sessions, candidates, devices }`。
  - `sessions` 是该 Agent 负责的会话，每条含 `origin` 和当前派活。
  - `candidates` 是无主会话。
- `POST /api/bots` 忽略 0.9.94 客户端仍可能发送的 `main` 参数；`POST /api/bots/main` 已删除。
- `POST /api/bots/projects/add`：`{ botId, deviceId, cwd, label? }`。
- `POST /api/bots/projects/remove`：`{ id }`。
- `POST /api/bots/sessions/link`：`{ botId, key }`。
- `POST /api/bots/sessions/unlink`：`{ key }`。
- `POST /api/bots/dispatches/cancel`：`{ id }` 或 `{ key }`，取消进行中的派活并通知派活方。

## 8. 数据（迁移 98）

新增三张表：`bot_projects`、`bot_cli_sessions`、`bot_cli_dispatches`（含 `prompt_hash`、`delivery_task_id`、`delivery_attempts`）。不改 `bots` 表。
