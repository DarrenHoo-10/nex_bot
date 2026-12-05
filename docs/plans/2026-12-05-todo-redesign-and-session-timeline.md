# 待办改版与 NexAgent 会话时间线：技术方案

设计依据：2026-12-04 至 12-05 逐轮确认的可交互原型（`release/todo-prototype/`，不进仓库，仅作界面参照）。本文写到表、函数和测试一级。文中行号以提交 `e564e0c5` 为准。

两部分互不依赖，分三期交付：

1. 待办改版（NexBot）
2. 会话时间线：活动时段和轮次记录，不调用模型
3. 会话摘要：以会话为单位，用单独配置的小模型生成，选了模型才开启

## 0. 已确认的决定

已确认（2026-12-05）：

| # | 问题 | 结论 |
| --- | --- | --- |
| 1 | 库里已有的空日期待办（`due_date=''`）怎么处理 | 保持 2026-11-01 的规则：读出时算今天，不改写数据。只有用户新选的「无日期」进收件箱 |
| 2 | 新页面叫什么 | 叫「时间线」。Apple 统计页已有一个「总览」标签（`AgentStatsView.swift:13`），避免重名 |
| 3 | AI 摘要摘什么 | 以**会话**为单位：这个会话在做什么、做到哪、正在做什么、下一步。不再给每一轮单独生成摘要 |
| 4 | 用什么模型 | 在设置 → 模型里单独配置「会话摘要模型」，与翻译模型并列，一般选便宜的小模型 |
| 5 | 开关放哪 | 选了摘要模型就开启，选「不使用」就关闭，与翻译模型一致。时间线顶部只显示状态，点它跳到设置 |
| 6 | 会话摘要显示在哪 | 三处：时间线里展开一行时，在顶部显示；会话详情的信息卡新增「会话摘要」；时间线上鼠标停在会话名称时，以提示框显示。会话摘要必须持久化。摘要存在 Core 数据库的 `cli_agent_summaries` 表里，三处显示都读同一份，查看时不临时生成；Core 重启或换一台设备看，结果都一样。 |
| 7 | 时间线每一段的短标题是否也用模型 | 不用。依次取：这一轮完成的计划步骤；没有就取用户这一轮的提问；再没有就取最后回复 |
| 8 | 点时间线上的一段 | 先打开对应会话；定位到具体那一轮放到后续 |
| 9 | 旧设备 | 轮次记录由设备端生成，要随客户端发版。设备没升级时，时间线只画活动时段，没有文字 |

## 1. 改动总览

| 期 | 层 | 文件 | 改动 |
| --- | --- | --- | --- |
| 一 | 存储 | `store.ts`、`todo-schema.ts` | 迁移 70：`todos.undated` 列、`user_preferences` 表 |
| 一 | 领域 | `todos.ts` | 无日期规则、计数摘要、每日面板 |
| 一 | 工具 | `tool-fields.ts`、`tool-catalog.ts` | `todo.save` 的 `date` 可以传 `null` |
| 一 | 接口 | `index.ts`、`agents.ts` | `state.todoSummary`、`POST /api/todos/daily-panel`、消息上的待办卡片字段 |
| 一 | Web | `src/personal/todo/*`、`ContactSidebar.tsx`、`AgentDesktop.tsx`、`pickers.tsx` | 见 2.7 |
| 一 | Apple | `TodosView.swift`、`ContactsList.swift`、`ContactsView.swift`、`InspectorView.swift`、`AgentDetailView.swift`、NexClientKit | 见 2.8 |
| 二 | 存储 | `cli-agents/schema.ts`、`store.ts` | 迁移 71：`cli_agent_spans`；迁移 72：`cli_agent_turns` |
| 二 | Core | `cli-agents/hub.ts`、新增 `cli-agents/timeline.ts` | 记录状态变化、接收轮次记录、拼装时间线 |
| 二 | 设备 | 新增 `cli-agents-node/turn-ledger.ts`；`bridge.ts` | 从对话记录生成轮次记录，发 `cli.turns` |
| 二 | 协议 | `shared/cli-agents.ts` | `cli.turns` 消息、能力协商 |
| 二 | 接口 | `cli-agents/routes.ts` | `GET /api/cli-agents/timeline` |
| 二 | Web | 新增 `src/personal/cli-agents/timeline/*`；`SessionList.tsx`、`CliAgentsWorkspace.tsx` | 见 3.6 |
| 二 | Apple | 新增 `Shared/AgentTimelineView.swift`；NexClientKit | 见 3.7 |
| 三 | 存储 | `cli-agents/schema.ts`、`store.ts` | 迁移 73 建摘要设置和会话摘要表，74 保存失败批次与重试时间，75 分开记录解析失败与临时失败 |
| 三 | Core | 新增 `cli-agents/session-summary.ts`；`index.ts`、`routes.ts`、`assistant-model.ts` | 增量生成会话摘要、模型设置接口、成本控制 |
| 三 | Web | 新增 `SummarySettings.tsx`；`panels.tsx`、`SessionInfoCard.tsx`、时间线 | 设置 → 模型、会话详情、时间线展开行 |
| 三 | Apple | 新增 `Shared/SummaryModelSection.swift`；`SettingsModelPane.swift`、`SettingsModelView.swift`、`AgentWorkbenchInspector.swift`、时间线 | 同 Web |

