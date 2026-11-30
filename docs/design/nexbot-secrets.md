# NexBot 密钥：设计方案

状态：设计稿，未实现。2026-11-30。代码现状按 `main`（`00ff3b27`，最新迁移号 64）核对。

2026-11-30 按用户意见修订：

- 每条密钥只有两个字段：**场景**和**私密信息**。表单是私密信息的结构，不单独算一个字段。
- 密钥按人存储，这个人的**所有 Agent 都能用**，不需要首次使用授权。
- 飞书等对外渠道**不开放**：密钥可以在内部使用，但不能对外露出。
- 查看后显示 30 秒，查看卡 10 分钟内有效。

**一句话**：密钥是用户个人的保险箱，存各种密码、API Key、账号。Agent 发现任务需要凭据时，主动弹一张填写卡，场景和表单由 Agent 定，内容由用户填。Agent 只拿到引用，用的时候 NexBot 在最后一步把明文注入进去，明文不进聊天记录，也不进模型上下文。用户想看某个密钥时，Agent 弹一张查看卡，用户自己点“查看”，看完就焚毁。NexAgent 里的 Claude、Codex 等会话通过 `nex secret` 命令做同样的增删改查。

## 0. 结论

1. **每条密钥有两个字段**：
   - **场景**：Agent 写的一句话，例如“DeepSeek API（个人账号）”。
   - **私密信息**：分两部分。
     - **表单**：字段名和类型，由 Agent 按场景决定。比如 API 用 Base URL + API Key，邮箱用邮箱地址 + 密码。表单对 Agent 可见，Agent 靠它写引用。
     - **值**：用户按表单填写，只以密文存储，对 Agent 不可见。
2. **按人存储，所有 Agent 都能用。** 每个登录账号有自己独立的数据库和加密钥匙（见 §1 第二行）。这个人的所有助手和 NexAgent 会话都能列出和使用他的密钥，不弹授权卡，每次使用记审计。
3. **对外渠道不开放。** 飞书等对外渠道里不出现填写卡、查看卡和任何值，Agent 在对外回复里也不提密钥内容。从飞书发起的任务照样可以在内部使用密钥（注入工具），但所有对外发出的内容都要先遮挡（§6.6）。
4. **明文只出现在四个地方**：
   - 加密的 `secrets` 表；
   - 执行那一刻的进程内存；
   - 用户在 NexBot 应用里点“查看”后自己的屏幕，最多 30 秒；
   - 真正需要它的外部服务，例如 DeepSeek 的 API。

   聊天记录、`tool_calls` 参数和结果、设备日志、记忆与 Hindsight、推送和飞书里都不会有明文。
5. **Agent 用的是引用，不是值。** Agent 在工具参数里写 `sec_xxx.api_key`。Core 或设备在最后一跳换成明文，作为环境变量注入、填进 HTTP 头，或者输进密码框。工具返回的结果再做一遍遮挡，即使值被回显，模型看到的也只是 `[密钥:DeepSeek API·API Key]`。
6. **只有两种卡要用户点**：
   - **填写**：Agent 发卡，用户填；
   - **查看**：Agent 发卡，用户点“查看”，只能看一次。

   两种卡都只在 NexBot 应用里显示，包括 NexAgent 会话界面。
7. **尽量复用现有设施**：
   - Core 已有的 AES-256-GCM `secrets` 表和按账号派生的加密钥匙；
   - 后台任务卡用的“旁表 + `message_id`”挂卡方式；
   - NexAgent `nex` CLI 的“会话令牌 → 本机管道 → 设备桥 → Core”链路，以及它的请求卡。

## 1. 现状：能复用什么

