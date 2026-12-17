# NexComputer

NexComputer 是 NexBot 自研的 macOS 电脑操控驱动（Swift / SwiftPM，仅依赖 Xcode Command Line Tools，支持 macOS 14+），用于在 Mac 上替代第三方 `cua-driver`，同时也可作为独立守护进程、CLI 和 MCP 服务器供 Claude Code、Codex 等任意 agent 使用。

## 目录结构

```text
apps/mac-computer/
├── Package.swift
├── Resources/
│   ├── Info.plist                  # NexComputer.app（bundle id: cn.nexorai.nexbot.computer）
│   └── Fixture-Info.plist          # 测试用 NexComputerFixture.app
├── Sources/
│   ├── nex-computer/
│   │   └── main.swift              # CLI 入口（serve / stdio / mcp / call / list-tools / describe / ping / doctor / version）
│   ├── NexComputerCore/
│   │   ├── Core/                   # JSONValue、ToolSpec、ToolResult、ToolRegistry、ToolExecutor（串行闸门）
│   │   ├── AX/                     # Accessibility API 封装
│   │   ├── Windows/                # WindowList 与运行中应用封装
│   │   ├── Snapshot/               # 快照存储、element_token、坐标映射与 TargetResolver
│   │   ├── System/                 # 权限实测、显示器/指针、应用列表与后台启动、窗口前置/定位、剪贴板
│   │   ├── Observe/                # 窗口观察、桌面观察、局部放大、状态核实
│   │   ├── Input/                  # 后台/前台输入投递、急停保护
│   │   ├── Server/                 # Wire 行协议、Unix Socket 守护进程、自动拉起、MCP JSON-RPC 2.0 服务器
│   │   └── Tools/                  # SystemTools / ObserveTools / ActTools 工具注册
│   └── NexComputerFixture/         # 端到端测试用原生 AppKit 窗口
├── Tests/NexComputerCoreTests/     # 单元测试
├── scripts/
│   ├── bundle.sh                   # 编译并打包签名 NexComputer.app
│   ├── install.sh                  # 安装到 ~/Applications 并创建 ~/.local/bin/nex-computer 软链
│   └── dev-macmini.sh              # 远端测试机同步/编译/测试/联调循环脚本
└── skill/
    └── SKILL.md                    # Agent 使用指南（mac-computer）
```

## 编译与测试

### 本地（macOS 14+）

```bash
swift build
swift test
```

### 远端测试机（Mac mini）开发循环

使用 `scripts/dev-macmini.sh <tag> <command>`（`<tag>` 用于隔离不同开发者的构建目录与独立 socket）：

```bash
# 同步代码并运行离线单测
scripts/dev-macmini.sh inf test

# 同步、编译并用固定开发证书打包 NexComputer.app 和 NexComputerFixture.app
scripts/dev-macmini.sh inf build

# 重启该 tag 的独立守护进程并调用工具
scripts/dev-macmini.sh inf restart
scripts/dev-macmini.sh inf call check_permissions
scripts/dev-macmini.sh inf call get_screen_size

# 启动测试窗口并查看其状态文件
scripts/dev-macmini.sh inf fixture
scripts/dev-macmini.sh inf state

# 查看守护进程日志 / 结束测试进程
scripts/dev-macmini.sh inf logs
scripts/dev-macmini.sh inf stop
```

## 打包与安装

### 单独打包

```bash
# 使用固定签名身份（推荐，保留 macOS TCC 授权）
NEXCOMP_SIGN_IDENTITY="Your Signing Identity" scripts/bundle.sh --release ./dist

# 指定钥匙串（可选）
NEXCOMP_SIGN_IDENTITY="NexComputer Dev Signing" \
NEXCOMP_KEYCHAIN="$HOME/Library/Keychains/nexcomputer-dev.keychain-db" \
scripts/bundle.sh --debug ./dist
```

未设置 `NEXCOMP_SIGN_IDENTITY` 时会退回 ad-hoc 签名并输出警告（每次重编译后 macOS 都会要求重新授权）。

### 安装到本机

```bash
scripts/install.sh
```