## 2. 待办改版（第一期）

### 2.1 迁移 70

在 `store.ts` 迁移 69 之后追加，写法同迁移 69（`store.ts:730-737`）。合并时如果主线已经占了 70，就顺延。

```sql
-- 收件箱标记。用加列而不是改 due_date 可空：due_date 是 NOT NULL，改成可空要重建表，
-- 加列不需要。存储上仍是 due_date=''，靠 undated 区分。
ALTER TABLE todos ADD COLUMN undated INTEGER NOT NULL DEFAULT 0 CHECK(undated IN (0,1));

-- 账号级偏好。每个账号一个 Core 数据库（docs/verification/account-workspaces.md），
-- 所以这张表天然按账号隔离，各设备共享。
CREATE TABLE user_preferences (
 key TEXT PRIMARY KEY, value_json TEXT NOT NULL,
 version INTEGER NOT NULL DEFAULT 1, updated_at INTEGER NOT NULL
) STRICT;
-- 写入时提示客户端刷新状态，事件不带任何内容（同 todo-schema.ts:25）
CREATE TRIGGER sync_user_preferences_INSERT AFTER INSERT ON user_preferences BEGIN INSERT INTO sync_events(kind,created_at) VALUES('state',CAST(unixepoch('subsec')*1000 AS INTEGER)); END;
CREATE TRIGGER sync_user_preferences_UPDATE AFTER UPDATE ON user_preferences BEGIN INSERT INTO sync_events(kind,created_at) VALUES('state',CAST(unixepoch('subsec')*1000 AS INTEGER)); END;
```

### 2.2 日期规则

原则：不改变任何旧客户端的现有行为。

| 传入的 `date` | 新建 | 修改有日期的待办 | 修改收件箱里的待办 |
| --- | --- | --- | --- |
| 省略或 `""` | 今天（同现在） | `""` 改成今天（同现在）；省略则不变 | 留在收件箱 |
| `null` | 进收件箱 | 移到收件箱 | 留在收件箱 |
| `YYYY-MM-DD` | 该日期 | 该日期 | 移出收件箱 |

- **`save()`**（`todos.ts:154-240`）：在第 158 行的 `optionalText` 之前判断 `data.date === null`。收件箱写入 `due_date=''`、`undated=1`；其他情况写入 `undated=0`。
- **`view()`**（`todos.ts:72`）：`undated=1` 返回 `date: ""`。旧数据（`due_date=''`、`undated=0`）照旧返回今天。
- **线上类型不变**：`TodoItem.date` 仍是字符串（`shared/personal-todos.ts:11`）。Apple 把 `date` 解码为非可选 `String`（`Todos.swift:13`），不能返回 `null`。
- **旧 Apple 客户端兼容**：
  - 收件箱待办返回 `""`，会自然出现在旧版的「未安排」里（`TodosView.swift:66-67, 210-218`）。
  - 旧版编辑收件箱待办时发 `""`，按上表仍留在收件箱。
  - 旧版「清除日期」发 `""`，仍按原规则变成今天。
- **模型工具**：
  - `tool-fields.ts:9` 改为 `date: Type.Optional(Type.Union([Type.String(), Type.Null()]))`。
  - `todos.ts:142` 合并时保留 `null`。
  - `tool-catalog.ts:21-23` 的说明改为「date 省略为当天；传 null 表示不设日期，放进收件箱」。
  - 改完要确认 `tool-catalog.test.ts:92-103` 的两条 token 上限仍然满足：常驻说明 800，broker 声明 1400。

### 2.3 计数摘要 `state.todoSummary`

新增 `TodoModule.summary()`，一条 SQL 算出下面的结构，只有数字，不含任何文字：

```ts
{
  date: "2026-12-05",   // Asia/Shanghai 的今天，客户端统一用它判断"今天"和"已过期"
  rev: 1874598320491,   // 待办、事件和关联任务的数字指纹，仅用于比较是否相等
  overdue: 2,           // 未完成、不是待验收、有日期且早于今天
  dueToday: 3,          // 未完成、不是待验收、日期是今天（含 due_date='' 且 undated=0 的旧数据）
  review: 1,            // 待验收
  total: 6,             // 三项相加
  attention: true,      // 有过期或待验收
  dailyPanel: true,     // 见 2.4
  dailyPanelEnabled: true, // 账号开关；即使今天已展示或没有待办，设置页也能读到
}
```

