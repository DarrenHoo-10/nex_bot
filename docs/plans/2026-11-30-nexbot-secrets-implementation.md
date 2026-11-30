# NexBot 密钥：技术方案

依据：[设计方案](../design/nexbot-secrets.md)（下文用“设计 §x”指它的章节）。这里写怎么实现：改哪些文件、接口长什么样、按什么顺序做、每一步怎么算完成。

**基线**：本地 `main` 的 `00ff3b27`，Core 迁移号当前到 64，本功能用 65。如果实现时 `main` 已经前进，以最新的为准：迁移号改成“最新号 + 1”，并合入 `main` 的新提交，不改写已有的历史。

## 0. 约束

- 从 `main` 建分支开发。不推送、不合并到 `main`、不部署、不发版、不改版本号、不删除分支。
- 遵守仓库根目录的 `AGENTS.md`，比如界面文字要简洁、Apple 端在 Mac 上构建。
- 只在临时目录和隔离的测试环境里验证。不碰用户的线上 Core、生产数据，也不碰本机真实的 NexBot 数据目录。
- 测试只在开发时为新代码写、只跑相关文件（`vitest run <文件>`），不跑全量。新测试放在核心路径下：`server/personal-os`、`src/personal`、`shared`。
- 每个里程碑提交一次，提交信息用中文。最后跑一遍静态检查：`pnpm lint`、`pnpm typecheck`，以及 pre-push 钩子里的多语言校验（以 `.husky/` 或 `package.json` 里的实际命令为准）。
- **明文铁律**：私密信息的值只能出现在三个地方：
  1. `secrets` 表的密文；
  2. 执行那一刻的进程内存；
  3. `/api/secret-requests/:id/reveal` 的响应。

  所有日志、错误信息、`tool_calls`、`agent_messages`、`node_calls`、同步载荷、推送和飞书里都不能出现。每写一处代码都按这条自查。

## 1. 文件总览

### 新增

| 文件 | 内容 |
|---|---|
| `shared/secrets.ts` | 表单和场景校验、引用解析、遮挡（含流式遮挡）、类型定义，Core、Web、Node 共用 |
| `shared/secrets.test.ts` | 上面这些的单元测试 |
| `server/personal-os/vault-schema.ts` | 迁移 66 的建表语句（开发时为 65，合并时顺延） |
| `server/personal-os/vault.ts` | `Vault` 服务：增删改查、卡片请求、一次性查看、解析引用、遮挡集合、审计、到期清理 |
| `server/personal-os/vault.test.ts` | 服务测试，包括“明文不落库”的检查 |
| `src/personal/components/SecretCards.tsx` | 填写卡、查看卡、阅后即焚倒计时，聊天和 NexAgent 共用 |
| `src/personal/SecretsSettings.tsx` | 设置 → 密钥 |
| `src/personal/secrets-client.ts` | 前端接口、带过期的复制、防截屏开关、页面隐藏时焚毁 |
| `apps/apple/Shared/SecretViews.swift` | Apple 原生的两种卡片和倒计时 |
| `apps/apple/NexBotMac/SettingsSecretsPane.swift`，以及 iOS 设置里对应的一节 | Apple 设置页 |
| `docs/verification/nexbot-secrets-dev-20261130.md` | 开发阶段的隔离验证记录（不是发布记录） |

### 修改

