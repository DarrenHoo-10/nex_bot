# 记忆 v2：按实体重建助手记忆

状态：已定方案（2026-12-06），第 0 期已完成，第 1 期起按本文实现。范围：Core（`server/personal-os`）、Mac 上的记忆服务、Hindsight（编码代理记忆）。
前置：[记忆重新设计](memory-recall.md)、[用户主题与助手主题](user-topics.md)。本文取代后者的“默认只给负责助手”和“主题树”两部分。
排查证据见 [记忆排查与第 0 期修复](../verification/memory-audit-20261206.md)。

## 1. 现状与问题

线上有两套互不相通的记忆：

| | 助手记忆（Core 自研） | 编码记忆（Hindsight） |
|---|---|---|
| 服务对象 | NexBot 助手 | Claude Code、Codex 等编码代理（含 NexAgent 会话） |
| 存储 | 每个工作区的 `core.db` | Mac Air 上 colima 里的 Hindsight + PostgreSQL |
| 规模（12-06） | 根工作区 45 条事实和经验、38 个主题 | nex_bot 库 5330 个节点、约 10 万条边 |

生产 Core 从未运行过 Hindsight：发布包没有 `memory-runtime`，各工作区 31 条 `memory_bank_bindings` 都停在 provisioning 或 deleted。

助手记忆的问题（根因）：

1. **分类被代码改写。** `assistant-memory.ts` 的 `retain` 只要来源含助手消息或段落档案，就强制记为 `experience`。引用了用户原话的 24 条里 13 条被记成经验。
2. **分区太多。** `fact` 只进用户主题且只由负责助手归并，`experience` 只进本助手私有主题，再按助手隔离。同一件事最多拆成 4 个主题，38 个主题里 26 个只有 1 条证据，25 个锁在单个助手私有空间。
3. **主题之间不去重。** 同一批新事实各自建主题，之后只合并同名用户主题。证据并入已有主题时相似度中位 0.961，合并阈值 0.75 不是主因。
4. **主题树从未生效。** 0 个容器；建容器要求证据跨 14 天，现有数据达不到。
5. **召回向量多半超时。** 查询向量只有 2 秒预算，硅基流动从 Mac 调用中位 1.9–2.0 秒，60% 超时。

## 2. 已定决定（2026-12-06，用户）

1. 用户的记忆默认共享给所有 1:1 助手；健康、财务账户、证件与凭据、家庭与人际需要用户点名授权；群聊里不召回用户的私人记忆。
2. 查询与后台向量改用 Mac 本机模型（Qwen3-Embedding-0.6B）。
3. NexAgent 会话里用户做的决定进入用户记忆。
4. Hindsight 只做编码记忆，以后加只读桥接，不作为助手记忆的引擎。
5. 删除 Core 里不运行的 Hindsight 适配代码和遗留绑定。
6. 主题树先冻结（后台不再整理，代码和表保留），实体页上线后删除。

沿用的原则（2026-10-29）：宁可不归，也不错归；资料主要来自对话，不做导入管线；不另建“项目”层。

## 3. 数据模型

```text
原文      消息、段落档案、记忆文档；来源哈希校验不变
事实      一句话，带来源和时间；新增：谁说的、关于谁、类别、生效/失效时间、状态、敏感级别
实体      项目、服务、设备、账号、人、群……每个真实对象一条，带别名和类型，可以“属于”另一个实体
关系      事实提到实体；事实取代事实；事实导致事实；实体属于实体
实体页    每个实体一页，替代主题与容器：现状、规则与决定（带日期）、变更历史、未决问题，≤ 400 Token
核心记忆  关于用户 + 可访问实体的索引 + 助手自己的做法，≤ 1500 Token（不变）
```

