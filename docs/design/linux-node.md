# Linux 节点（nexbot-node）

让 NexBot 和 NexAgent 把配置好的 Linux 机器当开发机和服务器来用。2026-12-07 与用户讨论确定范围。使用教程见 [docs/linux-node.md](../linux-node.md)。

## 范围

| 保留 | 去掉 |
|---|---|
| NexAgent 全套：herdr-core 真终端、会话发现与接管、审批卡片、文件预览、git、`nex` 协作 / 密钥 / 待办 | 屏幕控制（服务器无显示器） |
| NexBot 设备工具：`device.info` / `exec` / `list` / `read`（文本与图片） | PDF 解析（`device.read` 返回“不支持”） |
| TokenDance 用量采集 | Claude / Codex 桌面版接入、图形界面、托盘、App 内更新 |

和桌面端一样，登录后一直保持本机控制，没有暂停；`logout` 停止服务并把设备从 Core 移除。

## 结构

- **节点**：`server/personal-os/linux-node.ts`，打包为 `client-node/nexbot-node.js`。`run` 创建与桌面端相同的 `DeviceNode`（经 `createClientNode`），出站 WebSocket 连 Core 的 `/dcp/v1/connect`，不开端口。启动时读取登录 shell 的环境（PATH、代理、nvm），`device.exec` 和 Agent 会话都用它。`status` / `pair` / `logout` 只读写加密的配对记录，不创建 `DeviceNode`（它启动时会把未完成的调用标为未知）。
- **安装**：Core 在 `/api/client/linux/install.sh` 下发脚本（`server/personal-os/linux-install.ts`）。脚本经 Core 取发布清单里的 `linux-x64` / `linux-arm64` 包并校验 SHA-256，装到 `~/.local/share/nexbot-node/versions/<版本>`，`current` 指向当前版本，保留前两个版本（旧终端可能仍在用）。root 运行时为普通用户安装（默认 sudo 用户，否则新建 `nexbot`）并写系统服务；普通用户运行时写用户服务并尝试开启 linger。`KillMode=process`，重启或更新不影响 herdr-core 里的终端。重新运行同一命令（不带配对码）即更新。
- **配对**：由 AI 发起，界面上没有手动入口（用户决定，2026-12-08）。NexBot 助手调用 `device.linux_command`（Core 本地执行，群聊等公开会话拒绝），NexAgent 会话运行 `nex linux command` / `nex_linux_command`（复用 `nex todo` 的 Core 通道，命令名 `linux.command`）。两者都得到一条 10 分钟有效、只能用一次的配对码命令，再用 `device.exec` 或会话自己的 shell 经 `ssh <主机>` 执行。节点用 `POST /api/devices/claim` 换取设备凭据（多工作区下按配对码路由到签发它的工作区）。配对码只存在内存，Core 重启即失效。命令地址用 Core 的公共地址。
- **注销**：节点通过自己的设备连接发送 `{type:"revoke"}`，Core 只允许设备撤销自己。
- **打包**：`node scripts/build-linux-node.mjs --arch x64|arm64` 输出 `release/linux-node/nexbot-node-<版本>-linux-<arch>.tar.gz`，内含官方 Node 24.18.0、锁定摘要的 herdr-core 0.1.21、TokenDance collector（需在同架构 Linux 上编译，或用 `NEX_TOKENDANCE_COLLECTOR_BIN` 提供）。版本号在 `apps/linux/version.json`。`scripts/publish-client-update.mjs` 识别这两个文件名；它们不出现在官网下载卡片里。

## 已知限制

- 国内机器访问 Anthropic / OpenAI 需代理：安装时加 `--proxy`，或在登录 shell 里设置 `HTTPS_PROXY` / `ANTHROPIC_BASE_URL`。
- 小内存机器（如 1.6G）只适合同时跑一个会话，没有按内存限制会话数。
- 未做真机验证：需要在一次性 Linux 机器上走一遍配对、`device.exec`、NexAgent 会话、断线重连、更新和注销。
- Linux 包尚未纳入 AGENTS.md 的“四端同步发布”规则，是否纳入由用户决定。