- **放进状态**：加在 `stateBody`（`index.ts:404-456`）里，挨着 `cliAgents`（`:449`）。
- **只给主人**：`/api/todos` 和状态摘要都只对主人开放。状态路由把已鉴权的 `session` 传给 `stateBody`，仅在 `session.user_id === store.owner` 时加入 `todoSummary`。
- `rev` 的输入包括当前账号所有待办（含软删除）的版本之和、这些待办的最大事件 ID，以及未删除待办关联的任务。任务按 ID 排序，每项包含 ID、状态、版本、结果摘要长度（NULL 取 -1）和是否已遗忘。对这三组数据的 JSON 计算 SHA-1，取前 13 位十六进制转为整数。Web 和 Apple 按账号、摘要日期和指纹是否相等判断是否重读。旧 Core 缺少 `rev` 时回退到工作区游标。没有 `todoSummary` 的 Core 隐藏收件箱和「无日期」。
- **跨过午夜**：Web 和 Apple 在上海零点后 3 秒刷新状态。若 Core 日期仍未推进，每隔 30 秒重试，最多重试 3 次。
- **时区统一**：Web 的待办页现在用本地时间算「今天」（`TodoWorkspace.tsx:50-54`、`calendar-model.ts:1-2`），改为用 `todoSummary.date`。

### 2.4 每日面板

- **偏好**：`user_preferences` 里存 `todo.dailyPanel = {enabled, shownOn}`，没有这条记录时视为开启。
- **何时该弹**：`enabled`、`shownOn` 不是今天、且 `total > 0` 三个条件同时满足时，`dailyPanel` 为 true。
- **接口** `POST /api/todos/daily-panel {action: "shown" | "enable" | "disable"}`，只对主人开放：
  - 客户端一显示面板就发 `shown`，这样其他设备收到更新后的状态时就不会再弹。
  - 两台设备几乎同时打开，可能各弹一次，可以接受。
- **面板内容**：客户端拉 `/api/todos`，按 `todoSummary.date` 分成已过期、今天、待验收三组。界面按原型做。
- **开关**放两处：面板底部的「每天首次打开时显示」，以及设置页账号分类（`panels.tsx:72-76`）。Apple 对应位置也加。

### 2.5 助手自己的待办

- **Web**：
  - 在检查器「工作」页签（`AgentDesktop.tsx:1359-1435`）的「后台任务」（`:1374`）前加「待办」分组。
  - 数据：打开检查器时拉 `/api/todos`，筛出 `owner === bot.id` 且未完成的项。列表按 2.3 的版本规则刷新。
  - 动作全部复用现有接口：
    - 验收：`todos/action complete`
    - 修改：`todos/action start` 带 `feedback`，复用 `AgentDesktop.tsx:1103` 的对话框
    - 交给 AI：`start`
    - 停止：`stop`
    - 新建：`todos/save`，`owner` 为该助手，日期为今天
- **抽出共用逻辑**：把 `TodoWorkspace` 里的 `perform`/`action` 抽到 `src/personal/todo/todo-api.ts`。检查器、每日面板、对话卡片共用。

### 2.6 对话里的待办卡片

- **服务端**：在 `projectMessages`（`agents.ts:716-767`）里，对执行成功的 `todo.save`/`todo.delete` 做两件事：
  - 步骤摘要显示待办标题。现在显示的是 `target_id`，也就是助手的 id（`:722`）。
  - 在消息上挂 `todo: {id, action}`，写法同密钥卡片、后台任务卡片（`:704-715`）。
  - 同一条回复操作多个待办时，`todos` 数组按最后操作的顺序列出每个待办，`todo` 指向最后一个。操作值为 `save` 或 `delete`。
- **Web**：`AgentMessage`（`AgentDesktop.tsx:1458-1497`）在后台任务卡片之后渲染 `TodoCard`。
  - 卡片按 id 从共用的待办缓存里取**当前**状态，不使用消息里的旧快照。
  - 卡片上可以勾选完成、验收、打开到待办页。

### 2.7 Web 改动清单

| 文件 | 改动 |
| --- | --- |
| `ContactSidebar.tsx:67` | 待办入口右侧显示数字：平时灰色；`attention` 时用实心角标（样式同 `contact-unread`，`theme.css:409`）。收起时只在 `attention` 时在图标上显示角标 |
| `TodoWorkspace.tsx` | 今天的日视图顶部固定「已过期」分组，带「改到今天」和「全部改到今天」；把失效的「未安排」托盘（`:816-831`）改成「收件箱」，日、周、月三种视图都显示；快速添加旁边加日期胶囊 |
| `pickers.tsx:203-381` | 待办里的日期选择器加「无日期」，返回 `null`。现在待办都传了 `clearable={false}`（`TodoWorkspace.tsx:543, 926, 1225`） |
| `AgentDesktop.tsx` | 检查器「待办」分组、对话卡片、每日面板浮层、零点定时刷新 |
| `HomePage.tsx:35` | 宣传文案加上收件箱 |

「全部改到今天」直接在客户端逐条保存可以改期的待办，每条都带版本号。单项保存失败时继续处理后续项；遇到版本冲突（409）时停止并重新加载。结束后汇总成功和未能修改的数量。

### 2.8 Apple 改动清单