| 已有 | 位置 | 用来做什么 |
|---|---|---|
| `secrets(id, ciphertext)` 表，`store.encrypt/decrypt`（AES-256-GCM，12 字节 IV） | `server/personal-os/store.ts:63, 710` | 私密信息的值直接存这里，不另造加密 |
| 每个登录账号有一个账号工作区：独立目录 `account-workspaces/<hash(登录身份)>`，独立数据库，加密钥匙 `HMAC(主钥匙, "nexbot-workspace-v1:"+账号键)` | `server/personal-os/workspaces.ts:26, 48` | 天然按人隔离：A 的密文用 B 的钥匙解不开，A 的 Agent 也读不到 B 的库 |
| 后台任务卡：`agent_job_reports.message_id → agent_messages`，前端按 `job_id` 渲染 `JobReportCard` | `job-schema.ts`、`src/personal/components/JobReportCard.tsx` | 密钥卡同样用旁表挂到消息上，不改 `agent_messages.kind` 的 CHECK |
| `tool_calls.arguments_json` 会落库，设备端 `node_calls` 也会记一份参数 | `runtime.ts:880`、`node.ts:265` | 参数里只能放引用；明文走单独的临时字段，不进哈希、不落库 |
| `web.fetch` 支持 `headers` 和 `body` | `web-fetch.ts:38` | Core 侧发 HTTP 请求时注入 |
| 飞书任务有消息映射，回复经飞书模块发出 | `feishu/module.ts` | 在飞书发出前统一做遮挡，在这里判断任务是否来自对外渠道 |
| `nex` CLI：`NEX_SESSION` 令牌 → 本机管道或 HTTP → `hooks.ts onTeamPipe` → `cli.team.call` → Core hub | `cli-agents-node/team-cli.ts`、`hooks.ts:718`、`cli-agents/hub.ts:443` | `nex secret` 走同一条链路，但用独立的消息类型 |
| NexAgent 请求卡 `cli.request`，目前有 `permission` 和 `question` 两种 | `shared/cli-agents.ts:505`、`src/personal/cli-agents/RequestCard.tsx` | 新增 `secret-fill` 和 `secret-reveal` |
| 记忆提炼会跳过像密钥的文本（正则） | `assistant-memory.ts:14` | 同一条正则也用来拦截 Agent 往场景、默认值里塞明文 |
| 上游 OpenMausBot 的 `credential-request`，新请求会让旧的待填卡失效 | `shared/credential-request.ts` | 借用失效规则；它的目标是固定白名单，本方案的表单由 Agent 决定 |

**缺的部分**：

- 通用的密钥条目；
- 引用到明文的解析点和结果遮挡；
- 填写卡和查看卡；
- 对外渠道的拦截；
- `nex secret`；
- 设置页。

## 2. 目标与不做的事

**目标**

- Agent 判断任务需要凭据时，先查有没有现成的；没有就主动发填写卡，不在对话里向用户要明文。
- 表单不固定，由 Agent 按场景设计。
- 用户问“我的 xx 密码是多少”时，Agent 发查看卡，用户点了才显示，看完就焚毁。
- 同一个人的所有助手和 NexAgent 会话都能增删改查，不弹授权卡。
- 飞书等对外渠道不开放，内部可以使用，但不对外露出。
- Web、Windows、Android 共用 Web UI；macOS 和 iOS 的原生界面同步实现。

**不做**

- 不替代模型供应商、连接器、飞书应用这些现有凭据的存储。它们各有专用表，以后可以改成引用密钥条目，这次不动。
- 不防设备上被攻破、或者恶意的 Agent。拿到 shell 的 Agent 能读到用户能读的一切；本方案只防**无意泄露**。
- 不做多人共享、浏览器自动填充插件、TOTP 动态码，也不做“写成 `.env` 文件”（见 §13）。

## 3. 术语

| 词 | 含义 |
|---|---|
| 密钥条目 | 一条“场景 + 私密信息”，ID 形如 `sec_7k2m9q4x8p1n` |
| 表单 | 私密信息的结构：字段 key、名称、类型。对 Agent 可见 |
| 引用 | `sec_7k2m9q4x8p1n.api_key`，即条目 ID 加字段 key |
| 填写卡 | Agent 发起，让用户新建或更新私密信息 |
| 查看卡 | Agent 发起，用户点“查看”才显示，只能用一次 |
| 遮挡 | 把工具输出或对外内容里出现的明文换成 `[密钥:场景·字段]` |
| 对外渠道 | 消息会发给 NexBot 应用之外的地方，目前是飞书 |

## 4. 数据

新迁移号接在合并时 `main` 最新的号后面。开发时 `main` 最新是 64，所以按 65 开发；合并时 `main` 的 0.9.72 已经用掉了 65，于是顺延为 66（建表），另有 67（更新卡版本号和唤醒队列）。表建在每个账号自己的数据库里；`workspace_id` 和 `owner_user_id` 沿用 Core 的惯例，一个库里只有这一个人。按 AGENTS.md，部署前要在所有账号数据库的备份副本上演练这次迁移。

