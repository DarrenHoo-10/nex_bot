# NexAgent 按需安装运行工具（设计稿）

状态（2026-12-07）：第 1 阶段（重新检测）已实现，见第 6 节；第 2 阶段（安装）仍是设计稿。来源待办：`tool:7bdd4666`「NexAgent 支持按需安装运行工具（harness）」。

目标：新建会话时，如果目标电脑缺少所选的运行工具（Claude Code、Codex CLI、Antigravity CLI），显示明确的安装入口。用户确认后只安装这一个工具；装好后自动重新检测，保留当前输入，用户可以继续创建会话。

## 1. 现状与缺口

**检测链路**
- **电脑端**：`prepare()`（`cli-agents-node/bridge.ts` 约 542 行）对每个运行工具只检测一次。
  - Claude/Codex 通过 `probeCli` → `resolveCli`/`cliVersion`（`launch.ts`）检测。
  - Antigravity 由 driver 检测，还要过 `supportsAgyAcp`。
  - 结果缓存在 `prepared`，由 `capability()` 读出。
- **上报**：只在连接建立时的 `hello` 里发送（`server/personal-os/node.ts:428`）。
- **Core**：`hub.deviceOnline` 写入设备能力，再经设备推送和 `listDevices` 发给客户端。
- **网页**：`NewSessionComposer.tsx:61` 只保留已安装的工具；`HarnessPicker.tsx:24-28` 把其余工具显示为禁用的「不可用」；`NewSessionComposer.tsx:98` 会自动切到已安装的工具。
- **Apple**：`AgentNewSession.swift` 和 `CliAgentLogic.swift` 的逻辑相同。

**缺口**
- **G1 只检测一次**：NexBot 运行期间装上的工具，要重连后才出现。
- **G2 没有安装入口**：缺失的工具选不了；「不可用」把未安装、不支持、版本过旧混在一起。
- **G3 没有提示**：缺 Claude/Codex 但有其他工具时，发送按钮只是变灰，不说明原因。`deviceBlocker`（`session-model.ts:306`）只给 agy/zcode 写了提示。
- **G4 Windows 路径**：Claude 官方安装位置 `%USERPROFILE%\.local\bin` 不在 claude 的查找目录里。安装器改了用户 PATH 后，已在运行的进程里 `process.env.PATH` 还是旧的。
- **G5 模型列表缓存**：网页和 Apple 都把模型列表缓存 60 秒，安装后仍会返回旧结果。

## 2. 交互（网页与 Apple 一致）

**运行工具菜单**
- 已安装：正常显示。
- 未安装但这台电脑能装：可以选，标「未安装」。
- Antigravity 版本过旧：保持「需要更新」。
- 其他情况：仍为「不可用」。
- 用户主动选中的缺失工具，不再被自动切走。

**安装条**：占用现有状态行的位置，只占一行。

| 状态 | 文案 | 按钮 |
|---|---|---|
| 缺失 | 未安装 Codex | 安装 · 重新检测 |
| 确认 | 在「{设备名}」上安装 Codex？ | 确认安装 · 取消 |
| 进行中 | 正在安装 Codex… / 正在检测 Codex… | 取消 |
| 成功 | 已安装 Codex {版本}（3 秒后消失） | — |
| 失败 | 安装失败：{原因} | 重试 |
| 装完未找到 | 已安装，但未检测到 Codex | 重新检测 |
| 已取消 | 已取消安装 | 安装 |
| 忙 | 另一个安装正在进行 | — |
| 电脑端旧 | 复用 `CLI_OUTDATED_TEXT` | — |

失败原因文案：
- network：下载失败，请检查网络或代理
- timeout：安装超时
- installer：安装程序出错（代码 N）
- unsupported：这台电脑不支持自动安装
- interrupted：安装中断

**保留当前输入**
- 网页：
  - 正文和附件存在按 draftKey 保存的模块级草稿里；电脑和目录没变，目录、分支、模型选择都保留。
  - 工具变为已安装时，只让该电脑和该工具的模型列表重新拉取（新增 `forgetModels(deviceId, engine)`）。
- Apple：
  - `message`/`images` 是 `@State`，会保留。
  - 需要拆分 `.task(id:)`：工具变为已安装时只重新加载模型列表，不清空已选模型和推理强度。
- 两个客户端看到的进度都来自电脑端推送的同一份快照。

## 3. 协议

**共享类型**（`shared/cli-agents.ts`）
- `CliFeature` 加 `"install"`。
- `CliAgentsCapability` 加 `installable?: CliEngine[]`。
- `CliDeviceView` 加 `installs?: CliInstallJob[]`。

```ts
type CliInstallState = "running" | "done" | "failed" | "cancelled";
type CliInstallFailure = "network" | "timeout" | "installer" | "not_found_after" | "unsupported" | "interrupted";
interface CliInstallJob {
  engine: CliEngine; requestId: string; state: CliInstallState;
  step?: "download" | "install" | "verify"; startedAt: number; endedAt?: number;
  version?: string; failure?: CliInstallFailure; exitCode?: number; detail?: string; already?: true;
}
```