| 文件 | 改动 |
| --- | --- |
| `Workspace.swift:97-199` | 照 `CliAgentsSummary` 的写法解码 `todoSummary` |
| `ContactsList.swift:295-331`（调用处 `:40-42`） | `TodosRailButton` 加计数和 `attention` 参数；角标样式照 `:139-146` 和 `:164-171` |
| `ContactsView.swift:90-94` | iOS 的待办行加角标 |
| `TodosView.swift` | 日视图（`:445-467`）是今天时顶部显示已过期分组，「改到今天」走 `savePatched`（`:848-860`）；「未安排」改名「收件箱」（`:210-227`）；编辑器的日期开关改成「无日期」，发送 `null`（`:912-922`、`:1087-1089`） |
| `Todos.swift`、`Endpoints.swift`、`WorkspaceActions.swift` | 把待办的网络请求从 `TodosView.swift:820-867` 移进 NexClientKit；保存请求的 `date` 允许为 `nil` |
| `InspectorView.swift:120-172`、`AgentDetailView.swift:147-190` | 加「待办」分组。`TodoDetailsPane`（`:969`）目前是 `private`，需要放开或单独拆出来 |
| `MainView.swift`、`ConnectedView.swift` | 每日面板：Mac 用 sheet，iOS 用 sheet |
| 消息视图（`JobViews.swift` 旁） | 新增 `TodoCardView` |

### 2.9 测试

CI 跑的核心路径包括 `server/personal-os`、`src/personal`、`shared`，所以新测试都放在这些目录里。

- **`todos.test.ts`**：
  - `:105-125` 和 `:198` 的默认日期断言**全部保持不变**，因为新规则不改变旧行为。
  - 新增：`null` 进收件箱；收件箱待办收到 `""` 仍留在收件箱；收件箱改日期后移出；有日期的待办改 `null` 后进收件箱；`view` 对收件箱返回 `""`；摘要计数（旧空日期算今天、收件箱不计入、待验收计入、上海零点边界）；每日面板的 `shown`/`disable` 和 `dailyPanel` 计算；工具 `todo.save` 传 `null`。
- **`tool-catalog.test.ts`**：token 上限照常检查。
- **`calendar-model.test.ts`**：新增「已过期分组」纯函数的测试。
- **`AgentDesktop.input.test.ts`**：照 `:601-615` 的写法，覆盖检查器里待办的验收和修改。
- **Apple**：`TodosTests` 新增收件箱编码为 `nil`，「默认今天」那条断言（`:5-8`）不变；`ProtocolTests` 新增 `todoSummary` 解码。

## 3. 会话时间线（第二、三期）

### 3.1 为什么需要新的数据层

调研结论，每条都核对过代码：

- **Core 持续收到的只有会话元数据**：状态、`lastActivityAt`、标题等（`bridge.ts:874-880`、`hub.ts:655-730`）。对话条目只有在浏览器订阅了某个会话时才会传上来（`hub.ts:1555-1579`）。缓存每个会话只留 300 条，而且经常整体重置（`hub.ts:776-788`）。
- **「一轮结束」信号只覆盖一部分会话**：`cli.turn` 只对 NexBot 自己启动的会话发送（`hooks.ts:645-650`、`bridge.ts:889-965`），而且只有结束时间。显式的轮次条目只有 Codex 有（`items.ts:713-723`）。
- **没有任何历史表**：不记录状态何时变化，也不记录每一轮的情况。`cli_agent_requests` 没有关闭时间。
- **服务端不解析计划，也不识别 git 提交**。计划清单只在客户端解析（`session-activity.ts:112-130`），而线上的工具输入已被截到 2 KiB（`items.ts:236-271`）。

所以拆成三层：

| 层 | 来源 | 覆盖 | 内容 |
| --- | --- | --- | --- |
| 活动时段 | Core 记录状态变化 | 所有会话 | 只有时间，没有文字 |
| 轮次记录 | 设备读对话记录生成 | 设备读得到记录的会话（含用户自己终端和桌面应用里的会话） | 计划步骤、提交和推送、最后回复摘录 |
| 会话摘要 | Core 用单独配置的小模型生成 | 有轮次记录的会话 | 目标、进展、正在做什么、下一步 |

### 3.2 活动时段（迁移 71）

```sql
CREATE TABLE cli_agent_spans (
 id INTEGER PRIMARY KEY,
 session_key TEXT NOT NULL REFERENCES cli_agent_sessions(key) ON DELETE CASCADE,
 state TEXT NOT NULL CHECK(state IN ('running','waiting')),
 started_at INTEGER NOT NULL, ended_at INTEGER
) STRICT;
CREATE INDEX cli_agent_spans_time ON cli_agent_spans(started_at);
CREATE INDEX cli_agent_spans_open ON cli_agent_spans(session_key) WHERE ended_at IS NULL;
```

- **何时开始、何时结束一段**：在 `onSessions` 的事务里（`hub.ts:695-706`）比较 `previous.state` 和 `values.state`。状态一变，就把未结束的时段收尾为 Core 当前时间；新状态如果是 `running` 或 `waiting`，就新开一段。
  - 时间用 Core 的时钟，避免设备时钟偏差。
  - 设备两秒同步一次，这就是记录的精度。
- **其他需要收尾的情况**：
  - 会话被移除（`:711-720`）时收尾。
  - 设备断开时，收尾这台设备上所有未结束的时段。
  - Core 启动时，把残留的未结束时段收尾到所属会话的 `last_activity_at`。