```sql
CREATE TABLE memory_entities(
  id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL,
  kind TEXT NOT NULL,            -- project | service | device | account | person | group | concept
  name TEXT NOT NULL, aliases_json TEXT NOT NULL DEFAULT '[]',
  scope TEXT NOT NULL,           -- user | bot:<id> | group:<id>
  parent_id TEXT,                -- 属于哪个实体（两级即可，取代容器）
  page_id TEXT,                  -- 实体页，沿用 assistant_memories(kind='topic') 的一行
  created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL) STRICT;
CREATE TABLE memory_fact_entities(fact_id TEXT NOT NULL, entity_id TEXT NOT NULL, PRIMARY KEY(fact_id, entity_id)) STRICT;
CREATE TABLE memory_links(
  from_id TEXT NOT NULL, to_id TEXT NOT NULL,
  type TEXT NOT NULL CHECK(type IN ('supersedes','caused_by','same_as')),
  actor TEXT NOT NULL, created_at INTEGER NOT NULL, PRIMARY KEY(from_id, to_id, type)) STRICT;
ALTER TABLE assistant_memories ADD COLUMN asserted_by TEXT;  -- user | assistant | tool
ALTER TABLE assistant_memories ADD COLUMN about TEXT;        -- user | world | assistant
ALTER TABLE assistant_memories ADD COLUMN scope TEXT;        -- user | bot | group:<id>
ALTER TABLE assistant_memories ADD COLUMN sensitivity TEXT;  -- normal | restricted
ALTER TABLE assistant_memories ADD COLUMN valid_from INTEGER;
ALTER TABLE assistant_memories ADD COLUMN valid_to INTEGER;
```

时间边和语义边不落库：查询时按时间窗口和向量相似度算出。第一期实体页沿用 `kind='topic'` 的行，召回、核心记忆和各端记忆界面的接口不变。

## 4. 写入（后台，每批）

1. **抽取。** 模型对每条给出：陈述、谁说的、关于谁、类别、涉及的实体名、截止日期、它取代了哪句旧话。
2. **校验。** 标成“用户说的”必须引用至少一条用户消息；已删除和含密钥的来源剔除；完全相同的只追加来源。取代现在的强制改写。
3. **实体归一。** 别名精确匹配；否则名称向量相似度 ≥ 0.85 且类型相同；0.70–0.85 之间交给模型批量判断；再否则新建。合并都能撤销（沿用 `assistant_topic_moves`）。
4. **对账。** 取同一实体下最接近的 8 条事实，模型判断：重复（只追加来源）、更新（旧事实标为被取代并连边）、冲突（两条都留，下次对话时向用户确认）、新增。
5. **刷新实体页。** 每轮最多 6 页，沿用每日预算与失败退避。
6. **生成向量。** 按条数（≤ 32）和字数（≤ 24,000）拆请求。

## 5. 召回（每个任务一次）

1. 门控不变：短句、闲聊跳过。
2. 认出实体：查询里出现的名称或别名；查询向量与实体向量相似度 ≥ 0.6。
3. 候选：关键词 + 向量 + 命中实体的实体页和有效事实，沿“属于”再走一层。
4. 被取代的事实只保留最新一条；历史用 `memory.search` 展开。
5. 重排后按 2000 Token 打包，实体页在前、事实在后；重排阈值 0.3 已在真实数据上验证。

目标：召回 p95 ≤ 1.5 秒，向量降级 < 5%。

## 6. 范围与权限

| 范围 | 内容 | 谁能看到 |
|---|---|---|
| 用户 | 关于用户的事实、偏好、决定，项目与环境事实 | 用户在 1:1 对话里用到的所有助手 |
| 用户 · 受限 | 健康、财务账户、证件与凭据、家庭与人际 | 用户点名授权的助手（沿用 `memory.topic` 的原话授权与撤销） |
| 助手 | 助手自己的做法和教训 | 该助手 |
| 群 | 群聊里产生的事实 | 只在该群；群里不召回“用户”和“受限” |

敏感级别由抽取时的类别和固定规则共同决定（健康、饮食过敏、证件、账户与凭据类关键词一律受限），模型只能把条目标得更严，不能放宽。

## 7. 健康与告警

