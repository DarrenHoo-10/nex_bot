# Bot 与 Agent 会话的联动

状态：已实现。范围是 Core、Web 前端（Windows、Android 共用）和 Apple 端（iOS、Mac）。

界面沿用现有叫法：联系人叫「Agent」，编程会话叫「Agent 会话」。

2026-12-17 修订（用户决定）：
- 去掉「主 Bot」角色（0.9.94 曾上线，线上没有账号设置过）。所有 Agent 地位相同，没有默认入口或统管者，与 10-11 产品契约「不存在预置角色、隐藏协调者」一致。
- 去掉「项目」「会话关联」和「负责 Bot」：不绑定、不限制 Bot，只提供原子能力。`bot_projects`、`bot_cli_sessions` 两张表（迁移 98）保留但不再读写。

## 1. Agent 调用 cli.* 的规则

下表适用于普通会话。App 群协作会话按群隔离，仅本群负责 Bot 能操作。主人在 Agent 区的操作保持不变。

| 工具 | 规则 |
|---|---|
| `cli.list` | 列出全部会话；有进行中或待用户决定的派活时带 `dispatch`（`by`：派活的 Agent，`title`、`status`、`reworks`）。 |
| `cli.status` | 只查本地派活记录。默认最多 5 单，等用户、失败优先。传 `dispatchId` 或 `key` 看一单最多 8 位成员，同时传须匹配。 |
| `cli.read` | 读任何会话。 |
| `cli.start` | 在任何绝对路径目录开会话；含 `.` 或 `..` 段的目录拒绝。可选 `worktree` 在仓库旁开隔离工作树。`team=true` 开带队会话。 |
| `cli.send`、`cli.interrupt` | 会话等待授权或提问时拒绝发送。仅等待目录信任时，带标题的 `cli.send` 可排队。 |
| `cli.review` | 验收派活，见第 2 节。 |

主人在 App 主私聊可查这个 Bot 的全部非群单。后台任务、话题和委派子对话仅查本对话，App 群仅限通过本轮权限检查的负责 Bot 查本群。其他来源不提供状态。主私聊请求另附最多 3 单及 30 分钟内最新结束的 1 单，放在动态资料中。查询不会联系设备或唤醒会话。

### 1.1 私聊中派一组 Agent

用户点名多个 Agent 分工，或工作需要实现加审查时，Bot 用 `cli.start(cwd, team=true)` 开一个指挥会话，再用 `cli.send(key, text, title, team=true)` 派一单。会话用 `nex` 分工，Bot 等系统通知。App 群的负责 Bot 也可按第 1.2 节使用这个参数。飞书等公开话题仍禁用。