- **保留与隐私**：在现有的每小时清理（`hub.ts:310-322`）里删掉 8 天前的时段。这张表不含文字，也不加同步触发器，与现有 CLI 表一致（`schema.ts:3-5`）。

### 3.3 轮次记录（迁移 72 + 设备端）

#### 设备端 `cli-agents-node/turn-ledger.ts`

- **触发**：`bridge.ts` 的 `onDiscovery`（`:873`）里，`lastActivityAt` 前进了的会话，5 秒去抖后交给账本处理。
- **增量读取**：
  - 每个会话记住读到的文件偏移和尚未结束的那一轮。偏移存在设备数据目录的一个小文件里，设备重启后不用重读整个文件。
  - 第一次见到某个会话时，只读最近 7 天的记录，从文件末尾往前找。
- **解析**：
  - 条目类型和时间戳复用 `claudeRecordToItems`、`codexRecordToItems`（`items.ts:432, 689`）。
  - 计划（`TodoWrite`、`update_plan`、`TaskCreate`、`TaskUpdate`）和 Bash 命令从**原始记录**里读完整输入，不用截到 2 KiB 的摘要。
- **切分轮次**：
  - Codex 用轮次条目（`items.ts:713-723`）。
  - Claude、agy、zcode 从一条真正的用户消息开始，到下一条用户消息之前结束。工具结果不算用户消息，中断标记 `isInterruptRecord`（`shared/cli-agents.ts:2423-2428`）也不算。
  - 没有结束的那一轮标为 `open`。
- **每轮的记录**，单条上限 4 KiB，超出时截短各字段：

  ```ts
  interface TurnDigest {
    turnId: string;            // 会话内稳定：起始那条用户消息的 id
    startedAt: number; endedAt: number | null;
    outcome: "open" | "end" | "error" | "interrupted";
    prompt: string;            // 用户消息前 200 字
    reply: string;             // 最后一段助手回复的末尾 400 字
    plan: { done: string[]; doing: string | null; completed: number; total: number }; // done 只含这一轮内变为完成的步骤
    events: { ts: number; kind: "commit" | "push"; label: string }[]; // 如 "提交 3f2a91c"、"推送 fix/group-route"
    tools: [name: string, count: number][]; // 次数最多的 5 个
  }
  ```

  - **提交**：Bash 命令匹配 `git commit`，执行成功，并且输出里能解析出 `[分支 短哈希]`。
  - **推送**：命令匹配 `git push` 并且执行成功。
  - **请求、停止**不从记录里取。等你处理的时段由 Core 从活动时段和 `cli_agent_requests` 得到，停止由状态变化得到。
- **只存在于 Codex App 数据库里的对话**（`codex-app-db.ts`）：用 `codexThreadItemToItems`（`items.ts:879`）做第二个来源，排在这一期的最后做。

#### 协议

- **新消息** `{type:"cli.turns", ref, turns: TurnDigest[], deviceNow}`，每个会话合并成一批发送。
- **时钟校正**：Core 用 `deviceNow` 和自己的时钟算出差值，校正记录里的时间。
- **能力协商**：设备在握手时声明 `turnLedger: 1`；Core 只在自己支持时回应。所以必须先部署 Core，设备才会开始发送。

#### Core 端（迁移 72）

```sql
CREATE TABLE cli_agent_turns (
 session_key TEXT NOT NULL REFERENCES cli_agent_sessions(key) ON DELETE CASCADE,
 turn_id TEXT NOT NULL,
 started_at INTEGER NOT NULL, ended_at INTEGER,
 outcome TEXT NOT NULL CHECK(outcome IN ('open','end','error','interrupted')),
 digest_json TEXT NOT NULL,               -- store.encrypt
 updated_at INTEGER NOT NULL,
 PRIMARY KEY (session_key, turn_id)
) STRICT;
CREATE INDEX cli_agent_turns_time ON cli_agent_turns(started_at);
```

- **接收**：新增 `hub.onTurns`，在 `dispatch` 里分派。按主键幂等写入（upsert）。
- **校验**：时间限制在 8 天前到 5 分钟后之间，大小超限就丢弃。
- **保留**：与活动时段一起，8 天后清理。

### 3.4 会话摘要（第三期）

摘要以会话为单位。时间线上每一段的短标题不用模型，取值见 3.6。

#### 摘要模型设置：照搬翻译模型

翻译功能已经有一套独立的模型设置，摘要模型逐项照搬：

- **存储**：迁移 73 新建 `cli_summary_settings`，结构同 `cli_translation_settings`（迁移 57，`store.ts:607-617`）。
  - 单行表。
  - `connection_id` 引用 `model_connections`，另有 `model` 和 `version` 两列。
- **校验**：照 `translation.ts:236-265` 的写法。
  - 保存时带版本号。
  - 所选连接必须启用、有凭据，模型必须在该连接的可见模型里。
  - 连接被停用、或模型被隐藏后，自动按关闭处理。
