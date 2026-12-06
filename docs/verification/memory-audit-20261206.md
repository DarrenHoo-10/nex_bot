# 记忆排查与第 0 期修复（2026-12-06）

对象：生产 Core 0.9.80（main-48fd8cd3）与 Mac Air 上的 Hindsight。方案见 [记忆 v2](../plans/memory-v2.md)。

## 排查方法

全程只读：根工作区和 5 个账号工作区的 `core.db` 用 SQLite 备份接口拷到 Mac 临时目录统计，用完删除；重排回放调用 Mac 本机的 bge 服务；Hindsight 通过 HTTP 接口读库统计与操作记录。

## 发现

| 项 | 证据 |
|---|---|
| Core 没有运行 Hindsight | 发布包无 `memory-runtime`；31 条 `memory_bank_bindings`：18 条 provisioning、13 条 deleted |
| Hindsight 抽取全部失败 | 操作错误 `AuthenticationError 401 Invalid API key`；nex_bot 库 8178 次操作 6098 次失败，最后写入 2026-11-15T18:44Z；nex_stock 最后写入 11-14；12-01 新建的 nex_mall 0 个节点。钩子日志照常记 `retain_ok`（只表示已排队） |
| 召回查询向量超时 | 14 天 138 次，失败 83 次，失败耗时中位 2004 ms（预算 2000 ms），成功中位 1850 ms |
| 会话摘要无效 | 7 天内 269 次调用输出正好 400 token（上限）并记为 invalid，成功的十余次用了 221–378 token；模型 glm-5.3-flash |
| 分类改写 | 有效经验 34 条：仅助手来源 12、助手加用户来源 13、段落档案 9；事实 11 条 |
| 主题碎片 | 38 个有效主题、45 条证据；证据数 0/1/2/3 的主题分别 3/26/8/1 个；用户主题 13、助手主题 25；容器 0 |
| 重复主题 | Qwen3-Embedding-8B 相似度 ≥ 0.85 的主题对 4 对（最高 0.932，同一规则分属用户主题与助手主题） |
| 召回 | 30 天 45 次：10 次有内容、32 次为空、3 次跳过；回放显示空结果多为群聊闲聊或当时主题未生成；重排 0.3 阈值区分正常（相关 0.64–0.999，无关多低于 0.1） |
| 金融助手 0 条记忆 | 72 条消息中 66 条为 `stock-history:` 导入，按规则不进通用记忆；面板一直显示 26 条待处理 |

## 第 0 期生产操作（用户批准）

1. **Hindsight 密钥。** 用脚本从 Core 金库读出默认连接（darren-cpa）的密钥，探测返回 200；`.env` 中三处旧密钥探测返回 401，全部替换（不打印密钥，备份 `.env.bak-20261206-keysync`），重建容器。写入一份文档验证：操作 completed，nex_bot 的 `last_memory_write_at` 变为 2026-12-06。
2. **Hindsight 并发。** 恢复后默认 32 路并发立即触发 darren-cpa 的 429（该账号与 Core 的助手共用）。设 `LLM_MAX_CONCURRENT=2`、`RETAIN_LLM_MAX_CONCURRENT=2`、`CONSOLIDATION_LLM_MAX_CONCURRENT=1`、`MENTAL_MODEL_REFRESH_CONCURRENCY=1`（备份 `.env.bak-20261206-concurrency`）后 3 分钟内 429 为 0。期间 Core 没有助手对话请求，未受影响。
3. **补录。** 失败于 11-15 之后、且之后没有成功写入的文档，按文档只重试最新一次失败（`POST .../operations/{id}/retry`），每批 2 个，跳过探针与临时目录库；共 152 个，首批 3 个成功后在 Mac 后台继续。
4. **本机向量服务。** `deploy/mac-embed/`：Qwen3-Embedding-0.6B（权重 sha256 与 hf-mirror、ModelScope 一致），`127.0.0.1:8082`。单条查询约 45 ms；后台 32 条长文本进行中，一条查询 246 ms 返回；非法输入返回 400。
5. **Core 切换。** 分离进程执行：等待无进行中的工作，备份配置与 6 个数据库到 `~/nexbot/backups/embed-local-20261206-pre`，停服、写入新的 `NEX_EMBEDDINGS_*`（删除硅基流动的 Key）、启动；本地与公网 `/health` 200，受保护接口 401。停服约 9 秒；30 秒内 91 条向量全部用新模型重建，向量请求 4 次全部成功。
6. **新模型的尺度。** 同一批 38 个主题：两两相似度中位 0.356、p90 0.646、最高 0.930（8B：0.410 / 0.641 / 0.932）；证据与所属主题的相似度中位 0.962（8B：0.961），45 条中 1 条低于 0.75。合并阈值不改。

## 第 0 期代码（随下次发版上线）

- 会话摘要输出上限 400 → 2000（`SUMMARY_MAX_OUTPUT`）。
- 向量请求按条数（≤ 32）和字数（≤ 24,000）拆分（`embedRequests`）。
- 记忆面板的待处理数不再计入 `stock-history:` 导入。
- 主题树冻结：后台整理不再运行 `organize`（`TOPIC_TREE_FROZEN`），直接调用与 `memory.topic` 不变。

## 限制

- 补录仍在进行，完成时间取决于 darren-cpa 的限额；探针与临时目录库未补录。
- 新向量尚未经过真实用户的召回；查询向量的成功率与耗时待下次对话后从 `assistant_usage` 复核。
- 第 0 期代码只做了静态检查（lint、类型检查、多语言校验），核心链路测试由推送后的 CI 运行；生产仍是 0.9.80，会话摘要在下次发版前仍会无效。
