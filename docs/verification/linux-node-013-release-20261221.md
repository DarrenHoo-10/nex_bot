# Linux 节点 0.1.3 发布验收（2026-12-21）

## 范围

本次只发布 Linux x64 无界面节点。版本 `0.1.3` 修复 Claude Code 2.1.353 首次运行主题菜单识别。Linux ARM64 保持未发布状态。

来源提交为 `ad863315a96d20ace076b90cea444159bea48947`。

## 产物

| 平台 | 文件 | 大小 | SHA-256 |
| --- | --- | ---: | --- |
| Linux x64 | `nexbot-node-0.1.3-linux-x64.tar.gz` | 54,753,925 | `c9ca54f235489a92269dcf0a99e132d5a8916e5f5b604cce1d87e02855a9a3a2` |

包内核对通过以下内容

- Node.js `v24.18.0`
- herdr-core `0.1.21`
- TokenDance collector
- 主题菜单解析支持无编号选项、`❯ ✓` 选中标记和带附加提示的底部 footer
- `VERSION` 为 `0.1.3`
- `SOURCE_COMMIT` 为 `ad863315a96d20ace076b90cea444159bea48947`

Linux x64 包在 WSL Ubuntu 中解包后运行了 Node 和 herdr-core。TokenDance collector 可执行，但不提供 `--version` 参数。

## 分发

- GitHub 预发布为 [`nexbot-linux-v0.1.3`](https://github.com/DarrenHoo-10/nex_bot/releases/tag/nexbot-linux-v0.1.3)
- 上传了节点包、`SHA256SUMS.txt` 和 `SOURCE_COMMIT.txt`
- GitHub 资产大小和 SHA-256 与本地产物一致
- OSS 发布清单已写入 `linux-x64` 的 `0.1.3` 条目
- 旧版本 `0.1.0` 更新接口已返回 `0.1.3`
- 当前版本 `0.1.3` 更新接口返回 `available: false`
- Core 缓存刷新后，公网下载大小和 SHA-256 与发布清单一致

## 限制

- 未在真实 Linux 机器上完成配对、会话创建、断线重连和在线升级
- Linux ARM64 没有发布
- Mac Air SSH 在本次发布期间连接超时，因此 OSS 清单使用本机已配置的发布凭据执行。发布结果通过公网接口和下载摘要复核