- **接口**：`GET/PUT /api/cli-agents/summary-settings`，写法同翻译设置的接口（`routes.ts:134, 171, 895, 924`）。
- **Web**：设置 → 模型（`panels.tsx:79-82`）里，在翻译模型下面加 `SummarySettings.tsx`。照 `TranslationSettings.tsx` 写，标签「会话摘要模型」，可以选「不使用」。
- **Apple**：在 `SettingsModelPane.swift:40`（Mac）和 `SettingsModelView.swift:127`（iOS）旁边加 `SummaryModelSection.swift`，照 `TranslationModelSection.swift` 写。
- **开关**：选了模型就开启，选「不使用」就关闭（已确认 #5）。

#### 存储（迁移 73–75）

迁移 73 新建两张表，并在 `cli_agent_sessions.summary_attempt_at` 记录最近尝试时间。迁移 74 允许在首份摘要生成前保存批次和重试进度。迁移 75 将旧版无法区分原因的失败次数归入临时失败，解析失败从零计数；原有摘要、游标和重试时间保留。最终表结构如下。

```sql
CREATE TABLE cli_summary_settings (
 id INTEGER PRIMARY KEY CHECK(id=1),
 connection_id TEXT REFERENCES model_connections(id), model TEXT,
 version INTEGER NOT NULL,
 CHECK((connection_id IS NULL) = (model IS NULL))
) STRICT;
CREATE TABLE cli_agent_summaries (
 session_key TEXT PRIMARY KEY REFERENCES cli_agent_sessions(key) ON DELETE CASCADE,
 summary_json TEXT,                 -- 加密的最近一份有效摘要，首次成功前为 NULL
 covered_until INTEGER NOT NULL DEFAULT 0,
 covered_turn_id TEXT NOT NULL DEFAULT '',  -- 与结束时间组成已处理游标（含已跳过批次）
 model TEXT, generated_at INTEGER,  -- 最近一次成功生成时写入
 transient_failures INTEGER NOT NULL DEFAULT 0,
 failed_batch TEXT,                 -- 固定重试批次的轮次 ID 列表，JSON 编码
 retry_at INTEGER NOT NULL DEFAULT 0,
 parse_failures INTEGER NOT NULL DEFAULT 0
) STRICT;
```

#### 摘要内容

```ts
interface SessionSummary {
  goal: string;    // 这个会话在做什么，不超过 40 字
  done: string[];  // 已完成的要点，1 到 4 条，每条不超过 30 字，新的在后
  now: string;     // 正在做什么，或者停在哪里，不超过 40 字
  next: string;    // 下一步，或者卡在什么上，不超过 40 字，可以为空
}
```

解析很严格：多出字段或超长（按字符数算）都视为无效。无效时保留上一份摘要。

#### 何时生成：增量更新

- **排队**：一轮结束后（轮次记录从 `open` 变成结束）把这个会话排进队列。
  - 同一个会话两次生成至少间隔 10 分钟。
  - 间隔内结束的轮次，合并到下一次一起处理。
- **输入**：上一份摘要，加上 `covered_until` 之后结束的轮次记录（最多 5 轮），再加会话标题和分支。
  - 每一轮带用户提问、计划步骤、提交和推送、回复摘录。
  - 总量控制在约 3k token，不读完整对话。
- **输出**：一份完整的新摘要，覆盖旧的，同时把 `covered_until` 往后挪。
- **失败重试**：重试固定批次。生成成功后清零两类计数，再处理后续轮次。
  - **解析失败**：已收到内容，但 JSON 结构或长度不合格。同一批次首次等待 20 分钟，第二次等待 40 分钟，第三次保留旧摘要、推进游标并跳过该批。收到内容即结束连续临时失败的计数。
  - **临时失败**：网络错误、服务商错误、超时及其他调用异常仅增加连续临时失败次数。等待 `10 分钟 × 2^连续临时失败次数`，最长 6 小时，保留游标和本批累计的解析失败次数。
  - **额度用完**：延到上海时间次日零点重试，两类失败计数均保持原值。
- **正在进行的会话**：「正在做什么」随每一轮结束更新，两轮之间不调用模型。
- **第一次选好模型时**：给最近 24 小时有活动的会话各生成一次，最多 20 个，从最近活动的开始。
- **按需补**：打开时间线或会话详情时，还没有摘要的会话会排进队列，受同样的上限约束。

#### 调用与成本

- **调用方式**：走 `assistantCompletion`（`assistant-model.ts`），`connectionId` 和 `model` 传摘要模型。用量记进 `assistant_usage`，`purpose` 为 `cli-session-summary`。
- **用量记在谁名下**：`assistant_usage.bot_id` 不能为空（`continuity-schema.ts:11`），所以照分诊的做法，记在最早的活跃助手名下（`triage.ts:274-289`）。
  - 同时把这个 `purpose` 加进 `assistant-model.ts` 里记忆预算的排除列表（`:19`、`:52` 的 `NOT IN`）。这样它不占用该助手的记忆维护额度。
