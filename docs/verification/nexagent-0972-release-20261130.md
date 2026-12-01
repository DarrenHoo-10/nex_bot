# 0.9.72 四端发布与项目管理/飞书/额度/翻译打标/编辑重发优化 — 2026-11-30

四端预览版 `nexbot-v0.9.72-preview.1`（Windows `0.9.72`、Android `0.2.70 (270)`、
Mac / iPhone `0.2.65 (67)`），构建自已推送到 `main` 的提交
`188150c0c2f991e5a26335d4c8c3cece3004648d`（TokenDance Collector 锁定自
`TokenDance` 仓库 `main` 提交 `ca90d75aabb733db38533b5920c4336255385e00`）。

功能提交 `947fde17`（与版本提交 `188150c0`）主要内容：

- **NexAgent 项目管理弹窗优化（Core + Web + Apple）**：修复弹窗遮挡与高度裁剪，
  规范化路径去除同目录重复项目，Web 端改用 Pointer Events 拖拽排序，支持批量隐藏/恢复。
- **飞书群聊 `@` 回复修复**：修复群聊中纯 `@机器人` 以及引用他人消息后纯 `@机器人`
  被误跳过的问题。
- **TokenDance 额度采集修复与 NexBot 优先权**：修复 `publicKey` 十六进制编码、
  `/v2/telemetry/quotas` 报文结构与服务端 `installationId` 持久化；macOS Keychain ACL
  异常降级至本地种子文件；明确 NexBot 采集优先权高于 TokenDance Desktop，修复额度看板无数据问题。
- **翻译判定与持久化（数据库迁移 `v65` + 全端）**：新增 `cli_agent_translation_verdicts`
  表持久化每条消息的翻译判定结果；新增规则兜底——去除代码块和文件名后，中文占比低于 50%
  才露出翻译按钮，纯中文内容不再误出翻译选项，并在 `/api/cli-agents/items` 与
  `/api/cli-agents/translate` 透传缓存。
- **编辑并重发优化（Web / Windows / Android / Mac / iPhone）**：可编辑时间窗调整为 20 秒，
  允许模型输出期间点击编辑；点击后立即中断当前模型输出，并在输入框回显原消息文本及图片/视频/文件附件。

## 发布过程与证据

1. **源码与 CI**：
   - TokenDance 修复提交 `ca90d75a` 推送至 `TokenDance` `origin/main`（Rust 测试 `uploader` 12/12、
     `ownership` 3/3、`quotas` 3/3 与 `tokendance-desktop` check 全通过，并在本机 Windows 实测
     注册与额度上报返回 HTTP 200 及真实 Codex 配额数据）。
   - `nex_bot` 提交 `947fde17` 与版本提交 `188150c0` 通过 pre-push 静态检查（`pnpm lint`、
     `pnpm typecheck`、`pnpm i18n:check` 10 语言全部通过）后推送至 `origin/main`。
   - GitHub Actions CI 运行 `46416642440`（`188150c0`）全绿：`typecheck + lint`（1m26s）、
     `Kotlin tests + Android fixtures`（3m23s）、`core tests`（12m32s）全部通过。
2. **Core 与 Web UI 部署（Mac Air）**：
   - 从 `188150c0` 构建 overlay（含 `SOURCE_COMMIT`），暂存至
     `~/nexbot/releases/main-188150c0-20261130`。
   - `verify-candidate.mjs` 在隔离候选实例中通过全部校验：16 个 UI 资产逐字节一致，6 个生产工作区
     SQLite `.backup` 副本完成 `v64 → v65` 迁移演练（`cli_agent_translation_verdicts` 建表、
     `integrity: ok`、`fkErrors: 0`、`hashesMatched: true`）。
   - detached `deploy-core.py` 完成切换（exit `0`），备份 `data` 与 `config` 至
     `~/nexbot/backups/main-188150c0-20261130-pre`，`run-core.py` 指向 `main-188150c0-20261130`。
   - 公网核验：`https://bot.nexorai.com.cn/health` 返回 200，`/api/state` 返回 401，
     `index.html` 与引用的 `/assets/index-MWf28B0c.js`、`/assets/index-U5JUeRK8.css`、
     `/assets/nexbot-mark-D8y9ytix.svg` 与本地构建逐字节一致。
