# NexBot 后台常驻、抗关闭/重启与熄屏可操控实现方案（v4 · 终审闭环版）

> **合入与签核状态**：Stage 0–3 已完成 Windows / macOS 双端实施与全量静态终审签核（0 P0 / 0 P1 / 0 P2），随本次提交合入 `main`；Stage 4 留待独立评审。本归档完整收录签核设计方案正文（v4，SHA-256 前 12 位 `adf748f870c7`）。
>
> 本版方案已完成 `codex-1`（GPT-6.3 Astra）三轮 CR 全部意见（初审 5 P0/13 P1/2 P2、复审 R01–R13、终审 F01–F04）的逐项闭环。

---

## 一、事件承诺矩阵与阶段边界

| 事件 | 承诺行为 | 核心验收口径 |
| --- | --- | --- |
| 隐藏窗口、仅关 GUI（选保持后台）、GUI 崩溃 | 保留同一后台 Daemon 与全部执行上下文（始于 Stage 2） | 设备 ID、Daemon 实例、运行中 CLI 会话（Claude/Codex/AGY/ZCode）、`device.exec` PID、开放审批 ID、流代理均不中断；重开 GUI 直接 attach，不重新配对 |
| 熄屏、锁屏（系统仍清醒） | 网络允许时 CLI/终端/远程下发持续可操控；锁屏仅阻断 `device.computer`（始于 Stage 1） | 按供电策略保活期间，CLI 正常收发；锁屏使全部画面/快照缓存按 `desktopEpoch` 失效，未派发 `device.computer` 立刻返回 `screen_locked`（**零影响任何进行中会话**），已派发调用按真实结果或 `unknown` 结算，解锁后强制重新观察 |
| 断网、系统真实睡眠、Core 重启 | 按连接代次恢复至 `synced` 并核对状态（始于 Stage 1） | 分别度量 `T_wake_attempt`（唤醒→首次探活/重连）、`T_net_bound`（网络可用→`bound`）、`T_bound_synced`（`bound`→`synced`）；未决写入最多执行一次，缺失本地记录显式回报 `unknown` |
| 计划更新（Windows / macOS） | 独立更新协调者驱动安全点单写者交接（始于 Stage 3） | 有活跃任务/开放审批/110s 内 `device.exec` 时延迟交接；新旧实例绝不同时开库；离线仅验证本地健康不触发误回滚，失败回退兼容旧版 |
| Daemon 异常崩溃、系统重启 | 按进程存活范围恢复 | Stage 0–3：`herdr-core` 已托管终端继续存活，未独立托管调用进入 `unknown` 核对；系统重启自启上线（始于 Stage 3，仅在用户登录交互会话、密钥可读、登录与绑定均有效且未被用户主动停止时恢复） |
| 完全退出、注销登录、设备撤销 | 统一期望状态账本与清理优先状态机（始于 Stage 2） | 「完全退出并停止后台」在排他锁下持久化停止意图与待清清单，同步终止本作用域 NexBot 托管任务并核验退出；绝不被迟到回调、更新自动重开或自启复活；其他账号、其他 profile 与外部终端零影响 |

---

## 二、总体架构与分阶段定位

- **Stage 0–3（一期完整交付）**：采用**单一常驻 `NexBot Device Daemon`**承载 `DeviceNode`、`CliAgentBridge`（含 `AgyRuntime`、`ZcodeRuntime`、`HookServer`、`CodexDaemons`、`StreamObserver`）与 `ComputerExecutor`，通过平台轻量原生 Helper 注入电源请求、唤醒与锁态事件（**不改变 Core 内置节点 `server/personal-os/index.ts` 与 Linux 节点 `server/personal-os/linux-node.ts` 的默认行为**）。
  - GUI 退出/崩溃仅触发 `detach`，不触发 `unlink`/`detach` 桥接；计划升级通过 `draining` 安全点交接，故关闭界面、重开界面、熄屏和计划升级下全部引擎 0 中断。
- **Stage 4（独立故障容错与二期黑屏 GUI，后续独立评审）**：按故障目标独立评估与交付抗 Daemon 强杀崩溃的外部命令宿主、独立 `stream-observer-daemon` 及完整 Runtime 级 `stdio-session-host`，以及二期虚拟显示器（macOS `CGVirtualDisplay` / Windows VDD，仅用于物理屏关闭但未锁屏场景，绝不用于绕过锁屏或系统睡眠）。

---

## 三、核心安全与正确性设计（逐项关闭 R01–R13）