- **限制**：放在新模块 `cli-agents/session-summary.ts`，纯函数部分照 `triage.ts` 的写法。
  - 同一个会话间隔不少于 10 分钟，并发不超过 2。
  - 这个 `purpose` 每天最多 600 次调用、40 万 token。从 `assistant_usage` 读当天用量，Core 重启后上限照样有效。
  - 输出上限 400 token，超时 30 秒。
  - 没有轮次记录的会话不生成。
- **小模型够用**：输入是整理好的轮次记录，不是原始对话；要做的只是归纳和改写。

#### 显示（已确认 #6）

- **时间线**：
  - 展开一行时，顶部固定显示摘要：目标一行，下面是已完成要点、正在做什么、下一步。横向滚动时，摘要始终停在可见区域的左边。
  - 鼠标停在会话名称上时，用提示框显示同样的内容。
- **会话详情**：`SessionInfoCard.tsx` 新增「会话摘要」卡片；Apple 在 `AgentWorkbenchInspector.swift` 的对应位置加。
- **没有配置模型时**：这些位置都不显示摘要，也不放提示文字，保持界面简洁。

### 3.5 接口 `GET /api/cli-agents/timeline?from&to`

只对主人开放，沿用 `routes.ts:130` 的检查。

- **校验**：`to > from`，且跨度不超过 7 天加 1 小时。跨度不超过 26 小时用小时级，否则用天级。
- **小时级返回**：

  ```ts
  { level: "hours", now, sessions: [{ key, title, state, waitingFor, online, hasLedger,
      summary?: SessionSummary & { at: number },   // 第三期，没有配置模型时不返回
      turns: [{ id, s, e, kind: "run" | "wait", outcome,
                plan: { done, doing }, prompt, reply, events }] }] }
  ```

  拼装规则（`cli-agents/timeline.ts`）：
  - 有轮次记录就用它画「运行」段，没有就用 `running` 活动时段画。
  - 「等你」段来自 `waiting` 活动时段。如果这段时间里有请求，就用请求摘要（`cli_agent_requests.summary_json`，解密后）当文字。
- **天级返回**：`{ level: "days", days: [...], sessions: [{ key, title, state, summary?, days: [{ date, turns, activeMs }] }] }`。图表里不带任何文字，`summary` 只用于名称上的提示框。按 Asia/Shanghai 分天，与待办一致。
- 只返回这段时间内有活动的会话，最多 200 个。
- **刷新**：
  - 客户端监听现有的 `list.delta`（`srv-stream.ts:216-246`）。有会话的 `lastActivityAt` 或状态变化时，5 秒去抖后重新请求。
  - 另外每 60 秒刷新一次「现在」那条线。
  - 不新增推送消息。

### 3.6 Web

- **入口**：
  - 在 `SessionList.tsx` 导航最上方、「新建会话」之前（`:443-444`）加「时间线」，带等你处理的数量。
  - `CliAgentsWorkspace.tsx` 的窗格切换（`:441-496`）加一个分支。
  - 选中状态沿用 `nexbot.cliSelected`，值为 `"timeline"`。
- **新目录 `src/personal/cli-agents/timeline/`**：
  - `TimelinePane.tsx`：顶部是「‹ 现在 ›」、范围选择、会话摘要状态（已开启时显示所用模型；未配置时点击跳到设置 → 模型）
  - `RangePicker.tsx`：快捷项，加最长 7 天的日历
  - `HoursChart.tsx`：横向滚动、名称列固定、鼠标拖动平移、空闲时段折叠、色条收起和卡片展开
  - `DaysChart.tsx`：按天的色块，点击进入那一天
  - `timeline-model.ts`：纯函数，包括刻度（从首个活动开始、2 小时以上的空闲折叠、按整点取整、不到 1 小时的空隙合并）、刻度标签（折叠段后带日期）、文字候选和用 canvas 量宽挑选、卡片宽度（不越过下一轮、不越过折叠段、不越过右边缘）、展开的全局开关
  - `timeline.css`
- **每一段的短标题，不用模型**：
  - 候选按顺序是：这一轮完成的计划步骤（全部、「X 等 N 项」、单个步骤）、用户这一轮提问的首句、最后回复的首句。
  - 量出色条的宽度，挑放得下的最长一个。
  - 展开后的卡片列表也用同样的来源：完成的步骤、提交和推送、正在进行的步骤。
- **会话摘要（第三期）**：显示在展开行的顶部（`position: sticky` 贴在可见区域左侧），以及名称上的提示框。
- **从原型移植**：逻辑取自 `release/todo-prototype/overview.js`，改成 TSX 并接上现有的设计变量。原型本身不进仓库。
- **点一段**：打开对应会话，走现有的选中会话流程。

### 3.7 Apple

- **数据**：
  - NexClientKit 新增 `CliAgentsClient.timeline(from:to:)` 和对应模型，接口写法同 `CliStatsModels.swift:334-400`。
  - 刻度逻辑写成纯 Swift 的 `TimelineScale`，用例和 Web 的 `timeline-model` 一一对应。