```sql
CREATE TABLE vault_items (
  id TEXT PRIMARY KEY,                          -- sec_ + 12 位随机 base32
  workspace_id TEXT NOT NULL, owner_user_id TEXT NOT NULL,
  scene TEXT NOT NULL,                          -- 场景，≤60 字
  form_json TEXT NOT NULL CHECK(json_valid(form_json)),   -- 私密信息的表单，见 §5
  secret_ref TEXT NOT NULL REFERENCES secrets(id),        -- 私密信息的值（密文）
  created_by TEXT NOT NULL,                     -- bot:<id> | cli:<deviceId>:<sessionKey> | user
  version INTEGER NOT NULL DEFAULT 1 CHECK(version>0),
  created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
  last_used_at INTEGER, deleted_at INTEGER      -- 软删除，30 天后清除
) STRICT;
CREATE INDEX vault_items_live ON vault_items(workspace_id, deleted_at, updated_at);

CREATE TABLE vault_requests (                   -- 填写卡和查看卡
  id TEXT PRIMARY KEY,
  kind TEXT NOT NULL CHECK(kind IN ('fill','reveal')),
  item_id TEXT REFERENCES vault_items(id),      -- 新建时为空，更新或查看时必填
  scene TEXT, form_json TEXT,                   -- 填写卡：Agent 提议的场景和表单
  requester TEXT NOT NULL,                      -- bot:<id> | cli:<deviceId>:<sessionKey> | user
  conversation_id TEXT, message_id TEXT REFERENCES agent_messages(id),  -- 助手模式下卡片所在的应用内消息
  cli_request_id TEXT,                          -- NexAgent 下的请求卡 id
  tool_call_id TEXT REFERENCES tool_calls(id),
  status TEXT NOT NULL CHECK(status IN ('pending','provided','dismissed','superseded','expired','revealed')),
  decided_by_session_id TEXT, decided_device TEXT,
  created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL, decided_at INTEGER,
  CHECK(kind='fill' OR item_id IS NOT NULL)
) STRICT;

CREATE TABLE vault_events (                     -- 审计记录，不含任何值
  id TEXT PRIMARY KEY, item_id TEXT NOT NULL,
  actor TEXT NOT NULL,                          -- bot:<id> | cli-session:<deviceId>:<sessionKey> | user:<sessionId>
  action TEXT NOT NULL CHECK(action IN ('create','update','rename','reveal','use','delete','restore','purge')),
  tool_call_id TEXT,
  sink TEXT,                                    -- exec | fetch | type | cli-run
  channel TEXT,                                 -- app | feishu：这次任务从哪里发起
  created_at INTEGER NOT NULL
) STRICT;
```

**密文格式**：`secrets.ciphertext = encrypt(JSON.stringify({ v: 1, item: "sec_…", values: { base_url: "…", api_key: "…" } }))`。

- 解密后校验 `item` 与条目 ID 一致，防止有人把两条密文对调。
- 更新时整条重写，不保留旧值。
- 软删除期间密文保留，30 天后连同 `secrets` 行一起清除。

**同步与推送**：`vault_*` 的变更照常写入 `sync_events('state')`。同步出去的状态里只有场景、表单和卡片状态，没有值。

**上限**：

- 每人最多 500 条；
- 每条最多 8 个字段，所有值加起来不超过 16 KB；
- 同一对话里同时待填的卡最多 3 张；
- 查看次数每小时最多 20 次。

## 5. 私密信息的表单（由 Agent 决定）

```json
{
  "fields": [
    { "key": "base_url", "label": "Base URL", "type": "url", "default": "https://api.deepseek.com" },
    { "key": "api_key", "label": "API Key", "type": "password", "placeholder": "sk-…" }
  ]
}
```

| 属性 | 规则 |
|---|---|
| `key` | `^[a-z][a-z0-9_]{0,31}$`，同一表单内不重复 |
| `label` | 1–20 字 |
| `type` | `text` 明文单行，`email`，`url`，`password` 遮罩单行，`multiline` 遮罩多行（私钥、Cookie、恢复码） |
| `required` | 默认 `true` |
| `default`、`placeholder` | 可选，≤200 字。只能是公开信息（比如官方 API 地址），Core 用 §1 那条密钥正则拦截，命中就报错 |

`type` 只影响输入框的样子。不管哪种类型，**值对 Agent 一律不可见**：Base URL 和邮箱地址也一样，Agent 用的时候照样走引用。

场景也要过同一条正则。场景同名不算错，但如果新建时撞上一条现存条目，Core 会报“已有同名场景 sec_…，如需更新请传 secretId”，让 Agent 自己判断是不是该更新那一条。

**常见表单**（写进工具说明，供 Agent 参考，不是固定模板）：

| 场景 | 字段 |
|---|---|
| 大模型或其他 API | base_url（url）、api_key（password） |
| 邮箱 | email（email）、password（password）；需要时加 imap_host、smtp_host（text） |
| 网站账号 | url（url）、username（text）、password（password） |
| SSH 服务器 | host（text）、port（text）、user（text）、private_key（multiline） |
| 数据库 | dsn（password），或 host、port、user、password、database 分开填 |
| Wi-Fi | ssid（text）、password（password） |

## 6. 流程

### 6.1 Agent 发起填写（新建）

