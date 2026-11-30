# NexBot 密钥功能（M0–M8）：开发隔离验证记录（2026-11-30）

- 分支：`team/nex-bot-3-field-agent-01e033/agy-2`
- 基线：`main`（`00ff3b27`）
- 依据文档：
  - [设计方案](../design/nexbot-secrets.md)（冲突处以 §15 用户决定为准）
  - [技术方案](../plans/2026-11-30-nexbot-secrets-implementation.md)

## 1. 里程碑提交清单

| 里程碑 | 内容 | 状态 | 提交号 |
|---|---|---|---|
| M0 | 对齐 `main` 基线、迁入设计/技术方案、安装依赖与基线类型检查 | 完成 | `fc54a8d2` |
| M1 | 共享契约（`shared/secrets.ts`）、迁移 65 与 Vault 加密存储/掩码引擎 | 完成 | `ac2d7c37` |
| M2 | 策略槽位校验、同源域名绑定、审批脱敏与禁用始终允许、DCP 瞬态 `secretMaterial` 与双端遮挡 | 完成 | `bed4155b` |
| M3 | `secret.*` 5 个工具、HTTP API（`Cache-Control: no-store`）、消息卡片投影与唤醒 | 完成 | `1e415961` |
| M4 | 飞书等对外渠道封闭（拦截卡片、内部注入记 `channel='feishu'`、外发统一替换为 `[已隐藏]`） | 完成 | `3f9ba1f2` |
| M5 | Web 聊天卡片与「设置 › 密钥」、Electron 30 秒敏感剪贴板与防截屏、Android 桥接与 `FLAG_SECURE` | 完成 | `1f15d92f` |
| M6 | NexAgent `nex secret` CLI / MCP、独立会话卡片与唤醒、`run` 流式分片遮挡与权限护栏 | 完成 | `a49f29f0` |
| M7 | Apple（macOS / iOS）原生 SwiftUI 卡片、设置页、防截屏/退后台焚毁与 `NexClientKit` 协议 | 完成 | `1d75f2f9` |
| M8 | 隔离端到端全链路验证、金丝雀全文/二进制扫描、全量静态检查与验证记录 | 完成 | 本提交 |

## 2. 定向测试与静态检查记录

### 2.1 TypeScript / Vitest 定向测试

| 命令 | 结果 |
|---|---|
| `pnpm exec vitest run shared/secrets.test.ts server/personal-os/vault.test.ts` | 通过（18/18） |
| `pnpm exec vitest run server/personal-os/secrets-m2.test.ts server/personal-os/approval-rules.test.ts` | 通过（7/7）；M8 修复 `node.ts` lint 警告后复跑 `secrets-m2.test.ts` 再次通过 |
| `pnpm exec vitest run server/personal-os/secrets-m3.test.ts server/personal-os/policy-defaults.test.ts server/personal-os/tool-catalog.test.ts` | 通过（13/13） |
| `pnpm exec vitest run server/personal-os/secrets-m4.test.ts` | 通过（2/2） |
| `pnpm exec vitest run src/personal/components/SecretCards.test.ts` | 通过（5/5） |
| `pnpm exec vitest run server/personal-os/cli-agents/secrets.test.ts src/personal/cli-agents/requests.test.ts` | 通过（23/23） |
| `pnpm exec vitest run server/personal-os/secrets-m8-e2e.test.ts` | 通过（2/2） |

### 2.2 Apple（macOS / iOS）隔离构建与测试（`ssh mac-air`）

在 `mac-air` 创建新鲜临时目录 `/tmp/nex-secrets-m7.azOAAY`，将源码转换 CRLF → LF，并使用 `xcrun simctl create` 创建专用模拟器 `DB15B905-2DF1-461F-A552-2267F8FE934C`（`iPhone-16-Pro` / `iOS-18-6`），未触碰用户已有检出目录与运行中模拟器：

| 步骤 | 命令 | 结果 |
|---|---|---|
| Swift 单元测试 | `swift test --filter SecretsTests`（`apps/apple/Packages/NexClientKit`） | 通过（4/4，0 failures） |
| 生成工程 | `xcodegen generate`（`apps/apple`） | 成功 |
| macOS 构建 | `xcodebuild -project NexBot.xcodeproj -scheme NexBotMac -configuration Debug -derivedDataPath build/native -destination 'platform=macOS' build CODE_SIGN_IDENTITY=-` | `** BUILD SUCCEEDED **` |
| iOS 模拟器构建 | `xcodebuild -project NexBot.xcodeproj -scheme NexBotiOS -configuration Debug -derivedDataPath build/native -destination "platform=iOS Simulator,id=$SIM_ID" build CODE_SIGN_IDENTITY=-` | `** BUILD SUCCEEDED **` |
| 环境清理 | `xcrun simctl delete "$SIM_ID"` 与 `rm -rf "$TMP_DIR"` | 已确认删除临时目录与专用模拟器 |

### 2.3 静态检查（Pre-push 门禁）

| 命令 | 结果 |
|---|---|
| `pnpm lint`（`oxlint --deny-warnings .`） | 通过（1311 个文件，0 warnings，0 errors） |
| `pnpm typecheck`（`tsc -b && tsc -p tsconfig.server.json`） | 通过（exit 0） |
| `pnpm i18n:check`（`node scripts/generate-locale.mjs --check`） | 通过（10 种语言、3686 条目录校验有效） |

## 3. 金丝雀全文与二进制检索结果（`secrets-m8-e2e.test.ts`）