- **视图** `Shared/AgentTimelineView.swift`：
  - 最低系统是 macOS 14 和 iOS 17（`project.yml:5-7`），没有 `onScrollGeometryChange`。所以用一个可以双向滚动的 `ScrollView`，在命名坐标空间里用 `GeometryReader` 和 `PreferenceKey` 读出滚动偏移，让名称列和时间轴反向偏移，保持固定在原位。
  - 色条文字用 `ViewThatFits(in: .horizontal)` 依次尝试 3.6 列出的候选，从长到短。
  - 会话摘要（第三期）：显示在展开行的顶部；名称的提示在 Mac 上用 `.help`，在 iOS 上用长按菜单。
  - 天级用 `Grid` 画胶囊。
- **导航**：
  - 入口放在共用的 `AgentSessionList` 工具栏（`AgentSessionsView.swift:636-696`）。
  - Mac：在 `agentComposing` 旁边（`NexBotMacApp.swift:38-39`）加一个 `UIState` 标记，macOS 布局（`AgentSessionsView.swift:131-163`）加一个分支。
  - iOS：新增 `navigationDestination`（`:175-197`）。
- **测试相关的注意点**：
  - 新参数要有默认值，因为 `AgentRenderingTests.swift:69` 直接构造了 `AgentSessionList`。
  - 新增的 Shared 文件如果被 `Testing/project.yml`（`:23-64`）里已列出的文件引用，要一并加进去。

### 3.8 测试

- **Core**：
  - 活动时段：状态依次变化、移除、设备断开、Core 重启时的收尾，以及清理。
  - 轮次记录：幂等写入、校验、时钟校正。
  - 时间线拼装：小时级和天级、7 天上限、只对主人开放、请求文字的匹配。
- **设备**（`cli-agents-node`，在 `server/personal-os` 下，CI 会跑）：
  - 用 Claude 和 Codex 的样例记录测轮次切分。
  - 中断标记、排队消息。
  - 计划在一轮内的差异。
  - 提交和推送的识别。
  - 4 KiB 截短、偏移续读。
- **会话摘要**（模型用假的）：
  - 模型设置：版本冲突、连接不可用、模型被隐藏后自动关闭，写法照翻译设置的测试。
  - 解析器：严格结构、按字符数的长度限制、无效时保留旧摘要。
  - 增量：`covered_until` 往后挪、10 分钟间隔内的轮次合并、每次最多 5 轮。
  - 上限：从 `assistant_usage` 读每日调用次数和 token，Core 重启后仍然有效；不占助手的记忆预算。
  - 第一次开启最多补 20 个会话；按需补的排队也受上限约束。
- **Web**：`timeline-model.test.ts` 覆盖 3.6 列出的每一项纯函数，文字量宽用假的测量函数。
- **Apple**：`TimelineScale` 的单元测试，用例与 Web 对应；时间线接口的解码测试。

## 4. 隐私与成本

- **加密**：轮次记录和摘要都含对话摘录，与条目缓存同级处理，用 `store.encrypt` 加密，接口只对主人开放。
- **同步事件**：不带任何内容。CLI 表不加同步触发器；`user_preferences` 的触发器只写一个 `state` 种类。
- **保留**：时间线数据保留 8 天，随会话删除。库已开启 `secure_delete`（`store.ts:738`）。
- **活动时段**只有时间和状态。
- **会话摘要**加密存储，随会话一起删除。
- **模型费用**：不选摘要模型就不产生任何调用。用量记进 `assistant_usage`，`purpose` 为 `cli-session-summary`，有单独的每日上限，不占用助手的记忆预算。

## 5. 分期与发版

| 期 | 内容 | 先决条件 |
| --- | --- | --- |
| 一 | 待办改版：迁移 70、Core、Web、Apple | 无 |
| 二 | 时间线（不调用模型）：迁移 71、72，活动时段，设备轮次记录，Web 和 Apple 页面 | 先部署 Core，设备端随客户端发布 |
| 三 | 会话摘要：迁移 73–75、摘要模型设置（Web 和 Apple）、增量生成、三处显示 | 第二期上线 |

每期按 `AGENTS.md` 走：

- **提交和推送**：只跑静态检查（lint、类型检查、多语言校验）。CI 推送后跑核心路径测试，事后查看结果，有问题就修。
- **发布准备**（用户明确要求后）：
  - 在 Mac Air 上用每个工作区数据库的 `.backup` 副本演练新迁移（`data/core.db` 和 `data/account-workspaces/*`）。
  - 在一次性的 Core 里用合成数据验证（`docs/verification/README.md`）。
  - 打包四端、升版本号、发布。
  - 更新 README 和官网主页。
  - 写验证记录。

## 6. 风险

- **设备读对话记录的开销**：只读增量偏移，按会话去抖，第一次只读最近 7 天，单条记录上限 4 KiB。
- **Claude 没有显式轮次**：靠用户消息切分。要用样例覆盖排队消息、上下文压缩记录和中断。
- **时钟偏差**：活动时段用 Core 时钟，轮次记录用 `deviceNow` 校正。两者拼在一起时，以轮次记录为准画「运行」段。
- **迁移编号**：主线可能先占用 70 到 72。合并时顺延，以前也这样处理过（`store.ts:583, 713-714`）。
- **旧客户端**：日期规则不改变旧行为。旧设备不发轮次记录，时间线只画活动时段。