| 文件 | 改动 |
|---|---|
| `server/personal-os/store.ts` | 接入迁移 66、67 |
| `server/personal-os/policy.ts` | 加入 `secret.*` 动作；校验参数；只允许在指定参数里写引用；域名绑定触发审批 |
| `server/personal-os/approval-rules.ts` | 域名不符的审批不能“记住” |
| `server/personal-os/tool-catalog.ts`、`request-prompt.ts` | 工具说明和常驻规则（设计 §7） |
| `server/personal-os/runtime.ts` | 执行 `secret.*`；`web.fetch` 注入和遮挡；发卡片消息 |
| `server/personal-os/devices.ts` | 下发时附 `secretMaterial`；回传结果先遮挡再落库 |
| `server/personal-os/node.ts`（设备端） | 接收 `secretMaterial`（不记日志）；注入环境变量或输入文字；结果遮挡；声明支持此能力 |
| `server/personal-os/web-fetch.ts` | 接收替换好的请求头和请求体，结果遮挡 |
| `server/personal-os/computer.ts` | `type_text` 和 `set_value` 支持整值引用 |
| `server/personal-os/agents.ts` | 消息投影里挂上卡片字段；系统输入唤醒 |
| `server/personal-os/index.ts` | `/api/secrets*`、`/api/secret-requests/*` 接口；组装 `Vault`；到期清理定时器 |
| `server/personal-os/feishu/module.ts` | 出站遮挡；判断任务是否来自对外渠道 |
| `shared/cli-agents.ts` | 请求类型新增 `secret-fill` 和 `secret-reveal`；新增 `cli.secret.call` 和 `cli.secret.result` 两种线路消息 |
| `server/personal-os/cli-agents-node/hooks.ts`、`bridge.ts` | 管道处理 `kind:"secret"`，经设备桥转发 |
| `server/personal-os/cli-agents/hub.ts`、`team.ts` | 把调用交给 Vault；由 Core 发起的请求卡；用户填完后叫醒会话；`nex guide` 加“凭据”一节 |
| `server/personal-os/cli-agents-node/team-cli.ts` | `NEX_CLI_SOURCE` 增加 `nex secret`；`NEX_MCP_SOURCE` 增加 `nex_secret_*` |
| `shared/cli-team.ts` | `parsePureNexCommand` 把 `secret run` 判为不纯 |
| `server/personal-os/cli-agents-node/plugin/skills/nex/SKILL.md` | 加“凭据”一节 |
| `src/personal/AgentDesktop.tsx` | `AgentMessage` 在消息带 `secret` 字段时渲染卡片 |
| `src/personal/panels.tsx` | 设置里新增“密钥”分类 |
| `src/personal/cli-agents/RequestCard.tsx` | 渲染两种密钥卡 |
| `electron/nex-client-preload.cjs`、Electron 主进程 | `copySensitive`、`setContentProtection` |
| `src/personal/android-bridge.ts`、`android/app` 原生代码 | `FLAG_SECURE` 开关；复制时标记敏感内容 |
| `apps/apple/Packages/NexClientKit`：`Protocol/Entities.swift`、`Sync/WorkspaceActions.swift`、`CliAgents/CliAgentModels.swift` 等 | 实体、接口、请求类型 |
| `apps/apple/NexBotiOS/MessageRow.swift`、`apps/apple/NexBotMac/ConversationView.swift`、Apple 端 NexAgent 请求卡视图 | 渲染卡片 |
| `docs/verification/README.md` | 链接验证记录 |

## 2. 公共类型和函数（`shared/secrets.ts`）

