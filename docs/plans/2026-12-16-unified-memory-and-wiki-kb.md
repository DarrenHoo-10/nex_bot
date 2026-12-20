# NexBot 统一记忆与 LLM Wiki 知识库改造方案

> 状态：已实现（分支 `feat/unified-memory-wiki-kb`） · 基准分支：`origin/main`（`b4226e1b`，含 `MemoryBookshelf` 与 `memory-v2`）

## 1. 改造目标与已确认决策

把目前割裂的 **Hindsight 编码记忆**（Colima + PostgreSQL + 独立插件）与 **NexBot Core 记忆 / 知识库** 收口为同一套引擎，由 NexBot Core 原生提供全部的嵌入、混合召回、更新、版本管理、权限审批与知识库维护能力。

| 决策项 | 已拍板口径 |
| --- | --- |
| 命令分组 | 拆分为两套命令 + 同名 MCP 工具：`nex memory ...`（碎片记忆与项目记忆）与 `nex kb ...`（结构化知识库） |
| 主动与自动双轨 | 两者并存，底层共用同一套 Core 服务、存储、本地向量/重排与审计 |
| 历史数据迁移 | 从 Hindsight 活跃项目库一次性清洗迁移至 NexBot Core，校验召回后下线 Hindsight |
| 权限边界 | 只读与 `create / update / create-book / links` 默认放行（靠版本历史、审计与软删除兜底）；`delete` 必须弹 NexBot 审批卡 |
| 知识库组织理念 | 放宽单篇容量护栏至 50,000 字符，同时按 **LLM Wiki** 思路以「一本书 = 多篇专题页 + 总索引页 + `[[互链]]` 互相索引」组织大块知识（单页 > 12,000 字符软提醒拆页） |

---

## 2. 总体架构

```mermaid
flowchart TD
  subgraph Clients["调用入口（统一走同一套 Core 服务）"]
    CLI["nex CLI / MCP 工具 (nex memory · nex kb)"]
    Hooks["自动双轨引擎 (会话开窗召回 · 会话结束沉淀 · nex-memory-hook.mjs)"]
    UI["NexBot 客户端 (Web · Mac · iOS · Android)"]
  end

  subgraph Core["NexBot Core (server/personal-os)"]
    Hub["CliAgentHub RPC + 审批门禁 (Delete 弹确认卡)"]
    MemSvc["UnifiedMemoryService (记忆 CRUD · 版本 · 取代链)"]
    KbSvc["WikiKnowledgeService (书籍 · 多页 Wiki · 互链索引)"]
    Ret["Retrieval 混合召回 (FTS5 BM25 + 向量 + RRF + Rerank)"]
    Shelf["MemoryBookshelf 投影 (书架 · 目录 · 互链跳转 · CRUD)"]
  end

  subgraph Infra["本机存储与模型服务 (Mac Air)"]
    DB["core.db (SQLite WAL + FTS5 + memory_vectors)"]
    Embed["com.darrenhoo.nex-embed (Qwen3-Embedding-0.6B)"]
    Rerank["com.darrenhoo.nex-rerank"]
  end

  CLI --> Hub
  Hooks --> MemSvc
  Hooks --> KbSvc
  UI --> MemSvc
  UI --> Shelf
  Hub --> MemSvc
  Hub --> KbSvc
  MemSvc --> Ret
  KbSvc --> Ret
  KbSvc --> Shelf
  MemSvc --> DB
  KbSvc --> DB
  Ret --> DB
  Ret --> Embed
  Ret --> Rerank
```

---

## 3. 数据模型设计（Migration 96）

实现文件：`server/personal-os/unified-memory-schema.ts`、`server/personal-os/store.ts`。

1. **统一记忆层**：
   - `workspace_memories`：`workspace / project / bot` 作用域、`fact / decision / rule / lesson / observation` 类别、版本与取代链（`superseded_by`）、软删除（`status='deleted'`）、敏感词与密钥门禁。
   - `workspace_memory_search`：FTS5 `trigram` 虚拟表及增删改同步触发器。
   - `workspace_memory_versions`：每次修改落盘历史版本快照与操作者。
   - `memory_vectors`：无损重建扩展 `kind` 约束以纳入 `'workspace_memory'`，与现有助手记忆、知识库共用向量表。
2. **LLM Wiki 知识库层**：
   - `kb_books`：Wiki 书籍容器（唯一 `slug`、封面、`index_document_id`、状态与版本）。
   - `memory_documents` 增量可空列：`book_id`、`page_slug`、`page_order`、`summary`（对历史单篇文档 100% 兼容，支持加专题页时自动升级为 Wiki 书）。
   - `kb_links`：解析正文 `[[target]]` / `[[target|label]]` 生成双向引用图谱，并汇报死链警告。

