# Linux 节点 0.1.2 发布验收（2026-12-21）

## 范围

本次只发布 Linux x64 无界面节点。版本 `0.1.2` 包含 Claude Code 首次运行主题选择菜单识别修复和 TokenDance collector。Linux ARM64 保持未发布状态。

来源提交为 `59b1cefee0d1c2f23a90955da34ab4de7f93d020`。

## 产物

| 平台 | 文件 | 大小 | SHA-256 |
| --- | --- | ---: | --- |
| Linux x64 | `nexbot-node-0.1.2-linux-x64.tar.gz` | 54,753,838 | `8e3b9eb75122387dbab464780870203cae58e00dffc1d972b733c38e9673ff82` |

包内核对通过以下内容

- Node.js `v24.18.0`
- herdr-core `0.1.21`
- TokenDance collector
- `client-node/nexbot-node.js` 中包含主题菜单解析逻辑
- `VERSION` 为 `0.1.2`
- `SOURCE_COMMIT` 为 `59b1cefee0d1c2f23a90955da34ab4de7f93d020`

Linux x64 包在 WSL Ubuntu 中解包后运行了 Node 和 herdr-core。TokenDance collector 可执行，但不提供 `--version` 参数。

## 分发

- GitHub 预发布为 [`nexbot-linux-v0.1.2`](https://github.com/DarrenHoo-10/nex_bot/releases/tag/nexbot-linux-v0.1.2)
- 上传了节点包、`SHA256SUMS.txt` 和 `SOURCE_COMMIT.txt`
- GitHub 资产大小和 SHA-256 与本地产物一致
- OSS 发布清单已写入 `linux-x64` 的 `0.1.2` 条目
- 公网更新接口对 `0.1.0` 返回 `available: true` 和 `0.1.2`
- 公网更新接口对当前 `0.1.2` 返回 `available: false`
- 公网下载大小和 SHA-256 与发布清单一致

## 限制

- 没有在真实 Linux 机器上完成配对、会话创建、断线重连和在线升级
- Linux ARM64 没有发布
- Mac Air SSH 在本次发布期间连接超时，因此 OSS 清单使用本机已配置的发布凭据执行。发布结果已通过公网更新接口和下载摘要复核