```ts
export type SecretFieldType = "text" | "email" | "url" | "password" | "multiline";
export interface SecretField { key: string; label: string; type: SecretFieldType; required?: boolean; default?: string; placeholder?: string }
export interface SecretForm { fields: SecretField[] }                    // 1–8 个字段
export type SecretRequestKind = "fill" | "reveal";
export type SecretRequestStatus = "pending" | "provided" | "dismissed" | "superseded" | "expired" | "revealed";
export interface SecretCardView {                                         // 消息和 NexAgent 卡片共用；不含值
  requestId: string; kind: SecretRequestKind; itemId?: string; scene: string; form: SecretForm;
  status: SecretRequestStatus; update: boolean; expiresAt: number; decidedAt?: number; decidedDevice?: string;
}
export const SECRET_ID_RE = /^sec_[a-z2-7]{12}$/;
export const SECRET_TEMPLATE_RE = /\{\{secret:(sec_[a-z2-7]{12})\.([a-z][a-z0-9_]{0,31})\}\}/g;
export function validateSecretForm(input: unknown): SecretForm;          // 规则见设计 §5；default 和 placeholder 过密钥正则
export function validateScene(input: unknown): string;                    // ≤60 字，过密钥正则
export function looksSecret(text: string): boolean;                       // 和 assistant-memory.ts 的正则一致，挪到这里共用
export function parseSecretRef(ref: string): { itemId: string; field: string };   // 解析 "sec_x.field"
export function secretRefsIn(value: unknown): { itemId: string; field: string }[]; // 递归找出所有引用
export interface MaskEntry { value: string; label: string }               // label 形如 "DeepSeek API·API Key"
export function maskVariants(value: string): string[];                    // 原文、base64、base64url、encodeURIComponent、JSON 转义
export function maskText(text: string, entries: MaskEntry[]): { text: string; count: number };
export function maskDeep<T>(value: T, entries: MaskEntry[]): { value: T; count: number };   // 只改字符串叶子
export class StreamMasker { constructor(entries: MaskEntry[]); push(chunk: string): string; flush(): string }
// 流式遮挡：保留最长变体长度减 1 的尾部，跨分块也能替换
```

遮挡规则：

- 长度不足 4 的值不遮挡。
- 先替换最长的变体。
- 替换成 `[密钥:场景·字段]`；对外渠道替换成 `[已隐藏]`。

`nex.mjs` 不能带依赖，所以要把 `StreamMasker` 和 `maskVariants` 内联一份进 `NEX_CLI_SOURCE`。再写一个测试，拿同一组输入比对内联版和 `shared` 版的输出必须一致，以免两边各改各的。

## 3. 里程碑

### M0：准备

1. 把工人分支对齐到 `main`。工人分支是新建的，还没有提交，可以直接 `git reset --hard main`。然后确认 `git log -1` 是 `00ff3b27` 或更新的提交。
2. 把设计和本方案复制进分支：`docs/design/nexbot-secrets.md` 和 `docs/plans/2026-11-30-nexbot-secrets-implementation.md`，来源路径见任务说明。提交一次。
3. 安装依赖（`corepack pnpm install --frozen-lockfile`）后跑一次 `pnpm typecheck`，记下基线：开工前就存在的错误，后面不算在这次改动头上。

### M1：数据和 Vault 服务