```
用户：帮我接一下 DeepSeek，用它做每日摘要
Agent：secret.list("deepseek")                  → 没有
Agent：secret.request(scene, fields)           → { requestId, status: "pending" }
         Core：写 vault_requests(fill)，在应用内这位助手的消息流里插一条卡片消息
         消息正文是“请填写「DeepSeek API」”，可以被检索，没有值
Agent：（这一轮结束）“请在下面的卡片里填写。”
用户：在卡片里填写，点“保存”
         客户端 → POST /api/secret-requests/:id/submit（用户登录态，带值）
         Core：校验必填和格式 → encrypt → vault_items(active) → 卡片状态改为 provided
               → 给发起的助手追加一条系统输入，触发新一轮（同后台任务回报唤醒主对话的机制）：
                 “[密钥已保存] 「DeepSeek API」sec_… 字段：base_url, api_key”
Agent：继续任务，用引用调用（§6.3）
```

- 用户点“取消”时，卡片改为 `dismissed`，同样唤醒 Agent，系统输入是“[用户取消了密钥填写]”。
- 填写卡 24 小时后过期，变为 `expired`，不唤醒 Agent。
- 同一场景发新卡时，旧的待填卡变为 `superseded`。
- 存好以后，这个人的任何 Agent 都能用，不只是发起填写的那个。

### 6.2 更新

调用 `secret.request(secretId, expectedVersion, fields?, scene?)` 发更新卡。

- 卡片列出现有字段，输入框留空，提示“留空不改”。
- Agent 可以在 `fields` 里加字段，新字段必填。
- 不给 `fields` 就沿用原表单。

只改场景名不需要卡片，调 `secret.rename(secretId, expectedVersion, scene)`。用户也可以在设置页直接编辑，见 §9.3。

### 6.3 使用

Agent 只写引用。Core 只在下面这几种参数里认引用，**写在其他参数里的引用直接报错**，以免 Agent 以为值已经发出去了：

| 动作 | 写法 | 在哪一跳注入 |
|---|---|---|
| `device.exec` | 新参数 `secretEnv: { "OPENAI_API_KEY": "sec_….api_key" }`，命令里写 `$env:OPENAI_API_KEY` 或 `"$OPENAI_API_KEY"` | 设备 Node 启动子进程时注入环境变量 |
| `web.fetch` | `headers`、`body` 里的 `{{secret:sec_….api_key}}` | Core 发请求前替换 |
| `device.computer` 的 `type_text` / `set_value` | `parameters.text` 整个值就是 `{{secret:sec_….password}}` | 设备 Node 执行输入时替换 |

飞书回复、外发消息、记忆、待办、`cli.send`、`agent.delegate` 这类会把内容带出去或长期留存的参数，一律不认引用。

**为什么 `device.exec` 不直接替换命令里的占位符**：命令行文本会进 shell 历史、进程列表和审批卡。用环境变量就不必关心目标是 PowerShell 还是 bash。

**明文怎么走**：

1. `tool_calls.arguments_json`、`argument_hash`、审批卡里永远是引用。审批卡和工具步骤把引用显示成“🔑 DeepSeek API · API Key”。
2. Core 在交给设备（发放执行租约）或自己执行的**那一刻**才解密。
   - 发给设备的明文放在单独的临时字段 `secretMaterial` 里，不参与参数哈希，Node 的 `node_calls` 日志不记录它。
   - 重新投递时由 Core 重新解析，不缓存。
3. 遮挡：设备 Node 和 Core 各遮挡一次，作为双保险。
   - 本次注入的每个值（长度 ≥4）都会被换掉，包括它的 base64、URL 编码和 JSON 转义形式。
   - 换掉之后才写入 `result_json`，才交给模型。
   - 结果里加 `masked: n`，工具步骤上显示“已遮挡 n 处”。
4. 写 `vault_events(use)`，记下是哪个 Agent、走哪种注入方式、从哪个渠道发起，并更新 `last_used_at`。工具步骤上显示“使用密钥：DeepSeek API”。

**没有授权卡**：密钥按人存储，这个人的所有 Agent 都能直接使用。工具调用本身的审批规则不变，比如危险命令照样要审批。

**域名绑定**（防提示注入把 Key 发到别处）：条目里有 `url` 类型字段时，`web.fetch` 带这条密钥的引用，只能请求该 URL 的同源地址。请求其他地址时，每次都要审批，而且不能“记住”。这一条针对的是“发到哪里”，不针对“哪个 Agent 在用”。

### 6.4 用户查询（阅后即焚）