- 每天汇总：每个后台步骤的成功与失败、抽取产出、积压、向量覆盖率、召回结果（命中、空、跳过、降级）、向量与重排的 p95 和失败率、过期实体页。
- 告警发到用户的 NexBot 通知：某步骤连续失败 3 轮；1 小时内召回降级超过 20%；有积压但 24 小时没有成功写入。
- 记忆面板直接显示这些状态。

## 8. NexAgent 与 Hindsight

- **NexAgent 决定进入用户记忆。** 前提是会话摘要可用（第 0 期已修输出上限）。从会话摘要与轮次摘录中只抽取用户的决定、规则和偏好，挂到对应项目的实体下；来源记为会话轮次，原文哈希存在 Core。
- **Hindsight 只读桥接。** 助手在用户的 1:1 对话里可以只读查询对应项目的 Hindsight 库（按仓库名映射），结果标注来源，不写回助手记忆；群聊里不可用。
- **Hindsight 运维。** 每小时检查活跃库的 `last_memory_write_at` 和失败率，24 小时没有写入且失败率超过 50% 就告警；临时目录和 worktree 映射回主仓库的库，探针库清理需用户确认清单。

## 9. 迁移（第一期）

线上数据量小（45 条事实和经验、38 个主题），一次迁完：

1. 备份相关表，在每个工作区的 `.backup` 副本上预演。
2. 用来源角色加一次模型复判，重新分类全部事实与经验。
3. 为现有主题抽取实体，合并重复组（相似度 ≥ 0.85 的 4 对），生成实体页；旧主题标为退役，保留回滚。
4. 重建各助手的核心记忆索引。
5. 清理遗留的 bank 绑定（决定 5）。

验证用 30 天内的 45 次真实召回做回放集，对比迁移前后的命中。

## 10. 分期

| 期 | 内容 | 验收 |
|---|---|---|
| 0 止血 | Hindsight 换密钥、降并发、补录；本机向量服务与 Core 切换；会话摘要输出上限；向量请求按字数拆分；金融助手待处理计数；冻结主题树 | 已完成，见验证记录 |
| 1 底座 | 第 3–5 节的表、写入与召回；实体页替代主题（接口兼容）；迁移；健康指标；删除 Hindsight 适配代码（决定 5） | 相似度 ≥ 0.85 的重复主题对为 0；只有 1 条证据的页 < 40%；用户的规则和决定被记成经验的比例 < 5%；召回 p95 ≤ 1.5 秒 |
| 2 范围 | 第 6 节：默认共享、受限类别、群范围；精简 `user_topic_access` 与主题树 | 群里召回不到用户范围；受限内容只有授权助手可见 |
| 3 桥接与图谱 | NexAgent 决定入记忆；Hindsight 只读桥接；记忆图谱（Web 与 Apple 同步） | 各项单独验收 |

## 11. 实现进度

- **第 0 期**：已上线（随 0.9.81）。
- **第 1 期第 1 步**（分支 `memory/v2`）：
  - 迁移 81 增加 `asserted_by`、`about`、`sensitivity`；抽取按“关于谁”定 `fact`/`experience`，“用户说的”须引用用户消息，去掉按来源角色强制改成经验的规则（`classifyItem`）。
  - 受限类别：按类别或关键词标记，受限事实只进受限主题；受限的用户主题只有制作者和被授权的助手可读（`visibility`）。
  - 群聊隔离（`memory-scope.ts`）：公开受众（飞书群话题、从中派出的后台任务与委派）的任务里，召回、`memory.search`、精确引用展开、原文搜索和核心记忆只用公开对话里说过的内容；`memory.read` 不读私人文档；`memory.topic` 与“关于用户”的共享行不可在群聊里调整；同伴目录不带主题名。例外：主人单独授权给某个群的文档（`memory-shares.ts`），正文直接放进该群的提示词，逐次实时读取。
  - 现状说明：11-27 起所有助手已能读全部用户主题，所以“默认共享”的读取一侧早已生效；第 1 步补上的是受限门槛和群聊隔离。