- `vault-schema.ts`：建表 SQL 照抄设计 §4（`vault_items`、`vault_requests`、`vault_events`），再加两个触发器：这三张表变更时写 `sync_events('state')`。
- `store.ts`：在 64 后面加 65。写法照 63 和 64：用 `this.transaction`，执行建表，写 `schema_migrations` 并带 checksum。
- `vault.ts`：`class Vault`，构造参数是 `(store: CoreStore, changed: () => void, now = Date.now)`。
  - **ID**：`sec_` 加 12 位小写 base32；请求 ID 用 `store.ts` 的 `id()`。
  - **加密**：`store.encrypt(JSON.stringify({ v: 1, item, values }))`；解密后核对 `item` 一致，不一致就报错，并且不带内容。
  - **元数据**：`list(query?)`、`get(id)`。只返回元数据，`query` 对场景和字段名做包含匹配。
  - **填写卡**：`createFill({ requester, scene, form, itemId?, expectedVersion?, conversationId?, toolCallId? })`。
    - 新建时如果撞上同名的现存场景，报“已有同名场景 sec_…，如需更新请传 secretId”。
    - 同一个发起方、同一个场景下还在等待的卡，标为 `superseded`。
    - 同一对话里同时等待的卡不超过 3 张。
    - 24 小时后过期。
  - **查看卡**：`createReveal({ requester, itemId, conversationId?, toolCallId? })`，10 分钟后过期。
  - **提交**：`submit(requestId, values, { sessionId, deviceName })`。
    - 校验状态是 pending 且未过期；校验必填和格式（`email`、`url`）；总长度不超过 16 KB。
    - 更新时，空值表示保留原值；新增的字段必填。
    - 写入 `secrets` 和 `vault_items`，版本号加 1，请求改为 `provided`，记审计。
  - **取消**：`dismiss(requestId, session)`。
  - **一次性查看**：`revealOnce(requestId, session)`。用一条 `UPDATE vault_requests SET status='revealed' … WHERE id=? AND status='pending' AND expires_at>?`；影响 0 行就返回 409。成功后返回 `{ values, form, scene }`，记审计，并限流：每人每小时 20 次。
  - **设置页查看**：`ticket(itemId, session)` 生成一张 `requester='user'` 的查看请求，供设置页使用。
  - **改动**：`patch(id, { expectedVersion, scene?, form?, values? })`、`rename`、`softDelete`、`restore`，都检查版本号。
  - **清理**：`purge(now)` 删除软删除超过 30 天的条目，以及对应的 `secrets` 行；把过期的请求标为 `expired`。
  - **解析引用**：`resolve(refs, actor, sink, channel)` 返回 `{ material: Map<"sec_x.field", string>, mask: MaskEntry[] }`。条目已删除或字段不存在时，报“密钥已删除”或“密钥字段不存在”。写 `vault_events(use)`，更新 `last_used_at`。
  - **全量遮挡集合**：`allMaskEntries()` 供飞书出站用。在内存里缓存，最多 60 秒，任何变更都让缓存失效。
  - **审计**：`audit(itemId, actor, action, extra)`，只写元数据。
- `vault.test.ts` 要覆盖：
  - 迁移在空库和旧库上都能跑；
  - 增、改、删、恢复，以及版本冲突；
  - 同名报错、待填卡被新卡取代、待填卡数量上限；
  - 一次性查看第二次返回 409，并发两次只有一次成功；
  - 过期和清理；
  - **金丝雀**：写入 `NEXBOT-CANARY-<uuid>` 后，把整个库文件连同 `-wal` 当二进制读出来，搜不到明文。

### M2：引用、注入和遮挡

- **`policy.ts` 的 `evaluateTool`**：
  - 用 `secretRefsIn(args)` 找出全部引用，只允许出现在下面三处：
    - `device.exec` 的 `secretEnv`：值写 `sec_x.field`，键是环境变量名，要匹配 `^[A-Za-z_][A-Za-z0-9_]{0,63}$`，最多 16 个；
    - `web.fetch` 的 `headers` 和 `body`：模板写法 `{{secret:…}}`；
    - `device.computer` 的 `type_text` 和 `set_value`：`parameters.text` 整个值是一个模板。
  - 出现在其他任何位置都报“该参数不支持密钥引用”。
  - 引用的条目必须存在且没有删除。
  - **域名绑定**：`web.fetch` 带了某条密钥，而这条密钥有 `url` 字段、目标地址又不同源时，返回 `approvalRequired = true`，并附 `secretOriginMismatch` 标记。
- **`approval-rules.ts`**：带 `secretOriginMismatch` 的审批不能写“记住”规则。审批卡显示“使用密钥「场景」· 目标域名不一致”。
- **审批卡和工具步骤的显示**：参数里的引用显示成“🔑 场景 · 字段名”。`tool_calls.arguments_json` 里仍然存原样的引用。
- **`devices.ts` 的 `executeNow`**：
  - 下发前调用 `vault.resolve`，把 `secretMaterial: { env?: Record<string,string>, text?: string }` 加进发往设备的 `{ type: "call", … }` 消息。这个字段不进 `canonicalEnvelope`，不进 `argumentHash`，也不写 `device_calls`。
  - 设备回传结果后，先 `maskDeep` 再写 `device_calls.result_json` 和 `tool_calls.result_json`，并在结果里加 `masked: n`。
  - 设备没有声明支持 `secretMaterial`（见下一条）时，直接报“请更新客户端后再使用密钥”，不下发。