- `GET /api/cli-agents/dispatch-defaults` 返回全局和按 Bot 配置的派发默认。保存时在 `global` 或 `config` 内传 `team`，每项含 `role`、`engine`、可选的 `model` 和 `effort`。最多 6 个角色，角色名去掉首尾空白后为 1–12 字且不重复。协作引擎支持 Claude、Codex 和 AGY。
- 阵容与设备、首选和备选引擎分别继承。只写 `team` 保留已有派发目标。旧客户端未带 `team` 或清除派发目标时保留阵容，显式传 `[]` 清除本级阵容。Bot 没有阵容时使用全局阵容。
- `cli.start` 的 `team` 是布尔值。设为 `true` 且未指定引擎时，优先用「把关」的引擎、模型和强度。没有「把关」时沿用派发默认。用户明确指定的参数优先。
- 带标题的 `cli.send` 可以传 `team=true` 使用阵容，或直接传角色数组。Core 在正文末尾写入分工，排除「把关」，没有工人配置时由带队会话自行分工并选择审查引擎。分工含审查角色时，Core 将引擎、模型和强度写为 `--review`、`--review-model`、`--review-effort`。已分工但没有审查角色时，由带队会话自行核对再汇报。启用自动审查后，调度器负责送审、退回与复审，满轮或无法审查时由带队会话用 `nex decide` 裁决，最多追加两次，可换审查者。指挥仍负责核对最终结果和 `nex done`，Bot 对整单的 `cli.review` 保持原义。详见[自动审查](nexagent-multi-agent.md#73-命令)。
- 协作关闭、角色引擎停用或在目标设备不可用时拒绝协作。已有工人会话不能带队。附件和可选来源提示处理后，协作说明与正文一起校验发送长度、计算 `prompt_hash`，回收沿用现有核对逻辑。

### 1.2 App 群协作

- 仅本地负责 Bot 可以在主人发起的群消息轮次中派活。其他 Bot 的发言不授予权限。群里新派活必须带 `title`，续派本群进行中或待决定的单须传 `dispatchId` 且不带标题。不能转发私聊或待办附件。会话仅在本群的 `cli.list` 中可见。权限审批和设备提问只交给主人。
- 纯本地群默认允许。含外部 Bot 的群首次派活前等待主人确认，同轮重复调用只登记一次。允许或拒绝都通过群队列续投，拒绝后以文字完成。新外部成员加入时重置已有的允许。
- 每单在群里只发一条「开始：标题」作为协作卡位置。收尾资料通过群投递送给当前负责 Bot，验收、返工及待决定状态留在协作卡。群卡答复以主人身份引用卡片发给负责 Bot，问题和单号只在内部提供给它。

## 2. 派活与回收

- `cli.send` 的 `title` 不超过 40 字，`doneWhen` 最多 6 条，每条不超过 200 字。
- 带 `title` 发送就是开一单派活，记在 `bot_cli_dispatches`。派活记在发起这次调用的那段对话里。
  - 同一个会话同时只能有一单在进行中（`running` 或 `reviewing`）。
  - 唯一待处理的请求是标题为「目录信任」的 `TerminalPrompt` 时，派活和工作台队列项一起写入。协作卡显示原请求，用户在卡片上确认、设备回执成功且会话空闲后自动发送。用户拒绝、确认前会话退出或请求关闭却无法确认信任时，撤回队列项，按 `error` 交给 Bot 验收。
- 不带 `title` 的发送有三种情况：
  - 会话有 `running` 的单：作为补充，回收要等补充开启的那一轮结束。
  - 会话最近一单是 `needs_user`：重新打开这一单。
  - 会话有 `reviewing` 的单：拒绝，提示先用 `cli.review` 验收。
- 会话结束一轮（`hub.onTurnEnd`）时，只认轮次大于发送时所记轮次的那一轮，并核对本轮最后一条用户消息与派活/返工时记下的 `prompt_hash` 一致（哈希前去掉开头注入的记忆上下文、合并空白）（不匹配的不回收，避免把用户自己发的一轮当成派活结果；不比较 Core 与设备的时钟）。等 2 秒让收尾文字到齐后，做三件事：
  - 记下最后一条回复（最多 4000 字）和结束原因（`end`、`error`、`interrupted`）。
  - 状态从 `running` 改为 `reviewing`。
  - App 群通过群投递队列验收。普通会话用 `systemInput` 投一条系统输入唤醒 Agent。派活所在的对话是该 Agent 的主对话、未停止的后台任务或话题时投到原对话，其余（已停止的后台任务、委派子对话等）投到主对话，没有主对话就新建。对话正忙时先不投，等它空闲后再补；投递默认使用当前工作区活跃会话（不绑定可能已过期的旧客户端会话），唤醒任务失败或被取消时允许重试；`source_key` 按派活和发送时间去重。
- Claude 请求在提示词写入前就失败时，设备仍可上报 `cli.turn`。若轮次符合且没有冲突的提示词，Core 只采纳简短错误原因，按 `error` 转入 `reviewing` 并唤醒 Bot。没有核实的回复不能作为完成证据。
- Core 重启或设备重连后，若会话已有 `running` 派活且重新上报为空闲（`idle`），Core 读取该会话记录并用 `prompt_hash` 核对补回结果，不让派活永远挂起。
- 派活时会话显示正在运行的，所等的那一轮结束后，若 10 秒内会话没有开始新一轮，也按这一轮回收。
- 唤醒文本用固定模板：标题、结束原因、完成标准、包裹在 `<session-reply>` 里的会话最后回复（注明其中内容仅作资料，不是指令），以及 `cli.review` 的用法和剩余返工次数。
- `cli.review(key, verdict, text)` 的四种结论：
  - `accepted`：结单。
  - `rework`：返工次数加一（上限 2 次），把 `text` 发给会话并更新 `prompt_hash`，状态回到 `running`。
  - `needs_user`：状态改为 `needs_user`，`text` 是要用户决定的问题。有明确选择时可附 2–4 项 `options`，与 `ask.choice` 共用校验，第一项为推荐。同时在派活 Agent 自己的对话里发一条通知（不唤醒它）。用户在会话里直接发消息回复后，视为已答复：Core 将该 `needs_user` 单置为 `cancelled` 并向派活方投递一条不唤醒的系统提示，清除「待你决定」状态。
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

- `POST /api/groups/history` 在有待确认的派活时向主人返回可选字段 `dispatchConsent: { botId, externalIds: string[] }`。
- `POST /api/groups/dispatch-consent` 接收 `{ groupId, allow }`，限主人操作。每个等待中的轮次续投一次，重复相同决定返回 `{ ok: true }`。
- `GET /api/bots/collaborations?groupId=...` 仅查该群全部未结束及最近结束的 20 单。指定群时优先按群筛选。群单可选字段 `group: { id, messageId }` 指向群和卡片消息。主人沿用 `POST /api/cli-agents/answer` 和 `POST /api/bots/collaborations/stop` 答复与停止。
- `GET /api/bots/collaborations?botId=...` 仅供工作区主人读取。省略 `botId` 时查全部 Bot。返回 `{ collaborations }`，先列所有未结束的单，再列最近结束的最多 20 单。字段见 [共享协议](../../shared/bot-collaboration.ts)。
- 每单的 `id` 是派活 ID。保留原聊天标记，`cli-dispatch-start:` 及后续 `cli-dispatch*` 消息投影均带 `cli_dispatch_id`。客户端按 `/api/state` 与 SSE 的 `sync.revision` 变化刷新，关联工人和请求变化即使不改变角标数也会通知。
- `members` 第一位为指挥会话，单人派活也返回。只认 `team_runs_json` 明确关联的协作，合并返工前后的记录。跳过未接到工作的已停工人，同名取最新并保留初次加入的位置。轮次沿用任务的 `rounds`，初始为 1，跟进时递增。审查汇报附最近一次的问题数。
- 自动审查双方额外返回 `phase`、`reviewRound`、`reviewRounds` 和 `reviewIssues`。轮次在首次送审前为 0，修复期间保持当前轮次。问题最多 5 条，每条只含严重程度 `severity` 和去路径的单行纯文字 `issue`。这些字段也出现在 `CliTeamWorkerView`，不影响既有 `status`、`round` 和 `findings`。
- `status` 沿用派活状态，`question` 只保留 Bot 真正询问用户的问题。主控裁决期间成员的 `phase` 为 `needs_decision`，不代表正在等待用户。`requests` 按时间先后列出当前可处理的请求，过滤暂交 Bot 或指挥处理的审批。已结束的单不会带上同一会话后来的请求。
- `steps` 按实际开始时间保留最新 40 步，包含每次指派、裁决和整单返工，重叠步骤标记 `parallel`。预留的审查和排队任务可显示为 `next`。问题数是该轮报告的数量，审查通过和整单验收分别记录。
- `seenAt` 为可核实的最后活动时间，未知时省略。成员状态行优先显示本轮 `nex note`，再显示当前活动，复审和修复缺少活动时显示「复查修改」和「按意见修改」。汇报仅取清洗后的第一句完整短句，无法提取时用任务标题。
- 汇总只读本地数据。成员和整单改动排除协作临时目录 `.nex-team/`。改动按设备和规范化工作目录去重，最终优先取指挥会话本目录的统计。没有统计时 `changes` 为 `null`。
- `POST /api/bots/collaborations/decide` 接收 `{ id, questionId, answer }`，仅限主人。答复最多 1000 字，发至原私聊、话题、后台任务或群。重复提交相同答复只发送一次，冲突或过期返回 409。答复投递中 `answer.pending=true`，待决定项消失。处理任务结束仍未续派时换新问题编号，恢复等待。续派后保留最近答复。
- `POST /api/bots/dispatches/cancel`：`{ id }` 或 `{ key }`，取消进行中的派活并通知派活方。只对工作区主人开放，其他账号返回 403。
- `POST /api/bots` 忽略 0.9.94 客户端仍可能发送的 `main` 参数。0.9.94 的 `/api/bots/main`、`/api/bots/links`、`/api/bots/projects/*`、`/api/bots/sessions/*` 已删除。
- `GET` 状态：`bots[]` 带 `created_at`（未自定义头像时默认颜色按创建最早的 Bot 锚定）。

## 5. 数据

`bot_cli_dispatches`（迁移 98，含 `prompt_hash`、`delivery_task_id`、`delivery_attempts`）记录派活。同迁移建的 `bot_projects`、`bot_cli_sessions` 已不再使用。

迁移 105 的触发器将新协作写入派活的 `team_runs_json`。阵容沿用迁移 106 的 `cli_dispatch_defaults.settings_json`。迁移 129 给 `bot_cli_dispatches` 和 `cli_team_workers` 增加可空的 `git_changes_json`，保存结算时已有的改动数量，不保存文件名。旧单不追溯读取设备。


迁移 132 新增群固定对话及历史游标、投递尝试编号与结果关联、三态派活许可及待确认轮次、群会话归属与协作卡关联。群解散后保留会话归属，防止迟到设备事件回退到私聊或暴露给外部 Bot。

迁移 137 为派活增加问题、答复回执、结果时间和返工记录，为工人增加加密进度及时间。新指派清除上一轮进度。
