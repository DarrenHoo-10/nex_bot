# 官网 NexBot 磨砂深蓝底与产品切换防跳动 · Core / Web 部署（2026-12-13）

[线上首页](https://bot.nexorai.com.cn/#features) 的「功能」区，NexBot 底色由 `#204dda` 改为 `#0f1a4f` 叠加 soft-light 细颗粒。原蓝色与毛绒公仔中间色 `#194cdc` 几乎相同，公仔融进背景；新底色比公仔暗部 `#0639c2` 低约 0.1 OKLCH 明度，叠加颗粒后的平均色接近 `#14215e`。NexAgent 保持纯色 `#07644d`。两种模式的说明文字叠放在同一网格单元，未选中的以 `visibility: hidden` 和 `aria-hidden` 占位。窄屏下 NexBot 文案多折一行时，切换按钮和标题不再上下跳动（约 1180 像素宽时为 13 像素）。只部署网站，未重发客户端或变更更新清单。

## 来源与构建

- `a0d1e81a` 变基到 `d08720ad` 后快进推送到 `main`，预推送 lint、类型检查和 10 个语言目录校验通过。从已推送的 `a0d1e81ad185766c3bdc623e69e9c1c3b4bb87dc` 在干净工作树执行 `pnpm install --frozen-lockfile` 与 `node scripts/build-personal.mjs --core`，仍有既有的分块体积警告。`package.json` 与锁文件和线上相同。覆盖包 SHA-256 为 `6b39e5d7ad0096765a38f0a6d8f679f26bac8f5bdf037e326f0807e040e5720f`，本地与 Mac Air 一致。
- 相对线上 `084aad80`，本次同时上线 `main` 已有的 `d08720ad`（下载区按设备推荐与扫码）、`03f2d354`、`f9d3d2ae` 以及 `74dd4ee0` 与 `583d53f7`。后者带来迁移 91，为 `cli_agent_translation_verdicts` 增加 `policy_version`、`confidence`、`retry_at` 和 `selected_parts` 四列。
- 源码 CI：本次提交的[运行](https://github.com/DarrenHoo-10/nex_bot/actions/runs/48994914530)在部署时仍在排队，发布未等待 CI。上游 `03f2d354` 的[运行](https://github.com/DarrenHoo-10/nex_bot/actions/runs/48990805553)在 core tests 有两项失败，均不涉及本次文件：「image-only first message」报 `TypeError`，另一项是飞书孤立连接器用例。

## 候选与迁移演练

- 临时 Core 只用合成数据：迁移到 91，主、子工作区权限正确。WebSocket 未登录 401、跨源 403、正常升级 101。33 个资源逐字节匹配，其中首页 WebP 14 个、演示 SVG 2 个。产物 CSS 含磨砂蓝底、NexAgent 的 `background-image:none` 和 `.home-description-sizer{visibility:hidden}`。
- 8 个工作区 SQLite `.backup` 演练：新版启动后为 90 → 91，旧版 `084aad80` 能回开迁移后的副本。完整性检查通过，外键错误为 0，无新增表，连接设置不变。工作区 1 的 115 条翻译判定在原有列上不变，新列均为默认值。消息、记忆、投递队列等稳定表无变化；变化的只有 `schema_migrations` 新增的一行，以及启动时常规写入的 `user_sessions`、`sync_events`、`sqlite_sequence` 和 `cli_agent_spans`。

## 切换

- **第一次（00:06:47–00:07:07）回滚**：脱离 SSH 的进程在无活动任务时停服，逐文件校验私有备份 `~/nexbot/backups/main-a0d1e81a-20261213-pre` 后切至新版并就绪。主工作区 `cli_agent_workbench` 业务哈希与备份不一致，按设计自动回滚到 `084aad80`，公网复核通过。只读核对：3 条已归档工作台记录在启动约 12 秒后各更新两次（`version` +2），断言恰好落在两次更新之间。第二次更新后审计列与备份完全一致，上次 `084aad80` 切换时同样这 3 条也被更新过。未用备份回写线上数据。回滚后 `084aad80` 在 v91 数据上运行约 3 分钟，即演练验证过的旧版回开组合。
- **第二次（00:10:11–00:10:31）成功**：重新在 91 → 91 演练 8 个工作区，旧版回开通过。切换脚本改为业务哈希不一致时每 5 秒重算、最多 7 次，持续不一致仍回滚。私有备份为 `main-a0d1e81a-20261213-pre-r2`。第 1 次比对出现同一张表的瞬时差异，第 2 次一致。配置及 8 个工作区各 12 组业务哈希（含投递队列）与备份一致，记忆插件地址不变，退出码 0。

## 公网与界面核对

- Mac 本机和公网首页 HTML 与全部 33 个资源逐字节符合构建，`/health` 为 200，14 个受保护接口未登录为 401。Windows 外部复核相同，HTML SHA-256 为 `09bed877dc8b796e7af66335d6e885cdbb2f66eba65fe27ca082e0d04e6ead77`。
- 在本地开发预览（无 Core）中检查 2270、1180、900、375 像素宽度：两种模式的切换按钮和标题位置完全一致，修复前 1180 像素时为 97 和 110。NexBot 底色计算值为 `rgb(15, 26, 79)` 且带颗粒层，NexAgent 为纯绿。生产 CSP 允许 `img-src data:`，内联 SVG 颗粒可加载。
- 未验证：本次未在浏览器中打开公网页面（以逐字节比对代替）、未做手机真机测试、未单独验收同批上线的下载区改版。已知：从 NexAgent 切回时颗粒立即出现，底色有 0.45 秒渐变。