- **`node.ts`（设备端）**：
  - 在 `supported` 里加一项能力标记，例如 `"secret-material"`，Core 据此判断。
  - 收到 `call` 时，`secretMaterial` 只存在内存里，`node_calls` 日志不记录它。
  - `device.exec`：`this.command(command, root, timeout, signal, env)`，把 env 合并进子进程环境。
  - `device.computer`：把 `parameters.text` 换成明文后再执行。
  - 返回前用同一组值做一次 `maskDeep`，然后丢弃明文。
  - 重新投递时由 Core 重新下发明文，设备不缓存。
- **`web-fetch.ts` 和 `runtime.ts`**：`runtime.execute` 碰到 `web.fetch` 时，先 `resolve`，用替换后的参数调 `webFetch`，结果 `maskDeep` 之后再交给 `resolveCall`。`tool_calls` 里仍然只有模板。
- **`computer.ts`**：只有 `type_text` 和 `set_value` 两个操作接受模板。
- **测试**：
  - `policy` 拒绝写错位置的引用；域名绑定触发审批而且不能记住；
  - `devices` 下发的消息里有 `secretMaterial`，但参数哈希和 `device_calls` 里没有明文；
  - `node` 能注入环境变量，结果已遮挡，日志库里没有明文；
  - `web.fetch` 打一个本地回显服务，结果已遮挡。

### M3：助手工具、卡片消息、HTTP 接口、唤醒

- **工具**：`policy.ts` 的 `actions` 加入 `secret.list`、`secret.request`、`secret.reveal`、`secret.rename`、`secret.delete`。`RECOVERABLE_TOOLS` 只加 `secret.list`。`secret.delete` 在标准模式下要审批，规则同 `memory.delete`。
- **`runtime.ts` 执行**：
  - `secret.list`：返回元数据。
  - `secret.request` 和 `secret.reveal`：判断是否对外渠道（M4）。不是的话，创建请求，再在当前任务的对话里插一条助手消息，写法同 `html.render`：`store.message(...)` 加 `onResult`。
    - 消息正文：`请填写「场景」` 或 `查看「场景」`；source 是 `secret:<requestId>`。
    - 回写 `vault_requests.message_id`。
    - 工具结果是 `{ requestId, status: "pending" }`，没有值。
  - `secret.rename` 和 `secret.delete`：直接调 Vault。
- **`agents.ts` 消息投影**（第 674 行附近，`job_id` 挂载的地方）：用 `message_id` 关联 `vault_requests`，给消息加 `secret: SecretCardView`。
- **唤醒**：提交或取消后，给发起的助手、在卡片所在的对话里，加一条**系统输入**，触发新一轮：
  - 提交：`[密钥已保存] 「场景」sec_… 字段：a, b`；
  - 取消：`[用户取消了密钥填写] 「场景」`。

  先找现有的系统输入入口：`jobs.ts` 的 `input(..., "system")` 用的是哪条，主对话有没有等价的。没有就在 `AgentModule` 加 `systemInput(botId, conversationId, content, sourceKey)`：发一条 `role='system'`、`kind='activity'` 的消息，然后让 `runtime.input` 起一轮，并且按 sourceKey 去重。这条系统消息在 UI 里显示成一行活动标记，或者直接隐藏，因为卡片本身已经显示了状态。
- **`index.ts` 接口**：路由表见设计 §10。
  - 放在需要登录的路由段里，并检查 `session.user_id === store.owner`。
  - 响应头一律 `Cache-Control: no-store`。
  - 出错时只返回固定的中文错误，不回显请求体。
  - 这些路径不进任何请求日志。如果有统一的请求日志，就加排除。
  - 设备令牌、Node 令牌、`stock_` 令牌和飞书回调都不能访问。