3. **四端产物构建与核验（提交 `188150c0`）**：
   - **Windows `0.9.72`**：内置 `ca90d75a` 编译的 `tokendance-collector.exe`，
     `NexBot-0.9.72-x64-Client-Setup.exe`（`153,951,728` 字节，SHA-256
     `ec568f3a22658cd8c086ff643c535b314c50ee6633a8198e0dcb1fb54cb26d93`）。
     `node scripts/smoke-shell-login.mjs --exe="release\personal-client\win-unpacked\NexBot Client.exe"`
     全部 20 项检查通过。
   - **Android `0.2.70 (270)`**：JDK 17 + Android SDK 36 构建 `nexbot-0.2.70-debug.apk`
     （`44,297,717` 字节，SHA-256 `e64486a4409804589a2a1f8edacd4d5625ec524bf345a177942f6945df259289`）。
     `aapt2` 核对 `versionCode='270' versionName='0.2.70'`，`apksigner` 证书 SHA-256
     `af012179efbcda655934c0a2400ad76a8ac32ac81598b4f4f3bd633b9073cb4b` 与本机 debug keystore 一致。
   - **Mac / iPhone `0.2.65 (67)`**：在 Mac Air 干净克隆 `188150c0`，使用独立临时模拟器
     （用后即删）执行 `apps/apple/scripts/release-preview.sh`：
     - `NexBot-0.2.65-mac-arm64.dmg`（`146,042,925` 字节，SHA-256
       `b4460fcec857a56399c37408ea9186deb4c55abc3ca77e6c5980a1c9f72df86e`），`PlistBuddy` 核对
       `0.2.65 (67)`，`codesign --verify --deep --strict` 通过，内置 `tokendance-collector`
       （`ca90d75a`，`14,368,320` 字节）存在。
     - `NexBot-0.2.65-ios-unsigned.ipa`（`41,923,575` 字节，SHA-256
       `e52f99011b0ea042ef24e0972fdb692cadb71e9c92020e15406bb986edb07b9a`），`PlistBuddy` 核对
       `0.2.65 (67)`。
4. **GitHub Pre-release 与 OSS 镜像**：
   - 发布 `nexbot-v0.9.72-preview.1`（pre-release，target `188150c0`），上传四端安装包、
     `SHA256SUMS.txt` 与 `SOURCE_COMMIT.txt`；GitHub API 返回的 6 个资产大小与 SHA-256 摘要
     逐一与本地一致。
   - 先备份旧清单至 `~/nexbot/backups/main-188150c0-20261130-pre/client-manifest.json`，
     经 `--dry-run` 后执行 `--apply` 上传四端安装包并回读校验 SHA-256、更新在线 `manifest.json`。
5. **更新通道与线上主页核验**：
   - `/api/client/downloads` 返回四端最新版（Windows `0.9.72` / Android `0.2.70` / Mac `0.2.65` / iOS `0.2.65`），
     公网主页 `https://bot.nexorai.com.cn` 加载的 `/assets/index-MWf28B0c.js` 动态消费该接口。
   - `/api/client/update` 对旧版本（Windows `0.9.71&format=nsis`、Android `0.2.69`、Mac `0.2.64`、
     iOS `0.2.64`）均正确下发对应新版，对当前版本均返回 `available: false`；从下发 URL 逐一下载四端安装包，
     字节数与 SHA-256 均与清单完全一致。
6. **README 与本机 Windows 升级**：
   - `README.md` 下载表与正文版本同步更新至 `0.9.72 / 0.2.70 / 0.2.65` 并链接 `nexbot-v0.9.72-preview.1`。
   - 本机 Windows 客户端通过 `NexBot-0.9.72-x64-Client-Setup.exe /S --updated` 升级覆盖 `D:\harness\nexbot` 并重启。

## 限制

- iPhone 真机安装未实测（无真机）；IPA 保持未签名，需通过 AltStore / Sideloadly 签名安装。
- Mac 应用使用临时签名、尚未经过苹果公证，Gatekeeper 首启拦截路径未在线上复核。
- Windows 安装包尚无发布者数字签名。
