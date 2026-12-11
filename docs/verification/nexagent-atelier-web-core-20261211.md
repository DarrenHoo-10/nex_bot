# NexAgent 暖石极简重构、语音实时居中编辑与时间线管理员门控 · Core 与 Web 端部署记录（2026-12-11）

## 发布范围

按用户要求先行部署 **Core 服务端与 Web UI** 供线上预览 UI（本次未重打/发布 Windows、Android、Mac、iOS 客户端安装包，待 Web 视觉确认后再统一四端发版）。

- 生产提交：`main` @ `60e13a658bdcae07eb90e26d9c204ff92c67d16c`
- Mac Air 线上发布目录：`~/nexbot/releases/main-60e13a65-20261211`（由 `main-b56e9294-20261211` 切换）
- 切换前备份：`~/nexbot/backups/main-60e13a65-20261211-pre`
- 公网地址：`https://bot.nexorai.com.cn`

## 变更摘要

1. **NexAgent 极简暖中性（Claude / Linear 风格）重构**：新增并默认启用 `atelier`（「暖石极简」）主题，去除高开销模糊光晕与渐变气泡，改用暖白/深炭灰画布、1px 细边与中性气泡（Web 与 Apple 原生代码已同步合入 `main`）。
2. **语音实时居中识别与就地编辑**：按住开始说话即在屏幕中央实时展示识别文字（去掉“准备中…”状态）；滑到编辑松手后在中央气泡内就地编辑，提供「取消 / 确认 / 发送」三个操作，服务端 Google 听写忽略空帧防闪烁。
3. **时间线管理员门控**：`/api/state` 下发 `workspaceAdmin`，仅主空间管理员账号显示「时间线」入口，普通用户工作区隐藏。

## 验证证据

- **推送前静态检查**：`pnpm lint`、`pnpm typecheck`、`pnpm i18n:check` 全部通过（0 errors / 0 warnings）。
- **数据库迁移检查**：`b56e9294..60e13a65` 无新增 SQLite schema 迁移。
- **Mac Air 隔离候选实例验证（`verify-candidate.mjs`）**：
  - 临时合成目录启动主/子空间双实例，未触碰生产数据。
  - `/health` 返回 200，未认证 `/api/state`、`/api/cli-agents` 返回 401。
  - 主空间返回 `workspaceAdmin: true`，子空间返回 `workspaceAdmin: false`。
  - HTML 与全部引用资源字节完全一致；`/api/cli-agents/stream` 未登录 401、跨站 Origin 403、携带有效 Token 升级 101。
- **Detached 零活跃任务切换（`deploy.py`）**：
  - 备份 `config/` 与 `data/` 后逐文件 SHA-256 校验一致。
  - 切换 `run-core.py` 并重启 `gui/<uid>/cn.nexorai.nexbot-core`，8 个工作区业务表哈希前后完全一致。
  - 本地 `127.0.0.1:8799` 与公网 `https://bot.nexorai.com.cn` 全部 17 个静态资源逐字节一致。
- **本机独立公网验收（`verify-public.mjs`）**：
  - `{"passed":true,"origin":"https://bot.nexorai.com.cn","health":200,"state401":true,"cliAgents401":true,"referenced":3,"assetsCompared":17,"stream401ThroughRelay":true}`。

## 验证边界与未验证项

- 本次仅发布 Core + Web UI，未打包和发布四端桌面/移动客户端，README 与官网客户端下载版本保持 0.9.88 不变。
- GitHub Actions CI run `48776109222` 中 `typecheck + lint` 与 `Kotlin tests + Android fixtures` 已通过，`core tests` 中 2,930 / 2,931 项通过（唯一失败项为无关旧用例 `server/personal-os/secrets-p1.test.ts:407` 的固定日期过期约束）。

---

## 补充部署：Codex 经典 ChatGPT 图标与 Harness 专属运行动效（2026-12-12）