- **其余**：
  - `tool-catalog.ts`：加入设计 §7 的条目，再给 `device.exec`、`web.fetch`、`device.computer` 的说明各补一句引用写法。
  - `request-prompt.ts`：加设计 §7 的常驻规则。
  - `assistant-memory.ts`：改成用 `shared` 里的 `looksSecret`。
  - 到期清理：复用现有的维护定时器；没有就在 `index.ts` 加一个 `unref` 的定时器，每 10 分钟调一次 `vault.purge`。

### M4：对外渠道（飞书）

- **判断来源**：`feishu/module.ts` 导出 `isExternalTask(taskId)`，沿用 `mappingFor` 的追溯方式：根任务和后台任务的来源任务都算。注入给 runtime 和 Vault 使用。
- **对外渠道里的任务**：
  - `secret.request` 和 `secret.reveal` 不发卡，返回 `{ blocked: "external_channel" }`；
  - 使用时 `vault_events.channel` 记为 `'feishu'`。
- **出站遮挡**：在 `FeishuModule` 里给 `api.request` 包一层，凡是带请求体的调用，先用 `vault.allMaskEntries()` 遮挡（标签用 `[已隐藏]`）再发。这样 `sendRaw`、`tools.ts`、`delivery.ts` 所有出站路径都会经过。命中时记一条审计，只记次数，不记内容。
- **系统提示**：对外渠道的回合里，常驻规则加一句“不提任何密钥的场景、字段或内容”。
- **测试**：用 `server/personal-os/testing/fake-feishu.ts` 验证：
  - 从飞书发起的查看请求，飞书收到的内容里没有卡片、场景名和值；
  - 让助手回显注入后的结果，飞书收到的是 `[已隐藏]`。

### M5：Web 界面（同时用于 Web、Windows、Android）

- **`SecretCards.tsx`**：
  - **填写卡**：按 `form` 渲染输入框，`password` 和 `multiline` 遮罩，密码框可以切换显示。必填项和格式错误在输入框下方提示。提交失败时保留输入；成功或卸载时清空状态。更新卡的输入框占位文字是“不修改”。
  - **查看卡**：未查看时只显示场景、字段名和“查看”按钮。点击后调接口，值只放在 `useState` 里，倒计时 30 秒，每个字段有“复制”按钮，另有“隐藏”按钮。
    - 焚毁条件：倒计时结束、点隐藏、`visibilitychange` 变成 hidden、组件卸载。
    - 焚毁后显示“已查看 HH:mm · 已焚毁”。别的设备看过的显示“已在 <设备> 查看”。
  - 已结束的卡（provided、dismissed、superseded、expired）只显示一行状态。
  - 文字保持简洁，不加说明段落。
- **`secrets-client.ts`**：
  - `copySensitive(text)`：有 Electron 的 `window.nexClient.copySensitive` 就用它（主进程 30 秒后检查剪贴板，内容没变就清空）；在 Android 上走桥接，复制时标记敏感内容；都没有就用 `navigator.clipboard`，30 秒后尽力清空。
  - `setRevealProtection(on)`：Electron 调 `setContentProtection`，Android 调 `FLAG_SECURE`；纯网页什么都不做。
  - 值不进 localStorage、IndexedDB、任何请求缓存，也不进错误上报。所以 `error-report.ts` 要确认不会附带组件状态。
- **`AgentDesktop.tsx`**：`AgentMessage` 遇到 `m.secret` 时渲染卡片，放在 `job_state` 分支附近。
- **`panels.tsx` 和 `SecretsSettings.tsx`**：
  - 新增分类“密钥”，图标用 lucide 的 `KeyRound`。
  - 列表：场景、字段名、最近使用时间，支持搜索。
  - 每行的操作：查看（先建查看票，再用查看卡同样的组件）、编辑（改场景，增删字段，改值，值留空表示不改）、删除。
  - 底部折叠“最近删除”，可以恢复。
  - 详情显示最近 20 条使用记录，包括渠道。
