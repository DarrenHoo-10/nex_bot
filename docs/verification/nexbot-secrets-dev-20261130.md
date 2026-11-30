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
| M8 | 隔离端到端全链路验证、金丝雀全文/二进制扫描、全量静态检查与验证记录 | 完成 | `8caebaaf` |
| 审查修复 P0 | 修复 `codex-1` 审出的 P0-1 至 P0-8（重定向同源校验、运行时全接收端回显遮挡、CLI 会话校验、`--fields` 共用解析、飞书 URL/键名拦截、先遮挡再分卡截断、流式先遮挡再限长、重连能力绑定连接）及回归测试 | 完成 | `0181c8b1` |
| 审查修复 P1 | 修复 P1-1 至 P1-15（迁移 66 填写卡乐观锁、删除助手关闭卡片并解绑消息、事务持久化 `vault_wakeups` 恢复与重试、系统输入保留 `system` 角色、Web/Apple 查看请求前后台竞态与 macOS 失焦焚毁、Android 进程级剪贴板清理、Web/Apple 多行遮罩编辑器、飞书间接来源递归追溯、涉及密钥审批禁止经飞书展示与操作、`secret run` 空可选字段与信号转发语义、恢复接口 `expectedVersion`、过期卡片禁止取消唤醒、`secretRefsIn` 键名与嵌套深度校验、M8 金丝雀样本/WAL/日志覆盖补齐）及回归测试 | 完成 | `7abbcb3b` |
| 审查修复 P2 | 修复 P2-1 至 P2-3（Web/Apple 字段数上限对齐 `SECRET_MAX_FIELDS=8`、`DeviceGateway.callMasks` 全路径释放与 TTL 清理、CLI 会话待填写卡 3 张上限）及回归测试 | 完成 | `cbedea8b` |
| 静态检查收尾 | 修复 `DeviceNode.command` 返回形态兼容既有 `node-command.test.ts` 与 `secrets-p0.test.ts` 类型声明，并更新本验证记录覆盖边界 | 完成 | 本提交 |

## 2. 定向测试与静态检查记录

### 2.1 TypeScript / Vitest 定向测试

| 命令 | 结果 |
|---|---|
| `pnpm exec vitest run shared/secrets.test.ts server/personal-os/vault.test.ts` | 通过（18/18） |
| `pnpm exec vitest run server/personal-os/secrets-m2.test.ts server/personal-os/approval-rules.test.ts` | 通过（7/7）；M8 修复 `node.ts` lint 警告后复跑 `secrets-m2.test.ts` 再次通过 |
| `pnpm exec vitest run server/personal-os/secrets-m3.test.ts server/personal-os/policy-defaults.test.ts server/personal-os/tool-catalog.test.ts` | 通过（13/13） |
| `pnpm exec vitest run server/personal-os/secrets-m4.test.ts` | 通过（2/2） |
| `pnpm exec vitest run src/personal/components/SecretCards.test.ts src/personal/SecretsSettings.test.ts` | 通过（9/9，含 P1-5 迟到响应拦截、P1-7 多行遮罩、P1-12 恢复版本号、P2-1 字段数上限） |
| `pnpm exec vitest run server/personal-os/cli-agents/secrets.test.ts src/personal/cli-agents/requests.test.ts` | 通过（23/23） |
| `pnpm exec vitest run server/personal-os/secrets-p0.test.ts server/personal-os/node-command.test.ts` | 通过（17/17，覆盖 P0-1..P0-8 及 `DeviceNode.command` 兼容性） |
| `pnpm exec vitest run server/personal-os/secrets-p1.test.ts` | 通过（10/10，覆盖 P1-1..P1-4、P1-8..P1-14） |
| `pnpm exec vitest run server/personal-os/secrets-p2.test.ts` | 通过（2/2，覆盖 P2-2、P2-3） |
| `pnpm exec vitest run server/personal-os/secrets-m8-e2e.test.ts` | 通过（2/2，含 P1-15 各接收端样本断言、检查点前 `-wal` 读取与进程日志捕获扫描） |

### 2.2 Apple（macOS / iOS）隔离构建与测试（`ssh mac-air`）

在审查修复（P1-5、P1-7、P1-12、P2-1）完成后，于 `mac-air` 创建新鲜临时目录 `/tmp/nex-secrets-review.AJQ5u5`，将源码转换 CRLF → LF，并使用 `xcrun simctl create` 创建专用模拟器 `79405CBD-39F3-4D21-8E58-CB56A81FCDBC`（`iPhone-16-Pro-Max` / `iOS-18-6`），未触碰用户已有检出目录与运行中模拟器：

