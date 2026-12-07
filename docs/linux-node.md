# 把 Linux 机器接入 NexBot

装上 Linux 节点（`nexbot-node`）后，一台 Linux 机器会出现在 NexBot 的「设备」里：

- **NexAgent** 可以在这台机器上开 Claude Code / Codex 会话，在它的目录里写代码。会话跑在机器上的真终端里，断线、更新都不会中断。
- **NexBot 助手** 可以在这台机器上执行命令、读文件、列目录。比如在飞书里说「看下 devbox 的磁盘」。删除文件、重启服务这类危险命令会先弹审批卡片。
- **TokenDance** 会采集这台机器上的 Claude / Codex 用量。

Linux 节点没有屏幕控制，也不能读 PDF。它没有界面，在后台作为系统服务运行。

## 准备

- 64 位 Linux，x86_64 或 ARM64。建议有 systemd（Ubuntu、Debian、CentOS / Rocky 等都有）。
- 系统里要有 `curl`、`tar`、`gzip`、`sha256sum`，常见发行版默认都装了。
- 能访问你的 NexBot Core 地址，例如 `https://bot.nexorai.com.cn`。节点只往外连 Core，**不需要开任何端口**。
- 内存：每个 Claude Code 会话要几百 MB。2 GB 以下的机器建议同时只跑一个会话。

## 第一步：在机器上装好并登录编程 Agent

节点会使用机器上已经装好的 Claude Code / Codex，不会替你安装或登录。请先 SSH 到机器上，用**之后运行节点的那个用户**完成安装和登录：

```bash
# Claude Code
npm install -g @anthropic-ai/claude-code
claude            # 第一次运行按提示登录：复制链接到本地浏览器打开，再把授权码粘贴回来

# Codex
npm install -g @openai/codex
codex login --device-auth   # 无图形界面时用设备码登录
```

如果你用自己的模型网关，就不用登录，在 `~/.profile` 或 `~/.bashrc` 里写好环境变量即可，例如：

```bash
export ANTHROPIC_BASE_URL=https://<你的网关>
export ANTHROPIC_AUTH_TOKEN=<令牌>
```

节点启动时会读取这个用户登录 shell 的环境（PATH、nvm、代理、上面这些变量），所以在 SSH 里能运行的 `claude` / `codex`，节点也能找到。

## 第二步：让 AI 把机器接进来

前提：你的某台已接入 NexBot 的电脑（Windows 或 Mac）能 SSH 到这台 Linux 机器，最好在 `~/.ssh/config` 里配好别名并使用密钥登录。

直接对 AI 说，例如：

- 在 **NexBot** 里：「把 devbox 接入 NexBot」「用我的 Windows 电脑把 aliyun-bj 接进来，走代理 http://127.0.0.1:7890」
- 在 **NexAgent** 的会话里：「把 devbox 接入 NexBot」

AI 会做三件事：

1. 向 Core 要一条一次性的安装命令。NexBot 用的是 `device.linux_command` 工具，NexAgent 会话里用 `nex linux command`。命令 **10 分钟内有效，只能用一次**，你不需要看到或复制它。
2. 在能连上服务器的电脑上执行 `ssh <主机> '<安装命令>'`。这一步会在服务器上安装程序，NexBot 会先弹审批卡片让你确认。
3. 用 `device.inventory` 确认新机器在线。

安装命令只在与你的私聊里发放，群聊里不会生成。

安装时，节点装给哪个用户取决于 SSH 登录用的账号：

| SSH 登录的账号 | 节点装给谁 | 服务类型 |
|---|---|---|
| 普通用户（推荐，用你平时开发的账号） | 这个用户 | 用户服务 `nexbot-node.service` |
| root | 新建或已有的普通用户（默认 `nexbot`，可用 `--user` 指定） | 系统服务 `nexbot-node-<用户名>.service` |

节点**不会以 root 运行**，因为 Claude Code 在 root 下不允许跳过权限确认。

需要时可以让 AI 在命令末尾加参数：

| 参数 | 作用 |
|---|---|
| `--user 名字` | 以 root 安装时，指定节点装给哪个用户（没有会自动创建） |
| `--name 名字` | 在 NexBot 里显示的设备名，默认是主机名 |
| `--proxy 地址` | 给节点和它启动的 Agent 设置代理，支持 `http://`、`https://`、`socks5://` |

如果哪台电脑都 SSH 不到这台机器（比如只能从云控制台登录），可以让 AI 把命令发给你，你在机器上自己运行。

## 第三步：确认已连接

安装结束时会打印一次状态，之后也可以随时查看：

```bash
~/.local/bin/nexbot-node status
```

```
版本　　0.1.0
配对　　https://bot.nexorai.com.cn
服务　　nexbot-node.service（运行中）
连接　　已连接
NexAgent 就绪 · claude 2.1.x、codex 0.1xx
```

