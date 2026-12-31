# 首次切换与切回

仅使用同一签核版本提供的程序。在已登录桌面的隔离站点先完成[跨用户 WAL 验收](wal-check.md)和[控制合同](control-contract.md)要求的演练。以下操作在管理员终端运行。

## 准备

```sh
cd /Users/Shared/nexbot-local
current/ops/setup/core-site install --plan
current/ops/setup/core-site install --apply
ops/core-site doctor
ops/core-site accounts
```

- 先看安装计划，确认没有覆盖进行中的切换或待封存库。首次安装依照同版安装程序的要求配置。自检只读，逐项显示通过或失败。
- 账号检查列出目录名前 12 位、工作区编号、连接状态、双库完整性和注销标记。确认废弃的目录，准备之前先备份再移出 `data/`，不要放进 `deleted-workspaces/`。注销结果不明的账号先核清。

## 备份和切换

```sh
sw=/Users/Shared/nexbot-local/ops/core-switch
"$sw" init --scope first-cut
"$sw" backup --scope first-cut
"$sw" restore-check --scope first-cut
ops/core-site admission
"$sw" cut --scope first-cut
"$sw" status --scope first-cut
```

首次只运行一次 init。检查本轮 target_database 和 database_oid、备份恢复结果、准入报告。停稳后核对 accounts 中的增减项与空目录。其他账号恢复的目标为 60 秒，超过 5 分钟触发切回。主区交权前核对 10 分钟总窗口。主区交权结果不明时重跑 cut 核实，已交权后由人决定是否切回。

## 故障恢复

```sh
"$sw" rollback --scope first-cut
"$sw" status --scope first-cut
```

| 退出码 | 应看到的结果与操作 |
|---|---|
| 0 | 完成。检查实际流量、主区和其他账号、隔离拒绝项、warnings 和 pg_preservation_pending。 |
| 20 | 未核实。按 guidance.next_command 操作。查看私有日志和实际服务状态，不要手动启停、清 WAL 或覆盖数据。 |
| 30 | 切换失败并已核实旧端恢复。核对告警、故障和封存结果。 |

缺少有效结果按 20 处理。保护日志告警须人工核对可能遗漏的退出与删除。只有在停机已核实、正常候选失败且用户明确确认后，才可执行以下应急切回。它会使主账号登录和设备凭据失效，并关闭主账号及共享飞书的外部通道。

```sh
"$sw" rollback --scope first-cut --confirm-emergency
```

若报告待封存，恢复 PG 后先运行 preserve。只有准备新一轮时才执行 next。新一轮会使用新库，不能复用旧库。

```sh
"$sw" preserve --scope first-cut
"$sw" next --scope first-cut
```

## 平台记忆模型

多工作区 W 服务可选配置 `CORE_MEMORY_PLATFORM_FILE`，值为本机私有 JSON 文件的绝对路径。未配置时不启动管理端口，新用户和已有用户都沿用自行配置。部署前先完成数据库迁移 1054。使用服务账号持有的独立目录和普通文件，目录权限 0700，文件权限 0600，路径不得经过符号链接。配置示例如下。

```json
{
  "listen": "127.0.0.1:26117",
  "operator_token_file": "/absolute/private/memory/operator.token",
  "profiles": [
    {
      "id": "primary",
      "label": "记忆整理",
      "provider": "openai",
      "model": "replace-with-provider-model-id",
      "endpoint": "https://api.example.invalid/v1",
      "api_key_file": "/absolute/private/memory/provider.key",
      "context_window": 128000,
      "max_output_tokens": 4096,
      "background_timeout_seconds": 60
    }
  ]
}
```

- 管理员令牌文件保存独立生成的 32 个随机字节的无填充 Base64URL 文本，供应商密钥文件保存独立的纯文本 API 密钥。凭据由受控渠道写入，不进入仓库、日志、命令行参数或发布包。供应商协议支持 `openai`、`anthropic`，使用公网 HTTPS 基址。平台后台任务的总时限为 10 至 120 秒，省略时默认 60 秒。用户自配调用和交互式反思仍沿用原时限。目录、供应商和凭据变更需要重启 W。变更供应商或模型时分配新 ID，保留历史归属。
- 管理端口只绑定 127.0.0.1，不经公共反向代理。远程管理时通过 SSH 本地端口转发，浏览器访问 `http://127.0.0.1:26117/memory-admin/`。用管理员令牌登录，选择模型并开启“开放使用”。首次默认关闭。选择与版本写入目录内的 `memory-platform-active.json`，备份时保留此文件。停用会暂停平台模型新任务，已提交的请求按实际回执结算。外部整理助手沿用原优先级。
- 用户在记忆设置中选“平台提供”，可以切回“自行配置”。平台来源适用于记忆整理、知识库模型任务和基于事实的反思，独立于聊天、上下文压缩、向量和重排模型。
- 管理页按请求开始时间汇总当前 W 已加载工作区的最近 24 小时、7 天或 30 天数据。按工作区、模型、平台配置 ID 和版本分组。CSV 只包含匹配的明细，并附上 UTC 时间范围和读取失败的工作区数量。留意缺失标记，停用或卸载的工作区需重新加载后才能查询。每次请求只记一次，缓存读写包含在输入里。格式无效但有可信用量的响应计入消耗和失败次数。待核实请求不按预留量推算，核账时需与上游回执比对。这里不做扣费或全站账单结算。