该脚本会：
1. 以 `--release` 打包 `NexComputer.app`；
2. 若默认 socket 上已有旧的 `NexComputer.app` 守护进程，核对进程路径后优雅停止；
3. 安装到 `~/Applications/NexComputer.app`；
4. 创建软链 `~/.local/bin/nex-computer`；
5. 输出 Claude Code、Codex 的 MCP 注册方式和 `skill/SKILL.md` 安装指引（**不会自动修改任何 agent 配置文件**）。

### 常用 CLI 子命令

- `nex-computer serve [--socket P] [--pid-file F]`：启动 Unix socket 守护进程（默认 `~/Library/Caches/nex-computer/nex-computer.sock`，权限 `0600`、仅服务同 uid 对端）。
- `nex-computer stdio`：在 stdin/stdout 上运行原生行分隔 JSON 协议（NexBot 内嵌用）。
- `nex-computer mcp [--socket P] [--no-launch]`：在 stdio 上运行 MCP JSON-RPC 2.0 服务器（默认自动经 LaunchServices 拉起 `NexComputer.app`）。
- `nex-computer call [--socket P] [--no-launch] [--json] <tool> [<args-json> | -]`：调用工具并打印结果（截图自动落盘并打印路径）。
- `nex-computer list-tools [--socket P] [--no-launch]`：列出守护进程提供的全部工具。
- `nex-computer describe [--json] <tool>`：离线查看工具说明与参数 JSON Schema。
- `nex-computer ping [--socket P] [--no-launch]`：检查守护进程状态。
- `nex-computer doctor [--socket P]`：诊断版本、App 路径与签名、守护进程状态及权限，并给出修复建议。

## 权限与授权

NexComputer 需要两项 macOS 隐私授权：
- **辅助功能（Accessibility）**：用于读取控件树、AX 交互、前置窗口及调整窗口位置尺寸。
- **录屏与系统录音（Screen Recording）**：用于通过 ScreenCaptureKit 截取窗口与桌面图像。

独立使用时，CLI 和 MCP 会通过 `/usr/bin/open -n -g -a NexComputer.app --args serve` 经由 LaunchServices 拉起守护进程，使 macOS 将 TCC 权限稳定归属到 `NexComputer.app`（`cn.nexorai.nexbot.computer`），而不是零散归属在各个终端或 IDE 上。授权一次后，所有客户端均可共用。使用 `nex-computer doctor` 可随时检查状态。

## 后台输入怎么送达

- **优先走 AX**：按钮按 `AXPress`，文本写 `AXSelectedText` / `AXValue`，不产生任何鼠标键盘事件。像素坐标落在有 AX 动作的控件上时也走这条路。写文本框时会先把焦点给这个输入框（App 的编辑回调、绑定才会触发），写完把 App 内原来的焦点还回去。
- **像素事件**：没有 AX 动作的区域（画布、游戏、自绘控件）用 `CGEvent.postToPid` 直接投给目标进程，不经过 WindowServer 的命中测试，所以要补上它本该打的标记：窗口号（字段 51，AppKit 读入 `NSEvent.windowNumber`）、指针下窗口（字段 91/92），以及用私有函数 `CGEventSetWindowLocation` 写入窗口内坐标。缺了窗口号，事件能到进程但 AppKit 不派发给任何视图。目标 App 不会被激活，真实鼠标也不会动。
- **已验证范围**：macOS 27.0 上，Fixture 画布的后台点击、右键、双击、滚动、拖拽、按键都能送达，前台应用保持不变。macOS 27 的窗口坐标按窗口左上角为原点；更早的系统按屏幕坐标写入，这一点没有实机验证。
- **边界**：像素事件发出后无法从 AX 确认效果，结果标为 `unverifiable`，需要重新观察。App 在后台时被系统禁用的命令（如文档的「保存」）返回 `background_unavailable`。Chromium / Electron 的网页内容会过滤合成事件，这里没有做专门处理，也没有测过。

## 与 NexBot 的关系

- **NexBot 内嵌模式**：NexBot 在 macOS 上直接以子进程方式运行 `nex-computer stdio`（行分隔 JSON 协议），此时进程受 NexBot 托管，辅助功能与录屏授权归属在 `NexBot.app` 名下，不需要单独安装 `NexComputer.app`。
- **独立共享模式**：其他本地 agent（Claude Code、Codex 或终端脚本）通过 `nex-computer call` 或 `nex-computer mcp` 访问常驻的 `NexComputer.app` 守护进程，由 `NexComputer.app` 统一持有授权与串行执行闸门。