```
用户：我 QQ 邮箱的密码是多少
Agent：secret.list("QQ 邮箱") → secret.reveal(secretId)
         Core：写 vault_requests(reveal, 10 分钟内有效)，在应用内插入查看卡消息
         卡片上只有场景和字段名，加一个“查看”按钮
         工具返回 { requestId }，没有值
Agent：“在下面的卡片里点查看。”
用户：点“查看”
         客户端 → POST /api/secret-requests/:id/reveal
         Core：校验用户登录态，把 pending 原子地改成 revealed（只成功一次），返回值
               响应头 Cache-Control: no-store，写 vault_events(reveal)
         客户端：值只存在组件状态里，倒计时 30 秒，每个字段有复制按钮
         以下任一情况发生即焚毁：倒计时结束、点“隐藏”、应用切到后台或页面隐藏、卡片被卸载
         焚毁后卡片显示“已查看 14:02 · 已焚毁”
```

- **只能看一次**：同一张卡第二次请求返回 409。其他设备上的同一张卡显示“已在 <设备名> 查看”。
- 想再看，就再问一次 Agent，或者去设置页。
- **不做任何本地缓存**：值不进 localStorage、不进 IndexedDB、不进请求缓存，也不进错误上报。
- **复制**：30 秒后，如果剪贴板里还是这个值就清空。
  - Electron：用 `clipboard` 判断后清空；
  - macOS：用 `NSPasteboard`，检查 `changeCount` 没变才清空，并加 `org.nspasteboard.ConcealedType`，让剪贴板管理器跳过；
  - iOS：`UIPasteboard` 加 `.localOnly` 和 `.expirationDate`；
  - Android：加 `EXTRA_IS_SENSITIVE`；
  - 纯网页：尽力而为。
- **防截屏**（显示期间）：Electron 用 `setContentProtection(true)`，Android 用 `FLAG_SECURE`，iOS 进后台时用遮罩盖住快照。

### 6.5 删除与恢复

- `secret.delete(secretId, expectedVersion)` 是软删除。和 `memory.delete` 一样，标准模式下由 Core 审批。
- 删除的条目在设置页“最近删除”里保留 30 天，可以恢复。到期后清除密文，记 `vault_events(purge)`。
- 删除后，引用它的工具调用报错“密钥已删除”。

### 6.6 对外渠道（飞书）

原则：**内部可以用，对外不露出。**

| 情况 | 行为 |
|---|---|
| 飞书发起的任务需要用密钥 | 照常可用：引用、注入、遮挡都和应用内一样，`vault_events.channel='feishu'` |
| 飞书里要求填写或查看 | `secret.request` 和 `secret.reveal` 在对外渠道的任务里**不发任何卡**，工具返回 `{ blocked: "external_channel" }`。Agent 只回一句“这个需要在 NexBot 应用里操作”，不带场景名，也不带链接 |
| 飞书里问“我有哪些密钥” | `secret.list` 可以在内部调用，供 Agent 判断，但 Agent 不能把场景名或字段名写进对外回复（系统提示规则）；Core 不提供可以直接转发的清单格式 |
| 对外发出的任何内容 | 飞书模块发送前，Core 用这个人全部有效密钥的值做一遍遮挡，作为最后一道防线；命中时记审计，被替换的部分显示为 `[已隐藏]` |

- **怎么判断任务来自对外渠道**：任务（或它的根任务、后台任务的来源任务）在飞书消息映射表里有记录，就算。判断沿用 `feishu/module.ts` 里 `mappingFor` 的追溯方式。
- 以后接入的其他对外渠道（例如邮件外发），一律按这一节处理。

## 7. 助手模式工具（`tool-catalog.ts`）

把下面这些加进 `policy.ts` 的 `actions`。所有活跃助手都有，不按助手区分。

| action | 参数 | 说明（工具说明稿） |
|---|---|---|
| `secret.list` | `query?` | 列出用户的密钥条目：secretId、场景、表单（key/label/type）、version、最近使用时间。**不返回任何值。** 任务需要账号、密码、API Key、Token、Cookie、私钥时，先用它找。 |
| `secret.request` | `scene fields secretId? expectedVersion?` | 在 NexBot 应用里发填写卡，让用户填写。新建时给 scene 和 fields；更新时给 secretId 和 expectedVersion，fields 可以加字段。表单按场景自己设计（见常见表单）。default 和 placeholder 只能写公开信息。发出后结束这一轮，等用户填完会收到系统消息。**不要在对话里向用户要明文。** 对外渠道（飞书）里不可用。 |
| `secret.reveal` | `secretId` | 用户要看某个密钥时，在 NexBot 应用里发查看卡，由用户自己点开。你拿不到值，不要复述，也不要猜。对外渠道（飞书）里不可用。 |
| `secret.rename` | `secretId expectedVersion scene` | 只改场景名。 |
| `secret.delete` | `secretId expectedVersion` | 按用户要求软删除，30 天内可以在设置页恢复；标准模式下需要审批。 |