| 步骤 | 命令 | 结果 |
|---|---|---|
| 生成图标 | `corepack pnpm install --frozen-lockfile --ignore-scripts && node scripts/build-nexbot-icons.mjs` | 成功 |
| Swift 单元测试 | `swift test --filter SecretsTests`（`apps/apple/Packages/NexClientKit`） | 通过（6/6，0 failures；含 `SecretRevealGuard`、`SecretMultilineMask`、`SecretForm.maxFields == 8` 与 `restoreSecret(expectedVersion:)` 409 冲突） |
| 生成工程 | `xcodegen generate`（`apps/apple`） | 成功 |
| macOS 构建 | `xcodebuild -project NexBot.xcodeproj -scheme NexBotMac -configuration Debug -derivedDataPath build/native -destination 'platform=macOS' build CODE_SIGN_IDENTITY=-` | `** BUILD SUCCEEDED **` |
| iOS 模拟器构建 | `xcodebuild -project NexBot.xcodeproj -scheme NexBotiOS -configuration Debug -derivedDataPath build/native -destination "platform=iOS Simulator,id=$SIM_ID" build CODE_SIGN_IDENTITY=-` | `** BUILD SUCCEEDED **` |
| 环境清理 | `xcrun simctl delete "$SIM_ID"` 与 `rm -rf "$TMP_DIR"` | 已确认删除临时目录与专用模拟器 |

### 2.3 静态检查（Pre-push 门禁）

| 命令 | 结果 |
|---|---|
| `pnpm lint`（`oxlint --deny-warnings .`） | 通过（1317 个文件，0 warnings，0 errors） |
| `pnpm typecheck`（`tsc -b && tsc -p tsconfig.server.json`） | 通过（exit 0） |
| `pnpm i18n:check`（`node scripts/generate-locale.mjs --check`） | 通过（10 种语言、3686 条目录校验有效） |

## 3. 金丝雀全文与二进制检索结果（`secrets-m8-e2e.test.ts`）

在隔离临时目录内启动一次性 Core、真实 `DeviceNode`、模拟 Hindsight 服务、假飞书服务、假模型、本地同源/异源回显服务、实时 `/api/events` SSE 订阅与独立 `nex.mjs` 子进程，关闭 `wal_autocheckpoint`（`PRAGMA wal_autocheckpoint=0`）以确保 `-wal` 在可控检查点前保留未合并帧，并捕获进程内 Core/Node 日志输出。生成两枚带特殊字符的金丝雀值（主流程金丝雀与 NexAgent 金丝雀），完整走完：

1. 聊天填写卡创建 → HTTP 提交（`no-store`）→ 助手唤醒 → `device.exec`（`secretEnv` 注入，stdout 原文/Base64/URL 编码全部遮挡 `masked >= 3`）→ 同源 `web.fetch` 自动执行与响应遮挡 → `secret.reveal` 一次成功（`ttlMs = 30000`）+ 二次 409；
2. 第二个助手免授权卡直接复用同一密钥并分别审计；异源 `web.fetch` 触发审批且 `remember_disabled = true`、拒绝 `remember = true`、单次批准后放行；
3. 设置页 `PATCH` 更新 → `DELETE` 软删后拦截调用 → `POST /restore`（带 `expectedVersion`）恢复；
4. 假飞书私聊拦截 `secret.request`/`secret.reveal`（`external_channel`）、内部 `web.fetch` 注入记 `channel = 'feishu'`、调用 `requestForApp` 覆盖非 IM 接口路径；独立用例验证模型故意回显金丝雀及 Base64 时，运行时入口先于所有落盘/推流/记账与飞书将其遮挡为 `[已隐藏]`，并单独验证飞书外发纵深防线审计 `vault.feishu.mask`；
5. NexAgent 非协作会话下校验 `nex secret run` 不走自动放行、填写卡提交后唤醒原会话、`nex secret run` 跨分片遮挡 stdout/stderr 并保留退出码 `7`。

对上述两枚金丝雀的 **4 种编码形态**（原始 UTF-8、`base64`、`base64url`、`encodeURIComponent`）执行扫描，逐项覆盖情况如下：

### 3.1 已覆盖项目（均已断言非空样本且 0 命中）

| 扫描目标 | 样本验证方式 | 结果 |
|---|---|---|
| Core 主库与未检查点 WAL（`core.db`、`core.db-wal`） | `PRAGMA wal_autocheckpoint=0` 下检查点前确认 `core.db-wal` 存在且 `size > 0`，检查点关闭后再扫 `core.db` | **已覆盖，0 命中** |
| DeviceNode 日志库与未检查点 WAL（`node/node.db`、`node/node.db-wal`、`node_calls`） | 检查点前确认 `node/node.db-wal` 存在且 `size > 0`、`node_calls` 行数 > 0，检查点关闭后再扫 `node.db` | **已覆盖，0 命中** |
| Runtime 投影库（`runtime.db` 及存在时的 `-wal`） | 确认文件存在且 `size > 0`，回显用例直接扫描 `projection_entries` | **已覆盖，0 命中** |
| 模拟 Hindsight 写入请求载荷 | 断言 `requests.length > 0` 且存在非空 POST body | **已覆盖，0 命中** |
| SSE `/api/events` 实时事件流 | 断言收到事件帧数量 > 0 且总长度 > 0 | **已覆盖，0 命中** |
| `GET /api/state` 与两个助手 `GET /api/agents/messages` | 断言非空且包含双方实际回复内容 | **已覆盖，0 命中** |
| 假飞书 `sent` 与 `apiCalls` | 断言 `sent.length > 0` 且 `apiCalls.length > 0`（含外发脱敏用例） | **已覆盖，0 命中** |
| `nex secret request` / `nex secret run` 子进程 stdout/stderr 与 CLI 唤醒文案 | 断言 stdout/stderr 及 `cliWakeups` 均非空 | **已覆盖，0 命中** |
| Core `audit_records` 表 | 断言审计记录行数 > 0 | **已覆盖，0 命中** |
| 进程内捕获的 Core/Node 控制台与 stdout/stderr 输出 | 全程拦截 `console.{log,info,warn,error,debug}` 与 `process.stdout/stderr.write` 并断言捕获样本 > 0 | **已覆盖，0 命中** |