- 生产提交：`main` @ `ba4925b0bfbc908a8664ab89aa993f52cddf0d69`
- Mac Air 线上发布目录：`~/nexbot/releases/main-ba4925b0-20261212`（由 `main-60e13a65-20261211` 切换）
- 切换前备份：`~/nexbot/backups/main-ba4925b0-20261212-pre-2`
- 变更内容：
  1. 将 Codex 图标替换为经典 ChatGPT / OpenAI 六瓣交织花结（白底 `#FFFFFF` + `#E4E4E7` 细边 + `#111111` 矢量图，Web 与 Apple 原生同步）。
  2. 优化 Agent 输出/执行中动效：去掉白色聊天气泡，改为无框流体呼吸三点与活动行微光扫过；并为 Claude（星芒旋转绽放）、Codex（六瓣花结匀速旋转）、Antigravity（反重力失重悬浮）、ZCode（极客终端脉冲）分别定制四端专属运行动效。
- 验证结果：
  - 静态检查：`pnpm lint`、`pnpm typecheck`、`pnpm i18n:check` 全部通过。
  - Mac Air 隔离候选校验（`verify-candidate.mjs`）通过（`/health` 200、`/api/state` & `/api/cli-agents` 401、跨站 WS 403、鉴权 WS 101）。
  - Detached 切换（`deploy.py`）通过（8 个工作区业务表哈希一致，本地与公网 17 个资源逐字节一致；首次尝试因启动瞬间后台记忆索引刷新 `memory_documents` 触发自动回滚，重试切换一次通过）。
  - 本机独立公网验收（`verify-public.mjs`）：`{"passed":true,"origin":"https://bot.nexorai.com.cn","health":200,"state401":true,"cliAgents401":true,"referenced":3,"assetsCompared":17,"stream401ThroughRelay":true}`。
- 边界说明：本次仍仅部署 Core + Web 端供预览，四端客户端安装包与 README / 官网客户端版本保持 0.9.88 未动。

---

## 最终定稿部署：四套定制思考动效全量上线（2026-12-12）

- 生产提交：`main` @ `40436b617d7d2fceccc41601d26d2476a386c3e4`
- Mac Air 线上发布目录：`~/nexbot/releases/main-40436b61-20261212`（由 `main-ba4925b0-20261212` 切换）
- 切换前备份：`~/nexbot/backups/main-40436b61-20261212-pre`
- 定稿内容（四端代码已同步合入 `main`）：
  1. **Claude Code（方案 C）**：Anthropic 官方原版手绘 12 射线星芒 + 双层暖陶余烬呼吸 + `±3°` 极轻摇曳（完全去除风车旋转）。
  2. **Codex（方案 B）**：经典 ChatGPT 六瓣交织花结 + 60° 阻尼精密光圈步进。
  3. **Antigravity CLI（方案 A）**：Google 四色 Gemini 四芒星钻 + 90° 阻尼精密步进（静态侧栏/消息头继续保留原 Antigravity 图标）。
  4. **ZCode & NexAgent 默认（方案 A）**：NexAgent 官方绿色小精灵专注眨眼 + 微幅左右扫视思考 + 柔和绿光呼吸。
- 验证结果：
  - 推送前静态检查（`pnpm lint` / `pnpm typecheck` / `pnpm i18n:check`）全部通过。
  - Mac Air 候选隔离校验（`stage.sh` 四套关键帧 CSS 存在性核验 + `verify-candidate.mjs`）通过。
  - Detached 切换（`deploy.py`）一次通过：8 个工作区业务表哈希一致，本地与公网 17 个资源逐字节匹配。
  - 本机独立公网验收（`verify-public.mjs`）：`{"passed":true,"origin":"https://bot.nexorai.com.cn","health":200,"state401":true,"cliAgents401":true,"referenced":3,"assetsCompared":17,"stream401ThroughRelay":true}`。
- 边界说明：本次先发布 Core + Web 端，四端客户端安装包与 README / 官网版本保持 0.9.88，待用户确认后再统一四端发版。