再给 `device.exec`、`web.fetch`、`device.computer` 的说明各补一句引用的写法（§6.3）。系统提示里加一条常驻规则（`request-prompt.ts`）：

> 需要凭据时，先 secret.list，没有就 secret.request。不在对话里索要、复述或拼接明文；用的时候只写引用。在飞书等对外渠道里，不提任何密钥的场景、字段或内容。

## 8. NexAgent：`nex secret`

### 8.1 命令

```
nex secret list [关键词]                             # 只有元数据
nex secret show <id>                                 # 元数据和表单
nex secret request --scene "<场景>" --form <文件|JSON> [--update <id>] [--wait <秒>]
                                                     # 在会话里弹填写卡
nex secret reveal <id>                               # 弹查看卡（给用户看）
nex secret run <id> [--env 变量=字段]... -- <命令…>   # 注入环境变量运行，输出遮挡
nex secret put --scene "<场景>" --form <文件> [--update <id>] < values.json
                                                     # Agent 自己已有的值，只从 stdin 读
nex secret rename <id> "<新场景>"
nex secret delete <id>                               # 弹确认卡
```

- **`request` 默认立即返回** `{ requestId, status: "pending" }`。Agent 应该结束这一轮。用户填完后，NexBot 用叫醒协作主控的同一条路径（见[多 Agent 协作](nexagent-multi-agent.md) §8.4），在会话空闲时输入一行：`[NexBot] 密钥「DeepSeek API」已保存（sec_…），用 nex secret run 使用`。
  - `--wait` 让命令阻塞到用户提交或取消，最长 540 秒，不超过 Claude Code Bash 工具的上限。
- **`run`** 的环境变量：
  - 默认把每个字段转成大写下划线形式注入，例如 `base_url` → `BASE_URL`；
  - 给了 `--env` 就只注入列出的字段。
  - `nex.mjs` 用管道接管子进程的 stdout 和 stderr，跨分块做滑动窗口替换（遮挡规则同 §6.3），stdin 直通，退出码原样返回。
  - 代价是子进程拿不到 TTY，交互式程序不适用，这一点写进 `nex guide`。
  - 明文由 Core 按需下发，只存在 `nex.mjs` 进程内存里，不写任何文件。
- **`put`** 的值只从 stdin 读，避免出现在命令行参数、进程列表和对话记录里。新建不需要确认；覆盖已有的值要弹确认卡。
- 和助手模式一样，所有 NexBot 启动的会话都能使用这个人的全部密钥，不弹授权卡。

### 8.2 通道

`nex.mjs` 复用 `NEX_PIPE`、`NEX_HTTP` 和 `NEX_SESSION`，发送 `{ v: 1, kind: "secret", token, command, args }`：

1. `hooks.ts` 用会话令牌换出会话引用，并校验“只能在 NexBot 启动的会话里使用”。
2. `bridge.ts` 发出 `cli.secret.call`。
3. `hub.ts` 交给这个账号的 Core vault 服务，结果以 `cli.secret.result` 返回。

**为什么不并进 `cli.team.call`**：

- `team` 只在协作模式下可用；密钥要在所有 NexBot 启动的会话里都能用。
- 带明文的 `run` 结果必须和协作的账本、日志彻底分开。hub、bridge、hooks 都不能记录这类消息的正文。

**身份**：principal 是 `cli-session:<deviceId>:<sessionKey>`，只用于审计。Core 根据设备绑定确定是哪个人的密钥库。

### 8.3 卡片

- `cli.request` 新增两种：
  - `secret-fill`：表单和 §9.1 一样；
  - `secret-reveal`：和 §9.2 一样。
- 卡片在 NexAgent 会话界面里显示，和现在的权限卡、提问卡在同一个位置。
- 用户填写和查看都由客户端直接调 Core 的 `/api/secret-requests/*`，**值不经过设备，也不经过 CLI**。
- `nex secret delete` 和 `put --update` 的确认卡，复用现有 `permission` 卡的样式。

### 8.4 自动放行和 Codex

- **自动放行**：`parsePureNexCommand` 必须把 `nex secret run` 判为“不纯”，因为它会执行任意命令。这样“询问”模式下它仍然走 CLI 自己的权限确认。`nex secret` 的其他子命令只涉及卡片和元数据，可以继续自动放行。
- **Codex**：`nex-mcp.mjs` 新增 `nex_secret_list`、`nex_secret_show`、`nex_secret_request`、`nex_secret_reveal`、`nex_secret_rename`、`nex_secret_delete`。不提供 `run`，因为 MCP 结果会直接进模型。Codex 要用密钥时，在 shell 里调 `nex secret run`。
- **技能文档**：`plugin/skills/nex/SKILL.md` 和 `nex guide` 补一节“凭据”。内容与 §7 的常驻规则相同，另加 `run` 的用法和限制。