**设备操作**（沿用 `CliOpArgs`/`CliOpResult`）
- `install {engine, requestId}`，超时 20 s
- `install_cancel {engine}`，超时 10 s
- `probe {}`，超时 20 s
- 前两个放进 `CLI_OP_MUTATING`，永不重发。结果「未知」时由推送补上实际状态。

电脑端 → Core 新增两条推送：
- `cli.capability`：重新检测后的能力
- `cli.installs`：安装任务的完整快照，最多 4 条

**Core 路由**：只有所有者可调用；参数用 `isCliDeviceId`/`isCliEngine` 校验。
- `POST /api/cli-agents/install`
- `POST /api/cli-agents/install/cancel`
- `POST /api/cli-agents/probe`

**Hub**
- 检查顺序：
  1. 需要 `install` 特性，否则提示电脑端版本过旧。
  2. 不在 `installable` 里：返回不支持。
  3. 已安装：直接返回 `done/already`。
  4. 同一电脑同一工具已有运行中的任务：返回这个任务，所以连点或两个客户端同时点都只会装一次。
  5. 每台电脑每小时最多 6 次。
- 推送 `cli.capability` 只更新能力，不重置会话同步状态。
- 电脑重新上线时，仍在运行的任务标为 `interrupted`。

**电脑端**（新文件 `cli-agents-node/install.ts`）
- 每台电脑同时只跑一个任务。
- 预检通过后立即返回任务，后台依次执行：下载 → 安装 → 检测。
- 每次状态变化都推送快照。
- 成功后重新检测：清缓存，`prepare()`，推送 `cli.capability`。
- 断开时取消任务；硬超时 15 分钟，到时结束整个进程树。macOS 要用独立进程组启动，否则取消时只杀掉 bash，下载进程还在跑。

## 4. 各平台安装方式（官方原生安装器：用户目录、不需要管理员、不依赖 Node）

统一用 curl 下载（2026-12-07 用户确认：我们本身基于 CLI）。macOS 自带 `/usr/bin/curl`，Windows 10 1803 起自带 `C:\Windows\System32\curl.exe`。官方的 mac 安装命令本来就是 `curl -fsSL <url> | bash`。我们拆成「curl 下载到临时文件 → 运行」两步，以便检查下载结果、记录退出码，并在取消时结束进程。

| 工具 | Windows | macOS |
|---|---|---|
| Claude Code | `https://claude.ai/install.cmd`（cmd 运行；没有时用 `install.ps1`）→ `%USERPROFILE%\.local\bin\claude.exe` | `https://claude.ai/install.sh` → `~/.local/bin/claude` |
| Codex CLI | `https://chatgpt.com/codex/install.ps1`，设 `CODEX_NON_INTERACTIVE=1` | `https://chatgpt.com/codex/install.sh`，同上 |
| Antigravity CLI | `https://antigravity.google/cli/install.ps1` | `https://antigravity.google/cli/install.sh` |
| ZCode | 不支持（桌面应用） | 不支持 |

**执行方式**：所有命令都是写死在电脑端的固定参数，不经 shell 拼接。
1. **下载**：两端都用 `curl -fsSL --proto =https --tlsv1.2 -o <临时文件> <固定 URL>`。
   - 放进新建的临时目录。
   - 代理通过 `HTTPS_PROXY` 环境变量传给 curl。
   - 文件为空或是 HTML 错误页时，判为 network。
   - 另一种做法：直接在 NexBot 托管的终端里运行官方的一行命令，用户能看到全部输出，也能回答安装器的提问。但这样拿不到可靠的退出码，难以判断成败，所以作为安装失败时的退路（「在终端中安装」），不作为默认方式。
2. **运行**：
   - mac：`/bin/bash <file>`（Codex 用 `/bin/sh`）
   - Windows：`.cmd` 用 `cmd.exe /d /c <file>`，`.ps1` 用 `powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File <file>`
   - 工作目录设为用户主目录，结束后删除临时目录。
3. **代理**：规则与 `applyNetwork` 一致，使用系统代理环境变量；设置为「不干预」时不加。
4. **检测**：
   - Windows 先把注册表里的用户 PATH 和系统 PATH 并入当前进程的 PATH。
   - claude 的查找目录补上 `%USERPROFILE%\.local\bin`。
   - 然后 `clearCliCache()`，`resolveCli` 不用缓存，`cliVersion` 取版本；agy 还要通过 `supportsAgyAcp`。

**前提条件**：Windows 需要 System32 下的 curl.exe 和 PowerShell，mac 需要 curl 和 bash，缺少时判为 unsupported。不安装 Node，第一版也不走 npm。Claude 在 Windows 上建议装 Git for Windows，我们不自动装。

