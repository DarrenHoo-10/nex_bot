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
- GitHub Actions CI run `48776109222` 中 `typecheck + lint` 与 `Kotlin tests + Android fixtures` 已通过，`core tests` 结果需待其结束后核对。