## 9. 界面

AGENTS.md 要求界面简洁：只放标签、真实状态、必要的错误和直接可用的按钮，不写说明段落。

- Web 界面同时用于 Web、Windows 和 Android（打包在 APK 里）；
- macOS 和 iOS 是 `apps/apple` 下的 SwiftUI，在同一个任务里同步实现并验证。

### 9.1 填写卡

```
┌ 🔑 DeepSeek API ──────────────────────┐
│ Base URL  [https://api.deepseek.com  ] │
│ API Key   [••••••••••••••••      ] 👁  │
│                      [取消]  [保存]    │
└────────────────────────────────────────┘
保存后折叠为：  🔑 DeepSeek API · 已保存
更新卡：输入框留空，占位文字为“不修改”
```

- 必填项为空或格式不对时，在输入框下方直接提示。
- 提交失败时保留输入。提交成功后立即清空组件状态。
- 已经填过、取消、失效或过期的卡，只显示一行状态。

### 9.2 查看卡

```
┌ 🔑 QQ 邮箱 ───────────────────────────┐
│ 邮箱地址 · 密码               [查看]   │
└────────────────────────────────────────┘
        ↓ 点击查看
┌ 🔑 QQ 邮箱 ───────────────────── 0:27 ┐
│ 邮箱地址  me@qq.com             [复制] │
│ 密码      k8#Lp…                [复制] │
│                              [隐藏]    │
└────────────────────────────────────────┘
        ↓ 焚毁
🔑 QQ 邮箱 · 已查看 14:02 · 已焚毁
```

### 9.3 设置 → 密钥

```
密钥                                        [搜索]
DeepSeek API      base_url, api_key     2 分钟前用过   ⋯
QQ 邮箱           email, password       3 天前查看     ⋯
                                ⋯ → 查看 / 编辑 / 删除
最近删除（2）   ▸
```

- **查看**：和查看卡一样，先建一张一次性的查看票，再显示，倒计时后焚毁。
- **编辑**：可以改场景，增删字段，改值；值留空表示不改。
- **详情**：显示最近 20 条使用和查看记录，例如“DeepSeek 助手 · 终端 · 14:02”“飞书 · 网页请求 · 09:30”。
- 不提供“导出”。

### 9.4 对外渠道与通知

- 飞书里不显示任何密钥卡片、按钮或链接（§6.6）。
- 应用内的推送和通知文字只写“需要填写「DeepSeek API」”或“「QQ 邮箱」已查看”，不带值。推送不经过飞书。

## 10. HTTP 接口（只给用户的客户端用）

下面的接口都要求**用户登录态**。设备令牌、Node 令牌、NexAgent 会话令牌和飞书回调一律拒绝。请求体和响应体不写日志，错误信息里不带值。

| 方法 | 路径 | 作用 |
|---|---|---|
| GET | `/api/secrets` | 条目列表（元数据） |
| GET | `/api/secrets/:id` | 元数据、表单、最近记录 |
| PATCH | `/api/secrets/:id` | `{ expectedVersion, scene?, form?, values? }`，值留空表示不改 |
| DELETE | `/api/secrets/:id` | 软删除 |
| POST | `/api/secrets/:id/restore` | 恢复 |
| POST | `/api/secrets/:id/reveal-ticket` | 设置页建一张一次性查看票 |
| POST | `/api/secret-requests/:rid/submit` | 提交填写卡 `{ values }` |
| POST | `/api/secret-requests/:rid/dismiss` | 取消 |
| POST | `/api/secret-requests/:rid/reveal` | 查看一次，返回值；状态从 pending 原子地改为 revealed，第二次请求返回 409 |

## 11. 安全与隐私

**能挡住的**

- 明文进入聊天记录、`agent_messages`、`tool_calls`、`node_calls`、记忆与 Hindsight、模型上下文、同步载荷、推送、飞书、Core 日志和设备日志。
- 工具输出无意中回显了明文：靠遮挡。
- 明文经飞书对外露出：卡片不进飞书，发出前再做一遍遮挡。
- 提示注入诱导把 Key 发到别的域名：靠域名绑定，部分缓解。
- 查看后明文长期留在屏幕或剪贴板：靠一次性查看、倒计时和剪贴板清空。
- 别人的 Agent 读到你的密钥：每个账号有独立的数据库和加密钥匙。

**挡不住的**（写进 `nex guide` 和隐私说明）