### 3.1 严格作用域隔离与全入口归属复核（关闭 P0-01 / R04）
- **隔离标识**：废弃 `(origin, "local-owner")` 作用域，统一从 `(osUser, normalizedProfile, origin, authenticatedWorkspaceCoreId, deviceId)` 派生 `scopeKey`（端点名用 16 位十六进制摘要，标签与本地账本存完整值），统一用于 `herdr-core` 端点（Windows 管道与 Unix Socket 含数据目录区分）、终端标签（`nexbot=1`、`nexbot.scope=<scopeKey>`、`nexbot.launchId=<uuid>`）、本地归属表与代理路由。
- **创建意图先落盘与旧记录只读策略**：
  - 每次 NexBot 发起新终端（含尚未分配 `nativeId` 的 Codex `pending` 终端）前，先向 `cli-agents.db` 写入 `launch_provenance` 记录 `(launchId, scopeKey, engine, configDir, originSource='launched', createdAt)`，启动成功后再回填 `(address, pid, processCreateTime)`；扫描发现的未知终端标记为 `originSource='scanned'`，**严禁将扫描行作为所有权证据**。
  - **旧库老记录**：缺少 `launchId` / `originSource='launched'` 的历史记录默认只读，所有清场/回收入口无法证明归属时一律跳过并上报。
- **全终止入口统一核验**：`stopAll`、单会话停止（`bridge.ts:2132-2142`）、`archive`、`hibernate`、`retireStale`、`hc-sweep` 全部经由同一个归属校验器，在排他锁内重新查询并核验 `(scopeKey, launchId, address, pid, processCreateTime)`；POSIX 下确认进程组/已核实归属后代退出后再记完成；`hc-sweep` 仅清理本作用域已登记的孤立空端点，废除全局正则扫描其他作用域端点（避免误杀并发 profile 刚拉起但尚无 live 终端的 `herdr-core`）。

### 3.2 防 NexBot 自身窗口操作保护与 `desktopEpoch` 防竞态（关闭 P0-02 / R01 / P1-10）
- **本机验证身份注册表**：废除 `server/personal-os/computer.ts:281-295` 仅查 `[process.pid, process.ppid]` 的逻辑。
  - Stage 0（尚未拆分 Daemon 时）由 Electron 主进程 / Swift `LocalDevice` 直接注入本机受保护身份；Stage 2 后由鉴权 IPC 实时同步。
  - 受保护集合覆盖 Daemon 自身、所有同用户 NexBot GUI 实例（主窗口、设置窗、对话框、Windows 悬浮窗、辅助进程），记录 `(pid, processCreateTime, executablePath / bundleId)`，并用可执行路径 / `PRODUCT_BUNDLE_IDENTIFIER` 静态兜底识别尚未 attach 的自身窗口（如登录/权限弹窗）。
- **桌面输入与批量步骤的真实派发边界（关闭 R01）**：
  - **`run_steps` 明确禁放无法逐步保护的桌面风险批次**：在 `cua-driver` 当前“一次 `callTool('run_steps')` 最多 64 步无逐步回调拦截”的原生边界下，**一期直接拒绝包含桌面级写入（含外层默认值、嵌套 `step.args` 或嵌套子操作对象中的 `scope:'desktop'` / `target.kind==='desktop'`）的 `run_steps` 批次**（返回明确错误要求改用单步调用或非受保护窗口目标），绝不宣称支持无法兑现的每步拦截。
  - **单步桌面写入**：在 `driver.callTool()` 派发前同步核验当前命中窗口、键盘焦点窗口及受保护身份；任一归属不明、焦点/命中不一致或指向受保护窗口时一律拒绝。
  - **窗口级写入与窗口级 `run_steps`**：每步均须绑定经校验的非受保护 `(pid, window_id)`，并核对进程创建时间未复用；若任何步骤请求切前台或可能触发自窗遮挡，派发前复核目标 PID 仍属非受保护进程。
- **`desktopEpoch` 单调代次防晚回包污染（关闭 R01 / P1-10）**：
  - 在 `ComputerExecutor` 维护单调递增 `desktopEpoch`：凡发生锁屏、解锁、Helper 失联、用户会话切换时立刻 `desktopEpoch++` 并**清空全部缓存（`observed`、`listedWindows`、`snapshots`、`desktopObservedAt`、`foregroundAllowed`）**。
  - 锁态为 `unknown` 时拒绝所有风险桌面/窗口写入。
  - 每次 `execute()` 入口记录 `startEpoch = this.desktopEpoch`，在真正调用 `driver.callTool()` 前再次复查锁态与 `desktopEpoch`：仅确认**尚未派发**且处于锁屏时返回 `{ isError: true, errorCode: "screen_locked", text: "..." }`；一旦已派发，保留真实结果或 `unknown`（绝不覆盖成 `screen_locked`）。
  - 调用返回后若 `this.desktopEpoch !== startEpoch`，仅结算该次调用的返回结果，**严禁把晚到回包重新写入 `observed`、`listedWindows`、`snapshots`、`desktopObservedAt` 或 `foregroundAllowed`**，强制解锁后重新观察。