---

## 4. 命令与 MCP 工具契约

| 命令 | MCP 工具 | 权限策略 | 说明 |
| --- | --- | --- | --- |
| `nex memory recall <query>` | `nex_memory_recall` | 自动放行 | BM25 + 向量 + RRF + Rerank 混合召回（可选 `--include-kb`） |
| `nex memory list` | `nex_memory_list` | 自动放行 | 按项目 / 类型 / 状态列出记忆 |
| `nex memory show <id>` | `nex_memory_show` | 自动放行 | 查看正文、版本历史与取代链 |
| `nex memory status` | `nex_memory_status` | 自动放行 | 项目记忆统计、向量覆盖率与 Embed/Rerank 健康状态 |
| `nex memory create` | `nex_memory_create` | 默认放行 | 写入记忆（去重、密钥拦截、可选 `--sync-embed`） |
| `nex memory update <id>` | `nex_memory_update` | 默认放行 | 更新或 `--supersede` 建立取代链（支持乐观锁 `--version`） |
| `nex memory delete <id>` | `nex_memory_delete` | **需弹审批** | 推送 `nexbot:memory:confirm` 确认卡，批准后软删并清索引/向量 |
| `nex kb list` | `nex_kb_list` | 自动放行 | 列出所有 Wiki 书籍与既有单文档书 |
| `nex kb toc <book>` | `nex_kb_toc` | 自动放行 | 书籍目录、摘要、页清单、字数与互链统计 |
| `nex kb read <book> [page]` | `nex_kb_read` | 自动放行 | 读取单页正文、出链、反向引用与死链警告 |
| `nex kb search <query>` | `nex_kb_search` | 自动放行 | 知识库混合检索（可限定 `--book`） |
| `nex kb create-book` | `nex_kb_create_book` | 默认放行 | 创建新 Wiki 知识库（含初始索引页） |
| `nex kb create` | `nex_kb_create` | 默认放行 | 新建专题页（超 12,000 字符返回拆页软提醒，硬上限 50,000） |
| `nex kb update <book> [page]` | `nex_kb_update` | 默认放行 | 更新页面正文/摘要/顺序并刷新 `kb_links` 与向量 |
| `nex kb links <book>` | `nex_kb_links` | 自动放行 | 查看或校验全书互链图谱与死链（`--check`） |
| `nex kb delete <book> [page]` | `nex_kb_delete` | **需弹审批** | 推送 `nexbot:kb:confirm` 确认卡，批准后软删单页或整本知识库 |

---

## 5. 双轨自动化与历史迁移

- **双轨引擎**：
  - `server/personal-os/nexagent-memory.ts`：会话沉淀双写进 `UnifiedMemoryService` 并调度本地嵌入；新增 `autoContext(cwd, initialPrompt, mode)` 供会话开窗自动注入（`index / recall / none`）。
  - `server/personal-os/index.ts`：Core HTTP 暴露 `/api/memory/items*`、`/api/memory/auto-context` 及 `/api/memory/library/{toc,create-book,create-page,update-page,delete}`；`runtime.projectMemory` 优先查询本地 `UnifiedMemoryService`，仅在本地空且仍配桥接时回退 Hindsight。
  - `scripts/nex-memory-hook.mjs`：供独立 Claude Code / Codex 终端接入同一 Core 的轻量 Hook 适配（`start` / `capture`）。
- **一次性 Hindsight 迁移**：
  - `scripts/migrate-hindsight-to-nexbot.mjs`：只读导出 Hindsight Bank，过滤 `test / probe / 空库`，清洗 `REF-ID:`，幂等去重入库并分批调用 `nex-embed` 补齐向量，校验 `PRAGMA integrity_check` 与 `foreign_key_check`。上线部署 Core（含 Migration 96）后先在 `.backup` 副本演练再执行迁移。

---

## 6. 客户端 UI 升级

- **Web / Windows / Android**：`LibraryShelf.tsx`（新建知识库）、`LibraryReader.tsx`（新建专题页 / 编辑 / 两步删除）、`LibraryDocument.tsx`（正文下方展示出链与反向引用并支持直接跳转）。
- **macOS / iOS**：`apps/apple/Packages/NexClientKit/Sources/NexClientKit/Networking/MemoryBooks.swift`、`MemoryBookshelf.swift`、`LibraryBookView.swift`、`LibraryDocument.swift` 全量对齐书架新建、页内编辑/删除与双链跳转。