在隔离临时目录内启动一次性 Core、真实 `DeviceNode`、模拟 Hindsight 服务、假飞书服务、假模型、本地同源/异源回显服务、实时 `/api/events` SSE 订阅与独立 `nex.mjs` 子进程，生成两个带特殊字符的金丝雀值（主流程金丝雀与 NexAgent 金丝雀），完整走完：

1. 聊天填写卡创建 → HTTP 提交（`no-store`）→ 助手唤醒 → `device.exec`（`secretEnv` 注入，stdout 原文/Base64/URL 编码全部遮挡 `masked >= 3`）→ 同源 `web.fetch` 自动执行与响应遮挡 → `secret.reveal` 一次成功（`ttlMs = 30000`）+ 二次 409；
2. 第二个助手免授权卡直接复用同一密钥并分别审计；异源 `web.fetch` 触发审批且 `remember_disabled = true`、拒绝 `remember = true`、单次批准后放行；
3. 设置页 `PATCH` 更新 → `DELETE` 软删后拦截调用 → `POST /restore` 恢复；
4. 假飞书私聊拦截 `secret.request`/`secret.reveal`（`external_channel`）、内部 `web.fetch` 注入记 `channel = 'feishu'`；独立用例验证模型故意回显金丝雀及 Base64 时，飞书外发替换为 `[已隐藏]` 且 `vault.feishu.mask` 仅审计命中次数；
5. NexAgent 非协作会话下校验 `nex secret run` 不走自动放行、填写卡提交后唤醒原会话、`nex secret run` 跨分片遮挡 stdout/stderr 并保留退出码 `7`。

对上述两枚金丝雀的 **4 种编码形态**（原始 UTF-8、`base64`、`base64url`、`encodeURIComponent`）执行扫描，结果全部为 **0 命中**：

- Core 临时目录全部文件（关闭前含 `core.db`、`core.db-wal`、`core.db-shm` 及关闭合并 WAL 后）：**0 命中**
- DeviceNode 临时目录全部文件（关闭前后含 `node.db`、`node.db-wal`）：**0 命中**
- 模拟 Hindsight 收到的全部写入请求体（实测已收到写入请求 > 0）：**0 命中**
- SSE `/api/events` 全部实时事件帧（实测已收到帧 > 0）：**0 命中**
- `GET /api/state` 与两个助手的 `GET /api/agents/messages` 响应载荷：**0 命中**
- 假飞书服务收到的全部 `sent` 与 `apiCalls` 请求（含外发拦截用例）：**0 命中**
- `nex secret request` / `nex secret run` 子进程 stdout / stderr 与会话唤醒文案：**0 命中**

## 4. 未能验证的项目及原因

1. **Android 原生打包与真机/模拟器实测**：改动了 `WorkspaceScreen.kt`（API 33+ `EXTRA_IS_SENSITIVE` 剪贴板 30 秒清理与 `FLAG_SECURE`）与 `WorkspaceTransport.kt`（补齐 `PATCH`/`DELETE`），按开发阶段禁止构建打包的约束，未执行 `./gradlew :app:assembleDebug` 与模拟器手测。
2. **Electron 桌面端打包与真机手测**：改动了 `electron/nex-client-preload.cjs` 与 `electron/nex-client-main.mjs`（`copySensitive` 与 `setContentProtection`），未执行桌面安装包构建与窗口录屏实测。
3. **Apple 端 UI 渲染测试与真机交互**：已在 `mac-air` 完成 `SecretsTests` 单测及 `NexBotMac` / `NexBotiOS` 双端编译，但未执行 `RENDER_TESTS=true` 截图测试，也未在真实窗口/模拟器内人工点按验证系统剪贴板 30 秒清理、窗口防录屏（`sharingType = .none`）和 iOS 退后台瞬间焚毁。
4. **全量测试套件**：按任务要求仅执行新增与改动相关的定向测试文件，未跑全量 Vitest / Swift / Gradle 套件。

## 5. 与设计方案的细微偏差及原因

1. **冲突裁决遵循设计方案 §15**：全用户共享免首次授权卡、飞书等对外渠道完全封闭仅内部注入并外发脱敏、查看明文展示 30 秒 / 查看卡有效 10 分钟。
2. **工具目录 Token 预算适配**：为满足既有 `tool-catalog.test.ts` 的常驻提示词与声明预算（`< 800` / `< 1400` tokens），`secret.request` 的 `fields` schema 采用通用对象数组并在帮助说明中描述字段规范，`secret.reveal` 通过 `tool.search` 与系统提示词发现而不占常驻 `brief` 配额。
3. **Android 传输层补齐 `PATCH`/`DELETE` 与 `DELETE` 参数兼容**：原 `WorkspaceTransport.kt` 未开放 `PATCH`/`DELETE`，为支持 Android 内嵌 Web 设置页编辑/删除密钥做了补齐；同时 Core 的 `DELETE /api/secrets/:id` 兼容 query 参数与 JSON body 传递 `expectedVersion`。
4. **NexAgent 查看卡关闭滞留窗口延长至 35 秒**：点击查看后 Core 会立即原子关闭该请求，为避免 30 秒倒计时在 4 秒后被列表卸载，Web（`requests.ts`）与 Apple（`CliAgentLogic.swift`）对 `secret-reveal` 类型将已关闭卡片保留 35 秒。
5. **M8 飞书故意回显测试独立建例**：为避免测试中故意让假模型直接输出明文污染主用例 `agent_messages`，将其拆为同文件第二个独立隔离用例，分别验证“真实链路全目录 0 明文”与“模型异常回显时飞书外发强制脱敏”。
