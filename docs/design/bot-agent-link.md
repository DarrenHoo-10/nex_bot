# Bot 与 Agent 会话的联动

状态：已实现。范围是 Core、Web 前端（Windows、Android 共用）和 Apple 端（iOS、Mac）。

界面沿用现有叫法：联系人叫「Agent」，编程会话叫「Agent 会话」。

2026-12-17 修订（用户决定）：
- 去掉「主 Bot」角色（0.9.94 曾上线，线上没有账号设置过）。所有 Agent 地位相同，没有默认入口或统管者，与 10-11 产品契约「不存在预置角色、隐藏协调者」一致。
- 去掉「项目」「会话关联」和「负责 Bot」：不绑定、不限制 Bot，只提供原子能力。`bot_projects`、`bot_cli_sessions` 两张表（迁移 98）保留但不再读写。

## 1. Agent 调用 cli.* 的规则

任何 Agent 都能操作任何会话，用户在 Agent 区的操作也不受限制。

| 工具 | 规则 |
|---|---|
| `cli.list` | 列出全部会话；有进行中或待用户决定的派活时带 `dispatch`（`by`：派活的 Agent，`title`、`status`、`reworks`）。 |
| `cli.read` | 读任何会话。 |
| `cli.start` | 在任何绝对路径目录开会话；含 `.` 或 `..` 段的目录拒绝。可选 `worktree` 在仓库旁开隔离工作树。 |
| `cli.send`、`cli.interrupt` | 发往任何会话；会话在等用户处理授权或提问时拒绝。 |
| `cli.review` | 验收派活，见第 2 节。 |

## 2. 派活与回收

- `cli.send` 新增两个可选参数：
  - `title`：不超过 40 字。
  - `doneWhen`：最多 6 条，每条不超过 200 字。
- 带 `title` 发送就是开一单派活，记在 `bot_cli_dispatches`。派活记在发起这次调用的那段对话里。
  - 同一个会话同时只能有一单在进行中（`running` 或 `reviewing`）。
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
  - `cancelled`：由派活方主动取消当前派活单，释放会话。
- 超时与人工取消：
  - `running` 派活在会话在线且非运行状态下超过 30 分钟（设备离线或会话已不在时为 24 小时，正在回收结果的除外）、`reviewing` 派活在派活 Agent 空闲状态下超过 2 小时自动过期为 `cancelled`。
  - 用户可在会话顶部的派活条、会话菜单或任务页里「取消派活」（需先确认），调用 `POST /api/bots/dispatches/cancel`。
- 设备被撤销、派活 Agent 被归档或删除时取消派活单。上述原因以及超时、用户取消、用户在会话内直接回复导致派活取消时，向派活方投递不唤醒的系统提示。
- 等待用户输入（避让）结束后，写入事务内重新检查会话等待状态和同会话的进行中派活；若发起调用的任务已被停止，则不再发送或建单。
- `cli.review` 只能由派活方调用；不带 `title` 的续派只作用于自己的派活单。

## 3. 界面

- 会话顶部的派活条：只在会话有进行中、待验收或待你决定的派活时出现，显示派活的 Agent、标题、完成标准、待你决定的问题与「去回复」，以及「取消派活」（先确认）。
- 会话行菜单：有派活时提供「取消派活」。
- 任务页列出派活和多 Agent 协作；速览显示派活信息。
- Apple 端（iOS、Mac）行为和文案与 Web 相同。

## 4. 接口

- `POST /api/bots/dispatches/cancel`：`{ id }` 或 `{ key }`，取消进行中的派活并通知派活方。只对工作区主人开放，其他账号返回 403。
- `POST /api/bots` 忽略 0.9.94 客户端仍可能发送的 `main` 参数。0.9.94 的 `/api/bots/main`、`/api/bots/links`、`/api/bots/projects/*`、`/api/bots/sessions/*` 已删除。
- `GET` 状态：`bots[]` 带 `created_at`（未自定义头像时默认颜色按创建最早的 Bot 锚定）。

## 5. 数据（迁移 98）

`bot_cli_dispatches`（含 `prompt_hash`、`delivery_task_id`、`delivery_attempts`）记录派活。同迁移建的 `bot_projects`、`bot_cli_sessions` 已不再使用。