### 3.3 唯一 Token 刷新者与 `(loginGeneration, tokenVersion)` 绑定（关闭 P0-03 / R05）
- **单刷新者**：Windows 与 macOS 桌面模式由 Daemon 独占 `/api/auth/refresh`；关闭 macOS 桌面端 `WorkspaceStore` 刷新器（保留 iOS 和无执行器模式）。
- **版本化权威凭据**：Daemon 在单一原子加密记录中保存 `{ loginGeneration, sessionId, coreId, origin, tokenVersion, token, expiresAt, refreshCeiling }`。
- **GUI 恢复与防误清序列（关闭 R05）**：
  1. GUI 启动/重开时**先订阅 Daemon 的 `sessionChanged` 事件，再通过鉴权 IPC 拉取带 `(loginGeneration, tokenVersion)` 的快照**（消除查询与订阅之间的漏事件窗口，且按单调 `(loginGeneration, tokenVersion)` 拒绝旧快照覆盖已收到的更新事件），不执行旧 `device.stop()/start()`，同步写入 Electron HttpOnly Cookie / Swift `CoreClient` 后再发网络请求与 SSE/CLI 流；
  2. GUI 侧每次请求、SSE/CLI 流、状态轮询均打上发出时的 `(loginGeneration, tokenVersion)`；
  3. 遇到 **HTTP 401、HTTP 200 `{ authenticated: false }`（`src/personal/auth.tsx`）、流认证断开或准备触发 `forgetLogin`** 时，**先向 Daemon 核对当前权威 `(loginGeneration, tokenVersion, refreshing)`**：
     - 若 Daemon 已轮换到更高 `tokenVersion` 或正在轮换中，等待并切换新 Cookie/`CoreClient`、重开 SSE/CLI 流；仅补发幂等读请求，绝不自动重放已发出的写请求；
     - 仅当 Daemon 确认当前权威凭据已真正失效时，GUI 才清理登录态并退回登录页。

### 3.4 双锁分离期望状态账本、清场优先与唯一绑定撤销校验（关闭 P0-05 / R03 / R06 / F01 / F02）
- **运行时锁与控制意图锁分离（关闭 R03 / F01）**：
  - 每 profile 维护两把职责分离的 OS 文件锁：
    1. **长持有运行时锁（`runtime.lock`）**：由运行中 Daemon 在整个业务库（`node.db` / `cli-agents.db`）打开期间独占持有；**仅持有 `runtime.lock` 的一方可打开业务库、连接 DCP 或执行托管进程清场**；
    2. **短持有控制意图锁（`control.lock`）**：仅用于原子读写 `desired-state.json`（`{ desiredState: "active" | "draining" | "stopping" | "stopped_by_user" | "logged_out" | "revoked", commandSeq, loginGeneration, scopeKey, pendingCleanup: OwnedTarget[], cleanupCompletedSeq }`）。
  - **IPC 失联但后台仍持锁时的停止提交**：GUI、更新协调者或卸载器在 IPC 不可达时，无需等待或抢占 `runtime.lock`，直接短时获取 `control.lock` 递增 `commandSeq` 写入 `stopping` / `logged_out` / `revoked` 意图并立即释放；运行中 Daemon 在接纳任何新任务/新调用前（并配合文件变化监听/定时巡检）核对 `desired-state.json` 的 `commandSeq`，发现停止序号立刻冻结新入口并转入清场；协调者、候选与回退实例在任一状态迁移点均强制遵守最新 `commandSeq`。
  - **严格优先级与分阶段回报**：`stopAll` / `logout` / `revoked` 永远抢占 `handoff` 与升级回退；向调用方严格区分回报 **已登记停止意图（`stop_recorded`）**、**清场执行中（`cleanup_in_progress`）**、**已核验清场完成（`cleanup_verified`）**——未获得 `runtime.lock` 持有者核验清场完成前，**严禁向用户或卸载器报告停止成功**。
  - **仅清场模式（cleanup-only）**：持有 `runtime.lock` 的进程若检测到未完成的 `stopping`（`cleanupCompletedSeq < commandSeq`，**即使因在生成 `pendingCleanup` 前崩溃导致清单尚为空**，也先从 `launch_provenance` 归属表核实全部存量任务），即进入仅清场模式——绝不连 DCP、绝不开放设备控制，逐项终止并核验托管进程（`herdr-core` 本作用域终端、`agy`、`zcode`、`device.exec`、`device.computer`、`StreamObserver` 路由），全部核验后才置 `cleanupCompletedSeq = commandSeq`；无法确认项保留 `unknown` 并上报。
  - **区分更新自动重开与用户主动恢复**：更新器拉起 GUI 传入显式 `--auto-relaunch` 标记，绝不清除 `stopped_by_user`；仅用户**主动打开 GUI**并完成登录核验后，才通过 `control.lock` 提交新 `commandSeq` 将期望状态恢复为 `active`。