- **Electron**：`nex-client-preload.cjs` 暴露两个方法，由主进程 IPC 实现。
- **Android**：`android-bridge.ts` 加方法；`android/app` 里的原生代码实现 `FLAG_SECURE` 开关和敏感复制。版本号不动。
- **测试**：`src/personal` 下写卡片的状态机测试：倒计时焚毁、隐藏时焚毁、第二次查看提示。

### M6：NexAgent（`nex secret`）

- **线路类型（`shared/cli-agents.ts`）**：
  - `CliRequestKind` 加 `"secret-fill"` 和 `"secret-reveal"`，请求上挂 `secret: SecretCardView`；
  - `DeviceCliMessage` 加 `{ type: "cli.secret.call", callId, ref, command, args }`；
  - `CoreCliMessage` 加 `{ type: "cli.secret.result", callId, ok, data?, error? }`；
  - 解析器和长度上限一起补上。
- **设备端**：
  - `hooks.ts`：管道收到 `kind: "secret"` 时，按 `onTeamPipe` 的方式处理，但用 `isLive` 判断（不要求在协作模式里）。调 `options.secretCall`。不记录正文。
  - `bridge.ts`：发 `cli.secret.call`，收 `cli.secret.result`，按 callId 配对。
- **Core**：
  - `hub.ts`：处理 `cli.secret.call`，交给 index.ts 注入的处理函数。设备对应的工作区 Vault 由处理函数找到。
  - 处理函数在 `team.ts` 旁边新建，或者新建 `cli-agents/secrets.ts`。命令：`list`、`show`、`request`、`reveal`、`material`（给 `run` 用）、`put`、`rename`、`delete`。
  - principal 是 `cli-session:<deviceId>:<sessionKey>`。
  - `material` 返回 `{ env, mask }`，只经这一条通道返回，不写任何账本。
- **卡片**：
  - Core 发起的请求卡要出现在 NexAgent 会话界面：沿用浏览器端现有的请求列表结构，由 hub 维护待处理的 Core 请求并推给浏览器。用户的操作走 `/api/secret-requests/*`。处理完以后 hub 移除卡片并广播。
  - `delete` 和 `put --update` 的确认，复用现有 `permission` 卡的样式。
- **叫醒**：用户提交后，用协作的叫醒路径（工作台 outbox，等会话空闲）向发起的会话输入一行：`[NexBot] 密钥「场景」已保存（sec_…），用 nex secret run 使用`。
- **`team-cli.ts` 的 `NEX_CLI_SOURCE`**：命令见设计 §8.1。
  - `request`：默认立即返回；`--wait` 最长 540 秒。
  - `run`：
    1. 先取 `material`；
    2. 用 `child_process.spawn`，`stdio: ["inherit", "pipe", "pipe"]`，`env` 是当前环境加上注入的变量；
    3. 子进程的 stdout 和 stderr 各走一个内联的 `StreamMasker`；
    4. 退出码原样返回；
    5. 明文不落盘。

    环境变量名：默认把字段 key 转成大写；给了 `--env` 就只注入列出的字段。
  - `put`：从 stdin 读 JSON 格式的值。
- **`NEX_MCP_SOURCE`**：加 `nex_secret_list`、`nex_secret_show`、`nex_secret_request`、`nex_secret_reveal`、`nex_secret_rename`、`nex_secret_delete`，不提供 `run`。
- **`shared/cli-team.ts`**：`parsePureNexCommand` 把 `nex secret run` 判为不纯，其他 `nex secret` 子命令仍然可以自动放行。补测试。
- **文档**：`team.ts` 里 `nex guide` 的文字和 `SKILL.md` 都加“凭据”一节，内容见设计 §7、§8。
- **测试**：
  - 内联版和 `shared` 版遮挡结果一致；
  - `run` 的输出遮挡跨分块也生效；
  - `parsePureNexCommand`；
  - hub 的处理函数：会话令牌无效时拒绝；`material` 不进日志。

### M7：Apple 原生

