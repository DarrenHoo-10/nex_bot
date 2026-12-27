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