### 3.2 未覆盖项目（不在本次隔离金丝雀扫描范围内）

| 目标 | 状态与原因 |
|---|---|
| 真实外部 CLI 代理（Claude Code / Codex / OpenCode / AGY）原生会话转录文件（磁盘 JSONL / session logs） | **未覆盖**：隔离测试未启动真实第三方 CLI 二进制，未扫描外部代理自身的磁盘转录文件。 |
| 真实第三方模型供应商服务端日志与外部网络抓包 | **未覆盖**：测试使用本地 `fake-model` 与本地回显服务，未接入真实云端模型 API。 |
| 操作系统级交换区 / 内存转储 / 崩溃报告 | **未覆盖**：隔离单元测试未进行 OS 内存或系统崩溃转储取证。 |

## 4. 未能验证的项目及原因

1. **Android 原生打包与真机/模拟器实测**：改动了 `WorkspaceScreen.kt`（进程级 `SensitiveClipboardCleaner` 30 秒清理、API 33+ `EXTRA_IS_SENSITIVE` 与 `FLAG_SECURE`）与 `WorkspaceTransport.kt`（补齐 `PATCH`/`DELETE`），按开发阶段禁止构建打包的约束，未执行 `./gradlew :app:assembleDebug` 与模拟器手测。
2. **Electron 桌面端打包与真机手测**：改动了 `electron/nex-client-preload.cjs` 与 `electron/nex-client-main.mjs`（`copySensitive` 与 `setContentProtection`），未执行桌面安装包构建与窗口录屏实测。
3. **Apple 端 UI 渲染测试与真机交互**：已在 `mac-air` 完成 `SecretsTests`（6/6）单测及 `NexBotMac` / `NexBotiOS` 双端编译，但未执行 `RENDER_TESTS=true` 截图测试，也未在真实窗口/模拟器内人工点按验证系统剪贴板 30 秒清理、窗口防录屏（`sharingType = .none`）、macOS 失焦焚毁、多行私钥粘贴和 iOS 退后台瞬间焚毁。
4. **Windows 下 POSIX 信号转发实测**：`secrets-p1.test.ts` 在 Windows 上受 `TerminateProcess` 机制限制仅验证了子进程终止时的输出刷盘、遮挡与 Windows 退出码以及 `nex.mjs` 信号转发代码路径；POSIX `WIFSIGNALED` / `SIGTERM` 转发实跑需在 macOS/Linux 上验证。
5. **全量测试套件**：按任务要求仅执行新增与改动相关的定向测试文件，未跑全量 Vitest / Swift / Gradle 套件。

## 5. 与设计方案的细微偏差及原因

1. **冲突裁决遵循设计方案 §15**：全用户共享免首次授权卡、飞书等对外渠道完全封闭仅内部注入并外发脱敏、查看明文展示 30 秒 / 查看卡有效 10 分钟。
2. **工具目录 Token 预算适配**：为满足既有 `tool-catalog.test.ts` 的常驻提示词与声明预算（`< 800` / `< 1400` tokens），`secret.request` 的 `fields` schema 采用通用对象数组并在帮助说明中描述字段规范，`secret.reveal` 通过 `tool.search` 与系统提示词发现而不占常驻 `brief` 配额。
3. **Android 传输层补齐 `PATCH`/`DELETE` 与 `DELETE` 参数兼容**：原 `WorkspaceTransport.kt` 未开放 `PATCH`/`DELETE`，为支持 Android 内嵌 Web 设置页编辑/删除密钥做了补齐；同时 Core 的 `DELETE /api/secrets/:id` 兼容 query 参数与 JSON body 传递 `expectedVersion`。
4. **NexAgent 查看卡关闭滞留窗口延长至 35 秒**：点击查看后 Core 会立即原子关闭该请求，为避免 30 秒倒计时在 4 秒后被列表卸载，Web（`requests.ts`）与 Apple（`CliAgentLogic.swift`）对 `secret-reveal` 类型将已关闭卡片保留 35 秒。
5. **M8 飞书故意回显测试独立建例**：为避免测试中故意让假模型直接输出明文污染主用例 `agent_messages`，将其拆为同文件第二个独立隔离用例，分别验证“真实链路全目录 0 明文”与“模型异常回显时飞书外发强制脱敏”。