**实现前必须在真机上核实**（厂商页面无法直接抓取，以下来自搜索摘要和第三方镜像）：
- 各安装脚本「下载成文件再运行」（不是官方的 `irm|iex` / `curl|bash` 写法）是否仍然正常。
- Claude 的 `install.cmd` 是否仍然提供；Codex 和 Antigravity 在 Windows 上是否有 cmd 版本。
- 安装脚本内部下载二进制时是否走代理。
- `CODEX_NON_INTERACTIVE` 在已有 npm 版 Codex 时的行为。
- Windows arm64 是否支持。
- Claude 的 install.ps1 是否已修复不写 PATH 的问题（anthropics/claude-code#21365）。
- agy 安装器是否会交互。
- 已知遗留：终端继承的是 herdr-core 的旧 PATH。用绝对路径启动 CLI 本身没问题，但 CLI 再启动的子进程要等 NexBot 重启后才能看到新 PATH。

## 5. 安全与范围

**安全**
- **权限**：只有 Core 所有者能调用；电脑必须在线且未吊销。
- **命令**：Core 只传 `{engine, requestId}`。命令和 URL 写死在电脑端，不接受客户端或 Core 传来的版本、URL 或参数。
- **确认**：界面上二次确认，文案写明电脑名和工具名。
- **不对外开放**：不开放给助手工具和协作调度。
- **限制**：每台电脑同时一个任务，每小时 6 次，15 分钟超时；本机控制暂停或断开时拒绝。
- **审计**：记录 `cli.install`、`cli.install_cancel`、`cli.install_result`（状态、失败类型、退出码、版本、耗时），不记录安装输出。电脑端在 `install-logs/` 保留最后 64 KB 输出供排查。

**不在范围内**：更新（包括 agy 的「需要更新」）、卸载、指定版本、安装 Node/Git、ZCode、Linux、CLI 登录。

**首次登录**：三个 CLI 都在第一次启动时于会话终端里登录，用户通过现有远程终端操作。Codex 有首条输入保护，会等到登录完成；Claude 停在登录界面时首条消息会怎样，需要核实。

## 6. 测试与分阶段

**测试**
- `shared/cli-agents.test.ts`：新操作和消息的解析与拒绝；`CLI_OP_MUTATING` 包含 install。
- `cli-agents-node/install.test.ts`（新增）：
  - 按平台查安装配方；参数固定；代理开/关
  - 单任务；已安装时直接返回
  - 取消结束进程树；超时
  - HTML 错误页判为 network；非零退出码判为 installer；装完未找到判为 not_found_after
  - 成功时带版本；清理临时目录
- `windows-path.test.ts`（新增）：PATH 合并只追加、去重、展开变量。
- `launch.test.ts`：能从 `.local\bin` 找到 claude。
- `bridge.test.ts`：重新检测后推送新能力；断开时取消；resync 时重发快照。
- `hub.test.ts`：
  - 推送能力但不重置同步状态
  - 单任务、频率限制、电脑端过旧、重新上线判为 interrupted
  - 路由：非所有者 403、审计不含输出
- 网页：安装条状态推导放在纯函数文件 `install-model.ts` 里测；`api.test.ts` 测三个接口。
- Apple：`CliAgentsTests.swift` 测解码与状态推导，文案与网页一致。
- 人工验证：
  - 环境：干净的 Windows 11 x64（无 Node），分别开/关代理；Apple 芯片 Mac。
  - 每个工具都测：安装、下载中取消、安装中电脑离线、两个客户端同时操作。
  - 最后都要实际创建会话，确认首条消息能送达。

**阶段**
1. **重新检测**（已实现，2026-12-07）：
   - 共享：新特性 `probe`、设备操作 `probe {}` → `{capability}`（不改变状态，可重发，超时 20 s）。没有另加 `cli.capability` 推送：Core 收到结果后直接更新设备能力，再经已有的设备推送发给所有客户端。
   - 电脑端：`bridge.reprobe()` 依次执行：Windows 合并注册表 PATH（`windows-path.ts`）→ `clearCliCache()` → 重新 `prepare()`。并发请求合并为一次。claude 的查找目录补上 `%USERPROFILE%\.local\bin`。
   - Core：`hub.probe()`，路由 `POST /api/cli-agents/probe {deviceId}` → `{device}`。电脑端没有 `probe` 特性时提示 `CLI_OUTDATED_TEXT`。
   - 客户端：
     - 电脑支持 `probe` 时，菜单里缺失的工具可选，标「未安装」，用户选中后不再被自动切走；旧电脑仍为「不可用」。
     - 状态行写「找不到 Codex」，旁边是「重新检测」按钮。
     - 检测到后，网页清掉这台电脑的模型列表缓存，Apple 重新加载模型列表；输入、目录和选项都保留。
2. **安装**：`install.ts`、Hub 任务表与限制、审计、网页安装条、Apple 安装条。
3. **后续（可选）**：登录提示、agy 更新、npm 兜底。