- 设备上有 shell 的 Agent 存心编码后外传，比如把 `BASE64($API_KEY)` 拆开分段打印。遮挡只覆盖常见编码。
- Core 主机被攻破：主钥匙就在 Core 配置里，和现有的模型 Key 一样。
- 电脑操作时，非密码框（例如邮箱地址）输入后会出现在截图里，被模型看到。
- 飞书群里能触发你的助手的其他成员，可以间接让助手**使用**你的密钥，例如消耗你的 API 额度，但看不到值。这是“对外不开放、内部可用”的直接结果。如果以后要收紧，可以改成只有本人在飞书发起的任务才能使用密钥。
- 用户自己把密码直接贴进聊天。现有的记忆正则会跳过这类消息，但它们会留在聊天记录里。之后可以在输入框检测到疑似密钥时提示“存入密钥”，见 §13。

**备份**：生产环境的 `.backup` 副本里只有密文，主钥匙在配置里，与现有的 `secrets` 表一样。账号删除时，连同 `vault_*` 和对应的 `secrets` 行一起清除。

## 12. 分期

每一期都同时交付 Web、Windows、Android 共用的 Web UI 和 Apple 原生界面。

**第 1 期：助手模式闭环**

- 迁移 66、67（开发时编号为 65、66）；Core vault 服务（加解密、引用解析、遮挡、审计）。
- `secret.list`、`secret.request`、`secret.reveal`、`secret.rename`、`secret.delete`。
- `device.exec secretEnv`、`web.fetch` 注入和域名绑定，Node 侧的 `secretMaterial` 与遮挡。
- 对外渠道：判断任务来源，拦截卡片，飞书发送前遮挡。
- 填写卡、查看卡、设置页「密钥」。

**第 2 期：NexAgent**

- `nex secret` 的全部命令；`cli.secret.call` 和 `cli.secret.result`。
- `secret-fill`、`secret-reveal` 两种卡；用户填完后叫醒会话。
- `parsePureNexCommand` 排除 `run`；Codex MCP 工具；技能文档和 `nex guide`。

**第 3 期：电脑操作与细节**

- `device.computer` 的 `type_text` 和 `set_value` 支持引用。
- 原生端的剪贴板清空和防截屏补齐。

## 13. 后续（这次不做）

- 输入框检测到疑似密钥时提示“存入密钥”。
- `nex secret write --to .env`：写入工作区内的文件，权限 600，并检查 `.gitignore`。
- 模型供应商、连接器的凭据改成引用密钥条目。
- TOTP：存种子，由 Agent 代为生成动态码。

## 14. 验证方案

按 [docs/verification/README.md](../verification/README.md)，在隔离的 fake-engine 环境里做，不碰线上数据。

1. **金丝雀**：填写一个值为 `NEXBOT-CANARY-<uuid>` 的条目，然后跑一遍：填写、使用（`exec` 用 `printenv`、`fetch` 打本地回显服务）、查看、更新、删除、`nex secret run -- printenv`。最后在下面这些地方全文搜金丝雀，必须**零命中**（`secrets` 表的密文除外）：
   - `core.db` 及其 `-wal`；
   - 设备 Node 的日志库；
   - Core 和客户端日志；
   - 假 Hindsight 收到的 retain 载荷；
   - NexAgent 会话的转录文件；
   - SSE 和同步载荷；
   - 假飞书服务收到的全部请求。
2. **遮挡**：`printenv`、`echo $X | base64`、URL 编码回显都被遮挡，结果带 `masked` 计数。
3. **一次性查看**：第二次 `reveal` 返回 409；另一台客户端显示“已在…查看”；切到后台立即焚毁。
4. **所有 Agent 可用**：第二个助手、另一个 NexAgent 会话直接使用，不出现授权卡，审计里分别记下。域名绑定拦住对其他域名的 `fetch`。
5. **对外渠道**：从假飞书发起“看一下密码”和“帮我存个 Key”，飞书收到的内容里没有卡片、场景名和值；从假飞书发起“用 DeepSeek 调一下”，内部注入成功、回复里没有值，审计记为 `channel=feishu`。让 Agent 故意把注入结果回显到飞书回复，验证发送前的遮挡生效。
6. **NexAgent**：`run` 在“询问”模式下仍然弹 CLI 权限；在协作模式外也能用；填写卡提交后，会话收到叫醒的那一行。
7. **Apple**：按 AGENTS.md，在 Mac 上用临时目录构建，并在专用模拟器里核对卡片和设置页。

## 15. 用户决定（2026-11-30）

1. 两个字段：场景、私密信息；表单是私密信息的结构，由 Agent 决定。
2. 密钥按人存储，所有 Agent 开放，不做首次使用授权。
3. 飞书等对外渠道不开放：内部可以使用，但不能对外露出。
4. 查看后显示 30 秒，查看卡 10 分钟内有效。