- **运行中设备撤销检测与跨配对唯一绑定标识（关闭 R06 / F02）**：
  - 鉴于 Core 重配可复用 `deviceId` 且每条新桌面凭据均新建 `family_id` 并写 `generation=1`，引入**跨配对全局唯一的非秘密绑定标识 `credentialId`**（复用 `device_credentials.id` 主键 UUID）：配对接口返回 `credentialId`、本地 `binding.bin` 持久化、绑定查询接口返回当前活跃 `credentialId`。
  - DCP 断线重试、系统唤醒及定时巡检时，Daemon 经由已验证登录会话核对设备绑定及 `credentialId`，严格区分 4 种结果：`network_offline`、`session_invalidated`、`device_revoked`、`credential_superseded`（本地 `credentialId` 与 Core 活跃值不匹配）。确认 `device_revoked` 或 `credential_superseded` 后立即冻结该代次、取消全部重连与迟到回调、中止在途 `device.exec`/`device.computer`（记 `unknown`）、关闭待决审批（`gone`）并停止本机控制。
  - **事务内条件撤销**：设备自撤销（登出/清理）调用 `/api/devices/revoke` 时携带 `expectedCredentialId`，Core 在同一 SQLite 事务内比对当前活跃 `device_credentials.id`，**仅精确命中才撤销并断开对应连接**；将设备自撤销与用户在管理端主动删除设备区分开，旧客户端/旧 `binding` 缺少 `expectedCredentialId` 时先核验，**绝不把显式不匹配降级为按 `deviceId` 无条件删除**。

### 3.5 Core + 节点协同的 `synced` 门禁协议与主动探活（关闭 P1-09 / R07 / R13 / F04）
- **Stage 1 同阶段交付 Core + 共享协议 + Node 变更**：
  - 为每条 DCP 连接分配单调 `connectionGeneration` 与 `syncRoundId`，节点侧全模块仅保留**唯一重连入口**，状态严格经历 `connecting → open → bound → synced`。
  - **客户端主动探活与唤醒探测（关闭 F04）**：保留对 Core 15s ping 的正常 pong 响应；节点增加**下行空闲主动探活**（例如 20s 无下行帧则发带 `(connectionGeneration, probeId)` 载荷的 ping，有界超时如 5s 未收同代次匹配 pong 即关闭当前连接并走唯一重连入口）；系统唤醒事件合并去重，已打开连接立刻触发一次带匹配载荷的探测、已断开连接取消退避立即尝试重连并处理唤醒后网络未就绪的退避；忽略旧代次迟到 pong，绝不用探活成功替代业务 `synced` 完成。
  - **解耦采集器身份通知**：将 `server/personal-os/node.ts:430-435` 的采集器身份变更改为独立消息 `collector.identity`，不再重发 `hello` 导致业务轮次被重置。
  - **分页游标核对与显式缺失回报**：
    - 设备调用 `reconcile` 与 `cli.resync`（同步扩展 `shared/cli-agents.ts:2720-2726` 与 `server/personal-os/cli-agents/hub.ts:420-443`）均支持稳定游标分页（不再被单批 100 条 / 50 条上限截断）；
    - 对于 `cli-agents.db` 中缺失的 `reconcileOps`，节点显式回复 `{ opId, status: "unknown", reason: "missing_local_record" }`；
    - 区分「尚未核对」与「已核对仍为 `unknown`」（后者保持原有防重放写入围栏，不阻塞队列之外的无冲突读/新会话）。
  - **双端 `synced` 门禁**：Core 仅在收到节点的设备核对完成确认 + CLI 初始会话列表与核对完成确认（`dcp.sync.done` / `cli.sync.done`）后才将连接置为 `synced` 并放行新派发与 `workbench` 出队；同步期间取消、回执、`ack` 通道始终可用。
  - **向后兼容协商**：通过 `hello` 能力字段与 Core 在 `bound` 中显式回选 `syncProtocol: 2` 协商；连接旧 Core、无 CLI 节点或旧客户端时不等待新确认，平滑回退旧握手行为。
- **三段可度量验收指标（关闭 R13）**：分别记录并验收 ① `T_wake_attempt`（唤醒事件→首次探活/重连）、② `T_net_bound`（网络恢复可用→`bound`）、③ `T_bound_synced`（`bound`→`synced`，在固定待核对条数前提下），并显式列出电池低电释放、系统强制睡眠、无网与 TCC 未授权的预期降级。