回到 NexBot 的「设备」页，能看到这台机器在线，还会显示 CPU、内存和磁盘。

> 如果用的是普通用户、并且看到提示「退出登录后节点会停止」，请执行一次 `sudo loginctl enable-linger <用户名>`，否则断开 SSH 后节点会跟着停掉。

## 怎么用

**用 NexAgent 写代码**：在 NexAgent 里新建会话，设备选这台 Linux 机器，目录选项目所在位置，引擎选 Claude Code 或 Codex。之后的用法和在本机一样：审批卡片、选择题、文件预览、多 Agent 协作都能用。你自己 SSH 上去开的 `claude` / `codex` 会话，也会出现在列表里，可以接着用。

**让 NexBot 控制机器**：在任意对话里点名设备即可，例如「看看 devbox 上哪个进程占内存最多」「devbox 上 ~/app 的 git 状态」。命令以节点用户的身份执行，默认目录是这个用户的主目录。

## 国内机器的网络

阿里云、京东云等国内机器通常连不上 Anthropic / OpenAI，任选一种办法：

- 安装时加 `--proxy http://代理地址:端口`。代理会写进 `~/.config/nexbot-node/env`，以后改这个文件，再重启服务就能生效。
- 在登录 shell 里设置 `HTTPS_PROXY`，或者设置第一步里的 `ANTHROPIC_BASE_URL` 指向可访问的网关。

## 更新

重新运行一次安装命令，**不用带 `--code`**。忘了命令可以用下面这条查看：

```bash
~/.local/bin/nexbot-node update   # 只打印更新命令，不执行
```

更新只会换掉节点程序，已经开着的终端和会话不受影响。旧版本会保留两个，之后自动清理。

## 退出与卸载

退出会停止服务，并把这台机器从 NexBot 里移除：

```bash
# 系统服务（root 安装）要先由管理员停掉服务
sudo systemctl disable --now nexbot-node-<用户名>.service

~/.local/bin/nexbot-node logout
```

如果 Core 当时连不上，`logout` 只会删除本机凭据，请再到「设备」页手动删除这台机器。

要彻底删除文件：

```bash
# 用户服务
systemctl --user disable --now nexbot-node.service
rm -f ~/.config/systemd/user/nexbot-node.service ~/.local/bin/nexbot-node
rm -rf ~/.local/share/nexbot-node ~/.config/nexbot-node

# 系统服务（另外需要）
sudo rm -f /etc/systemd/system/nexbot-node-<用户名>.service && sudo systemctl daemon-reload
```

已经开着的 Claude / Codex 终端不会被自动关掉。如果不再需要，可以在 NexAgent 里结束它们，或者在机器上结束 `herdr-core` 进程。

## 文件位置

| 位置 | 内容 |
|---|---|
| `~/.local/bin/nexbot-node` | 命令入口 |
| `~/.local/share/nexbot-node/current` | 当前版本，指向 `versions/<版本>` |
| `~/.local/share/nexbot-node/data/` | 加密的配对凭据（`key` 和 `device-secrets.db`）、执行日志、会话索引 |
| `~/.local/share/nexbot-node/state.json` | 最近一次连接状态，`status` 命令读的就是它 |
| `~/.config/nexbot-node/env` | 代理等环境变量（可选） |

## 常见问题

**安装时提示「Core 还没有发布 Linux 版节点」**
说明 Core 的发布清单里还没有这个 CPU 架构的安装包，需要先发布 Linux 版节点。

**提示「配对码无效或已过期」**
配对码 10 分钟内有效、只能用一次，Core 重启后也会失效。让 AI 重新接入一次即可，它会取一条新命令。

**断开 SSH 后机器显示离线**
用户服务需要 linger，执行 `sudo loginctl enable-linger <用户名>`。也可以改用 root 安装成系统服务。

**NexAgent 里看不到 Claude Code / Codex**
先在 SSH 里确认这个用户能直接运行 `claude --version` / `codex --version`，然后重启服务：用户服务执行 `systemctl --user restart nexbot-node`，系统服务执行 `sudo systemctl restart nexbot-node-<用户名>`。节点只在启动时读取登录 shell 的环境。

**查看日志**
用户服务：`journalctl --user -u nexbot-node -f`
系统服务：`sudo journalctl -u nexbot-node-<用户名> -f`

**没有 systemd 的机器（例如部分容器）**
安装脚本会提示你自己让 `~/.local/bin/nexbot-node run` 常驻运行，可以用 tmux、supervisord 或容器的启动命令。

## 安全提示

- 接入后，NexBot 和 NexAgent 拥有节点用户的**全部权限**。建议用专门的开发账号，不要把节点装在有生产数据的账号下，sudo 权限按需另给。
- 配对凭据只保存在节点用户的目录里（权限 600）。在「设备」页删除这台机器，它就会立刻失去连接权限。
- 节点只主动连接 Core，不监听端口，也不需要把 SSH 密钥交给 Core。