- **NexClientKit**：
  - `Entities.swift`：消息加上可选的 `secret` 字段，结构同 `SecretCardView`；
  - `WorkspaceActions.swift`：提交、取消、查看、查看票，以及设置页的增删改查接口；
  - `CliAgentModels.swift`：新的请求类型；
  - 补对应的协议解码测试。
- **`Shared/SecretViews.swift`**：填写卡、查看卡，30 秒倒计时，进后台立即焚毁。
  - 复制：iOS 用 `UIPasteboard`，带 `.localOnly` 和 `.expirationDate`；macOS 用 `NSPasteboard`，写入 `org.nspasteboard.ConcealedType`，30 秒后检查 `changeCount` 没变才清空。
  - 显示期间：macOS 设 `window.sharingType = .none`；iOS 在 `scenePhase` 变为非 active 时加遮罩。
- **渲染位置**：iOS `MessageRow.swift`、Mac `ConversationView.swift`，以及 Apple 端 NexAgent 请求卡对应的视图。
- **设置**：Mac 新增 `SettingsSecretsPane.swift` 并在 `SettingsView.swift` 注册；iOS 在设置列表里加对应的一节。
- **构建和测试**（AGENTS.md）：
  1. `ssh mac-air`，新建临时目录，`scp` 或 `rsync` 拷入源码，把 CRLF 转成 LF。
  2. 在临时目录跑 `corepack pnpm install --frozen-lockfile` 和 `node scripts/build-nexbot-icons.mjs`。
  3. 编译 Mac 和 iOS 目标；跑 NexClientKit 的 Swift 测试，只跑相关的。
  4. 需要模拟器时用 `xcrun simctl create` 新建专用的一台。
  5. 结束后删除模拟器和临时目录。

  不碰用户现有的检出目录，也不用用户正在运行的模拟器。

### M8：隔离验证和记录

按设计 §14 做一遍：

- 起一个隔离的 Core：临时数据目录，配 `fake-identity`、`fake-feishu`、`fake-personal-memory`，加上本地回显 HTTP 服务。参考 `docs/verification/core-service-thin-shell.md` 和 `client-device-executor.md` 的做法。
- 设备端 Node 也用临时目录。
- 用金丝雀值走完设计 §14 的 1–6 项：填写、使用、查看、更新、删除、飞书、`nex secret run`。
- 最后对以下全部做全文搜索，结果必须为零：Core 库及其 `-wal`、Node 日志库、Core 和 Node 日志、假 Hindsight 收到的载荷、假飞书收到的请求、SSE 和同步载荷。
- 跑静态检查：`pnpm lint`、`pnpm typecheck`、多语言校验。

记录写进 `docs/verification/nexbot-secrets-dev-20261130.md`，并在 `docs/verification/README.md` 里加链接。内容包括：

- 做了哪些检查，每项是通过还是失败；
- 哪些没能验证，以及原因（例如 Android 真机、Windows 打包版没有测）；
- 搜索金丝雀用的命令和结果。

## 4. 风险和注意事项

- **旧版设备客户端**：设备上的 Node 不认识 `secretMaterial` 时，Core 必须拒绝下发，否则命令会在没有环境变量的情况下跑起来。
- **重新投递**：设备掉线后重新投递时，由 Core 重新解析明文；设备只缓存结果，不缓存明文。
- **遮挡的边界**：遮挡只覆盖常见编码，不承诺能挡住存心外传的 Agent。按设计 §11，把这一点写进 `nex guide`。
- **TTY**：`nex secret run` 的子进程拿不到 TTY，交互式程序要在 guide 里说明。
- **迁移演练**：迁移 66、67 部署前，要在每个账号的数据库副本上演练（AGENTS.md）。本任务不部署，但迁移要写成可以在旧库上重复执行而不出错。
- **不要用固定的“使用授权”**：用户已经决定所有 Agent 都能用，审批只来自现有的危险规则和域名绑定（设计 §15）。