### 3.6 单写者排他锁、独立更新协调者与安全点交接（关闭 P0-04 / R08 / R09 / F03）
- **排他锁前置**：每 profile 必须先取得 `runtime.lock` 排他锁再打开 `node.db` / `cli-agents.db` 或构造 `DeviceNode`；版本探测走只读 IPC 绝不构造 `DeviceNode`。
- **独立更新协调者与安装范围全 profile 核查（关闭 R08 / F03）**：
  - Windows 更新移交脚本与 macOS 更新助手升级为独立协调者，先写入持久化 `handoff-journal.json`（`targetVersion`、`authorizedCandidatePath`、`previousVersionPath`、`previousManifestPath`、`stopIntent`、`phase`）。
  - **严禁以“无 GUI”作为跳过交接的条件**：协调者必须**按安装范围枚举该安装拥有的全部已登记 profile**，逐一检查其 `runtime.lock`、`desired-state.json`（含待清场项）与实际工作负载。**仅当全部相关 profile 均确认无依赖旧包的活跃执行器、运行中任务与待清场项时，才允许直接仅换包**；只要任一 profile 存在活跃后台（即使 GUI 已关闭），均须走 `draining` 交接流程，无法核实时延后换包。
  - **旧版资源与可信清单双向保留**：在全部相关 profile 切换提交前，同时保留已验证的旧版本运行时资源及其对应的受信任清单副本，确保旧后台延迟加载原生库/PDF 或回退重验清单时均有效。
  - **释放锁前超时**：撤销旧实例 `draining`，继续留在旧版本运行。
  - **释放锁后监控与候选卡死出口（关闭 F03）**：为候选进程设置明确的**本地就绪期限**（例如 30s 内须完成获锁、主包清单校验、开库与私密 IPC 就绪）——**将本地健康与网络可达解耦，离线更新绝不触发死循环回滚**。若候选崩溃或在就绪期限内持锁卡死未就绪：协调者主动终止候选、**必须核实候选进程已退出且 `runtime.lock` 已释放**、重查 `desired-state.json`（若期间收到 `stopAll`/`logout` 则禁止回退），再以保留的兼容旧版本重启；若无法确认候选退出与锁释放，保持阻塞并明确上报，**严禁同时拉起第二个写入者**。
  - **前向兼容边界**：`N → N+1` 仅允许增量前向兼容 schema 迁移，绝不破坏已提交回执与令牌。
- **长期终端固定端点与协作写凭证（关闭 P1-08 / R09）**：
  - **Stage 2 即修复**：`StreamObserver` 在 Windows 网络变化或上游超时后刷新系统代理缓存（仅影响新请求）；Windows `HookServer` 的 HTTP fallback（`NEX_HTTP`）改用持久化静默端口（类似 `relay.json`），避免重启后失联。
  - **Stage 3 排空与端点核验**：`draining` 期间允许**已受理活跃回合的后续工具/Hook/协作/模型请求**继续完成，仅拒绝无关的新外部任务；候选接管后验证已成功回收并监听原有 `StreamObserver` 与 `HookServer` 端点，否则明确走延迟切换或标记需安全续接（不静默中断活跃回合）。
  - **协作写入幂等**：`hook.mjs` / `team-cli.ts` 仅对确认**尚未写出**或服务端明确可重试的错误做有界退避（计入原总超时）；一旦写出后失联严禁自动重发，使用端到端稳定 `requestId` 在 Core 侧查重/查收据，无持久收据支持的写操作明确返回 `unknown` 提示核对，绝不以临时 `callId` 冒充持久凭证。

### 3.7 四级分权私密 IPC 与包锚定清单（关闭 P1-01 / R11）
- **威胁模型明示**：同用户下的恶意提权/代码注入软件超出 OS 同用户进程隔离边界；本 IPC 防护目标是防跨用户访问、防跨安装/跨 profile 串扰、防符号链接/活端点抢占、最小权限隔离及防止凭据泄漏到日志/环境变量/渲染进程。
- **四级操作分权**：
  1. `public_state`：公开设备状态、活跃任务计数、非敏感状态；
  2. `credential_read` / `session_mutate` / `resume_from_stop`：高权操作，**仅授权给通过 OS 身份核验的可信 GUI 进程**；
  3. `update_handoff`：仅授权给已登记的更新协调者或可信 GUI；
  4. `uninstall_stop`：受限仅清场接口（仅可停止本安装拥有的后台，不可读凭据、不可变更会话），供无 GUI 卸载器调用。
- **双向 OS 级对端验证**：
  - **Windows**：Named Pipe 设当前用户 SID DACL + `PIPE_REJECT_REMOTE_CLIENTS`；服务端通过 `GetNamedPipeClientProcessId` 校验客户端 SID、进程镜像路径（及发布版 Authenticode 签名）；客户端通过 `GetNamedPipeServerProcessId` 反向校验服务端。
  - **macOS**：`0700` 目录 + `0600` Socket，对主路径和 `<tmpdir>` 回退路径**均按 UTF-8 字节数 ≤ 100 字节校验**，拒绝目录穿越与符号链接；服务端用 `LOCAL_PEERPID` + `LOCAL_PEERCRED`（UID）+ `SecCodeCopyGuestWithAttributes` 校验对端签名与 Bundle ID（开发/隔离 fixture 模式启用显式隔离白名单）。
- **包锚定完整性清单**：`runtime-manifest.json` 及其根摘要随已签名的主安装包（`$INSTDIR` / `NexBot.app/Contents/Resources`）分发，启动与复用 staged 目录前以主安装包内受信任清单为根校验 Node、JS、SQL、插件、原生模块与 helper 哈希，绝不信任可写 staged 目录内自签清单。