- **第 1 期第 2 步**（分支 `memory/v2-cleanup`，迁移 82）：已有安装的一次性清理，新装没有可清理的。
  - `classes-v1`：迁移前的事实与经验按新规则重读，依据变成事实的助手主题在同一轮合并时升为用户主题。
  - `dedupe-v1`：相似度 ≥ 0.82 或标题规范化后相同的主题对，由模型判断是否同一件事，是则并入较早的一个，记一次可撤销的合并；受限与普通主题不合并。
  - 调整：独立的实体表与“实体页”放到第 3 期做可视化时再加。线上测出的重复（4 对相似度 ≥ 0.85）和隔离，由重新分类加去重解决，不依赖实体。
- **第 1 期第 3 步**（分支 `memory/v2-health`，迁移 83）：健康检查每十分钟一次，需要处理的情况作为高优先级待办发到收件箱，恢复后再出现才再提醒。
  - 后台整理某一步连续失败 3 次。
  - 一小时内召回的查询向量或重排失败超过 20%。
  - 记忆提取停滞超过一天。
  - 一天内会话摘要多数无效。
  - 配置了只读桥接时，每小时检查本周用过的仓库在 Hindsight 的写入是否多数失败。
- **决定 3、4**（同一分支，迁移 84）：
  - NexAgent 轮次中用户的决定按项目写入共享文档“NexAgent 决定 · <项目>”。
  - `memory.search` 的查询写成 `project:<仓库名> <问题>` 时，只读查询编码代理在该仓库的记忆，仅私聊，由 `NEX_HINDSIGHT_URL`、`NEX_HINDSIGHT_API_KEY` 配置。用前缀而不加 broker 字段，每次模型调用携带的声明不变大。
- **决定 5（删除 Hindsight 适配代码，分支 `memory/drop-adapter`，迁移 85）**：
  - `toAnthropic`/`fromAnthropic` 移到 `anthropic-messages.ts`。
  - 删除 `memory-service.ts`、`memory-gateway.ts`、`memory-plugin.ts`、`memory-ledger.ts`、`hindsight.ts`、`hindsight-service.py`、记忆运行时脚本，以及插件设置接口和 `/api/memory/publish`。
  - `memory.ts`、遗忘、助手删除、删消息复核与任务召回只走 Core 自己的记忆。没有记忆设置的助手，召回与综合返回 disabled。
  - 迁移 85 保留了原先预留的版本号，已经执行 86 及后续迁移的库也会补跑。先把历史任务读过的文档和消息引用转入 `assistant_memory_uses`，再按外键顺序移除旧表，完成只剩本地清理的遗忘请求并移除插件密钥。
  - 发布前在各工作区的备份副本上预演。若检测到外部投递尝试、服务端回执或待核实的外部删除记录，迁移会中止并保留原表。先在旧版本核对和处理外部数据，保留原始备份，不能直接补写版本号跳过检查。
  - 遗忘指定文档（用户 2026-12-06 决定）：只清文档本身和由它派生的记忆，读过它的对话保留。原来经由共享库会停掉所有助手的任务、清掉所有会话归档，范围过宽。按关键词遗忘不变。
  - `/api/state` 仍带 `memoryEngine`（`status: not_installed`），让 0.9.81 及以前的 Mac/iOS 照旧显示查找与遗忘；新版 Apple 不再依赖它，也不再显示插件说明。`memoryPlugin` 字段已去掉。
  - `memoryRuntime` 选项保留为空操作，避免改动上百处测试调用。
- **第 3 期**：记忆图谱（实体、属于、取代与导致关系的可视化，Web 与 Apple 同步）。

## 12. 验证

按 [docs/verification/README.md](../verification/README.md)：只在临时目录的隔离实例里验证写入，用合成模型与合成检索服务；不碰线上数据。迁移在线上数据的 `.backup` 副本上预演。提交与推送只跑静态检查，核心链路测试由 CI 运行。
