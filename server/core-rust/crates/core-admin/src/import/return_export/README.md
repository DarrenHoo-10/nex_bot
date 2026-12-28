# 旧版切回导出

控制器每五分钟运行一次 `core-admin export-return <配置文件绝对路径>`。切回能访问 PG 时，冻结两区后再运行一次，取新结果。PG 不可用时直接读取同一批次的 `latest.json`。命令只读取 PG，不接触 SQLite、保护日志、服务进程或写权。

## 控制器接口

配置文件只允许以下字段，示例值均为占位值。

```json
{
  "scope": {
    "cut_id": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
    "cut_epoch": 1,
    "edge": "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
    "wid": "cccccccc-cccc-4ccc-8ccc-cccccccccccc"
  },
  "cluster": {
    "socket": "/private/pg-socket",
    "port": 5432,
    "database": "example",
    "role": "example_reader"
  },
  "directory": "/private/return",
  "key_file": "/private/keys/export"
}
```

- 使用本机 Unix socket 和 peer 认证。独立只读角色需有两区 schema 的 USAGE、所选表及取证表的 SELECT、BYPASSRLS。禁止超级用户、管理角色和业务表写权限。取证表含 control.authority、principal、import_batch、identity、route、legacy_session、revocation、两区 protection_commit 和主区 sync_head、device_dispatch、tool_calls。两区 wid 必须分别有 edge、runtime 注册。
- 预建 PG 目录外的私有目录，独立提供 32 字节随机二进制导出密钥，和旧业务密钥分开管理。Unix 目录 0700，文件 0600，均用不经符号链接的绝对路径。密钥、登录凭据和业务数据不进参数、日志或明文索引。
- 成功退出码为 0，标准输出一行 JSON，含 `cut_id`、`cut_epoch`、`captured_ms`、`sha256` 和布尔值 `frozen`。取证时间取 PG 事务开始时刻，单位为毫秒。摘要是密文文件原始字节的 SHA-256 小写十六进制。非 0 时不要把输出传给控制器。
- 导出在读取业务数据的同一只读、可重复读事务内检查公共区和主区的 `control.authority`。两行均属于本次切换和代次，且均处于 `FROZEN` 时，密文快照与外部元数据中的 `frozen` 才为真。定时导出可以为假。此标记独立于主区是否完成导入，未完成导入的主区仍不能用表差集推算删除。
- 目录结构为 `<directory>/<cut_id>-<cut_epoch>/latest.json` 和同目录 `<captured_ms>-<sha256>.enc`。每批单写者，先刷盘并复读密文，再原子替换索引，保留三代。索引内容与标准输出相同。按已选摘要定位密文，不重新选最新一份，不向前回退尝试过期备份。
- 读取时用 `import::return_export::load` 核对密文摘要、认证标签、两区、批次、代次、冻结标记、时间和各表计数及摘要。有效期 15 分钟，读取时允许本机时钟落后取证时间至多 5 秒。控制器另核切换起点。在线常规切回须取得 `frozen=true`，不能用时间先后替代。旧格式缺少标记时按假处理。离线时报告从取证时间到切回的空窗，补查独立保护日志。缺失、过期或损坏交给控制器处理，不自动降级。

## 数据含义

密文采用共用 WorkspaceCipher 的 JSON 信封。内部为 `snapshot` 和 `tables`，后者按类别与旧表名给出行数和紧凑 JSON 数组的摘要。每份证据来自同一个只读、可重复读事务。状态和内容的列名、类型、空值、布尔值、JSON 与数组读取复用现行导入定义。行序按映射键固定。普通输入和转发回执不带回。

| 字段 | 整理器用法 |
| --- | --- |
| state | 按旧主键更新状态。混装 secrets 与 user_preferences 仅选登录、设备配对、昵称提示和知识提醒。设备结果保留 wire_hash，团队命令按 updated_at 取最近 24 小时。父行不在副本时跳过并计数。 |
| inventory | 业务密钥只取编号。其余只有存活键、引用和删除、归档、停用等标记。只用已覆盖的同名集合和切前副本比对物理删除，不回填新增内容。 |
| evidence | 取证专用。包括 PG 路由和撤销、按区封存的保护事件、设备参数摘要、渠道和派发键、同步水位以及已遗忘和已替换的消息编号。不可把这些记录直接当成旧表整行。 |
| public_ready、primary_ready、unavailable | 公共区未就绪时无有效导出。主区未就绪时只导公共区。主区已就绪但仍有缺域时，正式构建拒绝发布和读取。只有隔离测试构建可以验证缺域时原文不被误删。 |

审批规则、助手审批模式和全局自动审批走状态表。全局设置和加密脚本按导入时的单例约束合并，缺脚本沿用旧版空串。模型连接和 CLI 账号只导存活键、状态、默认选项和凭据引用，撤掉失效连接和丢失的账号，不导入新增 CLI 配置、配额或 API 内容。

消息删除作业只回传归属、消息编号和完成时间。已完成的复核按消息匹配，未完成的保留在旧版队列。完成复核的记忆如果经 PG 修订，按旧版本引用找到当前版本，仅向原有条目写回修订后的正文和引用。新记忆不写入旧库。

反向投影跳过合成 rowid、PG 默认列和派生列。无可逆转换的选中列会使导出失败。公共身份取完整 control 映射，共享飞书应用取 control 的凭据和资料。跳过精简的 app 身份和共享飞书投影、附件字节、向量和收件正文。设备退役摘要与被遗忘任务在相应域映射到位前直接读取已有单键账本。导入模块仍为注释占位时构建脚本记录缺项，模块到位后直接引用其 TABLES，列对照始终由导入映射提供。