### 3.8 `CollectorSidecar` 与指标目录归属对齐（关闭 P1-11 / R10）
- 废除 `server/personal-os/node.ts:381,545-548` 向 collector 传入常量 `"local-owner"` 的做法，改为使用已认证的 `(origin, workspaceCoreId, deviceId)`。
- **单所有者核验或按 profile 隔离数据根**：在共享目录的 `collector-owner.json` 与 `collector-session.json` 旁持久化工作区归属元数据，同时将 `StreamObserver` 的 `metricsDir` 与当前 collector 的 `data-root` 严格对齐：
  - 默认 profile 在校验工作区归属一致时可与独立 TokenDance 按优先级共存；
  - 跨账号/切工作区或无法证明现有 `collector-session.json` 归属时，禁止复用旧会话上传，必须重新引导或使用该 profile 经验证的独立 `TOKENDANCE_DATA_ROOT`（并同步重定向 `metricsDir`）；
  - 隔离 fixture 模式默认禁用 collector 且把 `stream-metrics` 重定向至 fixture 临时目录，严禁污染真实用户指标目录。

---

## 四、双端平台专项与多 Profile 策略

### 4.1 Windows（关闭 P1-02 / P1-04 / P1-13 / P2-01 / R02）
- **Stage 1 即带齐 `nexbot-win-helper.exe` 构建门禁**：固定构建机 `csc.exe` 路径、.NET Framework 4.x 目标与引用程序集（缺失即构建失败，绝不在用户机编译），发布前校验签名与包体增量；成对实现 `PowerCreateRequest` → `PowerSetRequest(PowerRequestSystemRequired)` → `PowerClearRequest` + `CloseHandle`（不请求显示唤醒；插电在线持有、电池仅活跃任务持有且低电释放）、`WM_POWERBROADCAST` 唤醒与 `WTSRegisterSessionNotification` 锁屏推送，并定义 helper 故障降级与重建。
- **Stage 2 即带齐可独立发布所需的运行时与安装/卸载前置能力（关闭 R02）**：
  - `scripts/build-client-executor.mjs` 引入经 SHA-256 校验的 `node.exe`（固定 `win32-x64`）、显式打包 `desktop-daemon.js` + `ClientDevice` + SQL + 插件 + `computer-runtime` + `herdr-core` + collector + `pdfjs-dist` + `@napi-rs/canvas` + 许可文件及主包锚定 `runtime-manifest.json`；原子 stage 至 `%LOCALAPPDATA%\NexBotClient\runtime\executor-<ver>-<hash>\`（拒绝与 `$INSTDIR` 嵌套，工作目录固定在 `$INSTDIR` 外）。
  - **无损凭据迁移**：新版本 Electron 首次启动带兼容旧格式读取器，锁住 profile 后解密旧 `connection.bin`、`consent-*.bin`、`binding.bin` 及**原始 32-byte `key.bin`**（保留 `device-secrets.db`、`client-instance-id`、开关与旧目录映射），以 DPAPI `CurrentUser` 重包至临时目录，验证解密与只读 DB 抽查后原子切换（可重入迁移其他账号，失败绝不重置授权或复活过期登录）。
  - **退出、更新与真卸载**：区分用户托盘退出（先弹窗再动托盘/硬退出计时器；取消零副作用）、窗口关闭（隐藏）、`WM_QUERYENDSESSION`（系统结束会话非交互优雅收尾）、`--quit`/更新（非交互仅关壳）、真卸载（调用 `uninstall_stop` 鉴权停后台、清自启并核实退出，即使 GUI 不在也生效）。移除 `build/nexbot-installer.nsh:127-135` 按进程名 `/T /IM` 清理兜底；在 Stage 3 自动交接前，更新器对不安全换包明确拦截/提示。
- **Stage 3**：开启每用户交互登录自启（`HKCU\...\Run`，绝不用 Session 0）与独立更新协调者自动 `handoff` 交接。

### 4.2 macOS（关闭 P1-03 / P1-05 / R02 / R12）
- **Stage 1 即带齐 Swift Helper**：随 `apps/apple/Executor/bundle-executor.sh` 编译与独立最小权限签名（不套用 `node.entitlements` JIT），提供 `IOPMAssertion(kIOPMAssertionTypePreventUserIdleSystemSleep)`、插电更强策略（独立验证合盖行为）、覆盖实际工作进程的防 App Nap 活动声明，以及 `NSWorkspace.didWakeNotification` / `screenIsLocked` / `CGSessionCopyCurrentDictionary()` 状态源（含故障降级）。
- **Stage 2 即带齐可独立发布前置能力**：
  - 独立 Daemon 接入与实际执行进程内 TCC 自检（绝不以 `AssociatedBundleIdentifiers` 或 `CUA_DRIVER_HOST_BUNDLE_ID` 推定已获批，未授权仅降级 `device.computer`）；
  - Keychain 无弹窗静默读接口（区分 `notFound` / `temporarilyUnavailable(-25308)` / `aclMismatch` / `corrupt`：锁屏暂不可读时等待解锁，严禁新建 key 覆盖旧库或误注销；单一权威令牌密文，解锁补写前校验 `loginGeneration`）；
  - `Cmd+Q` / 菜单栏退出弹窗（取消零副作用）、`LocalDevice.swift` IPC 超时改重连不强杀 Daemon、`AppUpdater.swift` 传递安装原因（不触发退出弹窗与 `shutdown()`）并拦截不安全换包。
- **Stage 3（`SMAppService.agent` 与多 profile 策略，关闭 R12）**：
  - 纳入 `Contents/Library/LaunchAgents/<PRODUCT_BUNDLE_IDENTIFIER>.daemon.plist`（以实际 `PRODUCT_BUNDLE_IDENTIFIER` 生成唯一 `Label`、`AssociatedBundleIdentifiers` 与相对 `BundleProgram`）。
  - **明确多 profile 自启规则**：**仅规范化默认 profile（未传 `--profile` 或显式传入保留名 `default` 均归一到唯一默认归属）注册 `SMAppService.agent` 实现开机/登录自启**；所有其他自定义 `--profile` 实例与隔离 fixture 严禁读写 `SMAppService` 且严禁回落到默认 profile 的目录、密钥或 Socket。
  - 分别验证 `enabled` / `requiresApproval` / `notRegistered` / `notFound` 状态，分别记录 `release-preview.sh`（ad-hoc）与 `release-signed.sh`（Developer ID + 公证）两套制品的实际验收结果；更新协调者保留旧 `.app` 备份直至新后台本地健康，重开保留原 `--profile` 与 `--origin`。

---

## 五、准入顺序与五阶段实施路线

| 阶段 | 独立交付与准入门槛 | 关键验证覆盖 |
| --- | --- | --- |
| **Stage 0：安全地基与隔离夹具** | ① `scopeKey` + `launch_provenance` + 全终止入口归属复核（P0-01, R04）；② `computer.ts` 本机身份防自操作 + `desktopEpoch` + 禁放桌面 `run_steps`（P0-02, R01）；③ 隔离 fixture 模式（独立凭据/管道/端口/HC/collector/metrics，禁写正式自启，修掉 `smoke-client-device.mjs` 过期 `setPaused` 断言，P1-12）；④ `collector` + `metricsDir` 归属对齐（P1-11, R10） | 同 origin 双账号 + 双 profile + 外部终端 + pending 终端并行：停 A 绝不误杀 B 与外部进程；所有自身窗口与桌面批次拦截、锁前晚回包不污染缓存；fixture 不写任何本机自启或真实指标目录 |
| **Stage 1：熄屏保活、锁态与 `synced` 协议** | ① Core + 共享协议 + Node 协同交付 `syncRoundId`、客户端下行空闲探活与同代次匹配 pong、唤醒合并探测（F04）、分页核对、缺失显式 `unknown`、`synced` 门禁与独立 `collector.identity`（P1-09, R07）；② Windows/macOS Helper 构建门禁、成对电源防休眠请求与唤醒/锁屏状态源（P1-10, R02, P2-01）；③ 保留 Core 内置节点与 Linux 节点默认行为不变 | AC/DC 熄屏、锁屏、解锁、睡眠、唤醒无网、切网及 Helper 崩溃测试；覆盖旧 pong、半开连接、重复 wake；记录 `T_wake_attempt` / `T_net_bound` / `T_bound_synced`（R13）；覆盖 51 条 CLI、101 条设备核对、缺失记录与中途再断线 |
| **Stage 2：GUI 可退出 + 完整可发布常驻底座** | ① `desktop-daemon` + 四级 OS 验权 IPC + 包锚定清单（P1-01, R11）；② 双锁分离（`runtime.lock` + `control.lock`）+ 期望状态账本 + 仅清场模式（P0-04, P0-05, R03, F01）；③ Daemon 独占刷新 + `(loginGeneration, tokenVersion)` 核验（P0-03, R05）；④ 跨配对唯一 `credentialId` 绑定核验与事务内条件撤销（R06, F02）；⑤ 双端完整运行时打包、真卸载清场、非交互 `--quit`、Windows 完整凭据/key 迁移（P1-02）、macOS Keychain 静默容错（P1-03）、代理刷新与固定 `NEX_HTTP` 端口（R09）、双端退出弹窗 | GUI 反复关开/强退、持锁但 IPC 失联时提交 `stopAll` 并在清场清单生成前崩溃恢复（F01）、同 session 连续配对两次延迟旧撤销（F02）、Token 轮换并发 200 `authenticated=false`、GUI 已关时真卸载、macOS 锁屏冷/热容错；退出弹窗点取消零副作用 |
| **Stage 3：登录自启与计划更新协调交接** | ① 独立更新协调者 + `handoff-journal.json` + 安装范围全 profile 核查 + 旧版可信清单保留 + 候选就绪期限与强杀回退（P0-04, R08, F03）；② `draining` 放行活跃回合后续调用 + 端点回收核验 + 协作写幂等/unknown（P1-08, R09）；③ Windows 登录自启；④ macOS `SMAppService.agent`（仅唯一默认 profile，R12）+ 安全换包与参数保留（P1-05） | 旧版首升、N→N+1、A 关 GUI 有在途命令而 B profile 更新（F03）、候选持锁卡死超时回退、交接期间用户点 `stopAll` 抢占、离线升级不循环回滚、`--auto-relaunch` 不复活已主动停止后台、多 profile 注销与登录恢复；Mac 区分 ad-hoc 与 Developer ID 公证制品实测 |
| **Stage 4：深度抗 Daemon 崩溃与二期黑屏 GUI（独立另审）** | ① 按故障目标独立设计评审：命令宿主（P0-04）、独立 `stream-observer-daemon`（P1-07）、完整 Runtime 级 `stdio-session-host`（P1-06）；② 二期虚拟显示器（macOS `CGVirtualDisplay` / Windows VDD，仅限未锁屏物理黑屏） | 单独评审契约后实施；严禁用虚拟显示器绕过锁屏、会话退出或真实睡眠 |

---

## 六、验证策略（遵循 `AGENTS.md`）

- **日常开发与提交阶段**：仅运行静态检查（`oxlint`、`tsc`、多语言校验），不私自构建、打包或发起 Mac 构建/测试；随每阶段补充单元与契约测试（复用 `nex-client-device.test.ts`、`computer.test.ts`、`stream-observer.test.ts`、`client-updates.test.ts`、`FeatureTests.swift` 等），推送后由 CI 执行核心链路测试。
- **用户明确要求的发布准备阶段**：在 Windows 实机与 `ssh mac-air`（区分 `release-preview.sh` 与 `release-signed.sh`）上完成真实安装、升级、真卸载、TCC、熄屏/睡眠唤醒及耗电实测。

---

## 七、实施状态与后续待办（TODO）

### 已完成（随本次合入 `main`）
- **Stage 0（安全地基与隔离夹具）**：全作用域 `scopeKey` 与 `launch_provenance` 归属核验、`ComputerExecutor` 受保护自窗身份与 `desktopEpoch` 竞态隔离、隔离 fixture 模式与 `CollectorSidecar`/`metricsDir` 归属对齐。
- **Stage 1（双端熄屏保活/锁态与 `synced` 协议）**：Core + 共享协议 + Node 的 `syncProtocol: 2` / `syncRoundId` / 主动探活 / 唤醒合并探测 / 分页核对 / `synced` 门禁 / `collector.identity`、SQLite 迁移 `115`（`device_calls_one_inflight` 索引范围），以及 Windows/macOS 原生电源与锁态 Helper。
- **Stage 2（GUI 退出弹窗与完整常驻 Daemon 底座）**：独立 `desktop-daemon`、四级 OS 验权 IPC 与包锚定 `runtime-manifest`、双锁分离（`runtime.lock` + `control.lock`）与期望状态账本及仅清场模式、Daemon 独占 Token 刷新与 `(loginGeneration, tokenVersion)` 核验、跨配对唯一 `credentialId` 绑定核验与事务内条件撤销、Windows/macOS 凭据迁移与 Keychain 静默容错、双端 GUI 退出弹窗及真卸载清场。
- **Stage 3（双端登录自启、独立更新协调者与安全点交接）**：独立更新协调者与 `handoff-journal.json`、安装范围全 profile 核查、旧版可信清单保留与候选就绪期限回退、`draining` 活跃回合门禁、端点回收核验、SQLite 迁移 `116`（`cli_team_call_receipts` 持久化协作写收据）、Windows 登录自启与 macOS `SMAppService.agent`（仅唯一默认 profile）及启动恢复门禁。

### 待办 1（Stage 4 · 独立另审）
- 深度抗 Daemon 崩溃的独立故障隔离宿主（外部命令宿主、独立 `stream-observer-daemon`、完整 Runtime 级 `stdio-session-host`），按故障目标独立评审契约后再实施。
- 二期未锁屏物理黑屏虚拟显示器 GUI 操控（macOS `CGVirtualDisplay` / Windows VDD）：仅面向物理屏关闭但系统未锁屏场景，严禁绕过锁屏、会话退出或系统真实睡眠。

### 待办 2（CI 与发布准备阶段实测）
- 合入推送至 `origin/main` 后，第一时间核查 GitHub CI 核心链路测试运行结果并修复发现的问题。
- 待用户明确发起发布准备阶段时，在 Windows 实机与 `ssh mac-air`（明确区分 `release-preview.sh` ad-hoc 制品与 `release-signed.sh` Developer ID 公证制品）完成真实构建、签名、TCC 权限、熄屏/锁屏/合盖保活与唤醒、离线升级交接、候选回退及真卸载清场实测。
