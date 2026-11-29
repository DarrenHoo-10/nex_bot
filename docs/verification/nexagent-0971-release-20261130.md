# 0.9.71 四端发布与会话目录项目管理 — 2026-11-30

四端预览版 `nexbot-v0.9.71-preview.1`（Windows `0.9.71`、Android `0.2.69 (269)`、
Mac / iPhone `0.2.64 (66)`），构建自已推送到 `main` 的提交
`ecd5e33728134c4b8ab5021ee4addfeae232176d`。功能提交区间
`7cdd0dbc..ecd5e337`（含 `5876baf9` 的基线）主要内容：

- NexAgent 会话目录项目管理（Web + Apple 全端）：设备行 ☰ 打开「管理项目」
  弹窗（拖拽排序、勾选批量隐藏/显示、隐藏项目仍列出可恢复）；项目行右侧
  会话数字换 ⋮ 操作菜单含「隐藏项目」。隐藏走既有 `hideSession` 通道
  （乐观更新、失败回滚），项目→会话映射按设备存 `localStorage`
  （`nexagent.hiddenProjects`），因此「已归档」等设备级视图仍可见可恢复。
- 新建会话页：NexAgent 品牌移到热力图上方；热力图删除「详细统计」入口
  （`onOpenStats` 传参链整体移除）；「连续 N 天」并入标题行；`formatCompact`
  的 K / M 取整（B 保留小数）。Apple 端 `AgentNewSession` / `AgentStatsView`
  等价同步。
- 用户消息图片移出紫色气泡：`MessageImages` 成为气泡兄弟节点，顺序不变
  （消息顶部、文字之前），气泡只包文字；媒体行与气泡同侧右对齐。Apple
  `AgentImageMessage` 等价同步（媒体行 `OutlineFlow` trailing、移出
  `Bubble.user` 渐变）。
- 上下文弹窗「当前模型」经 `useModelCatalog` + `cliModelDisplayLabel` 显示
  与模型芯片一致的可读名。
- 测试修复：`ChatScreenTest` 断言跟上 369b80b8 的文案与默认审批模式；
  `session-tree` 测试跟上项目行 ⋮ 按钮。

## 发布过程与证据

1. **源码**：全部经 Mac 侧 bundle 推送到 `main`（Windows 本机到 GitHub 直连
   与代理均不通，Mac 直连正常）；推送前后用 `ls-remote` 复核远端未移动，
   每次推送前 `git merge-base --is-ancestor` 校验 fast-forward。
2. **静态检查**（提交与推送阶段）：oxlint、`tsc -b` + server tsconfig、
   locale 校验全绿；相关 vitest 套件（CliAgentsWorkspace、session-model、
   Composer、transcript、session-tree）本地通过。
3. **Apple 编译验证**：在 Mac 的临时副本上跑 `xcodebuild -scheme NexBotMac
   -configuration Release`，先后抓出并修复 `CliDeviceView`（应为 `CliDevice`）
   与 iOS 专属 toolbar API 在 macOS 不可用两处错误，最终 BUILD SUCCEEDED。
   注意：对含二进制资产的目录做 CRLF→LF 会损坏 PNG，Assets.xcassets 需原样
   复制。
4. **产物构建**（版本提交 `ecd5e337`）：
   - Windows `pnpm package:client:win` → `NexBot-0.9.71-x64-Client-Setup.exe`
     （153,939,308 字节，signtool 签名 + blockmap）。`smoke-shell-login`
     对 unpacked exe 通过 20 项检查（NSIS onefile 首启先解压，直接跑安装器
     会让 smoke 的 readyFile 120 秒超时；smoke 脚本失败路径自身抛 TypeError
     的 bug 已修复提交）。
   - Android `:app:assembleDebug` → `nexbot-0.2.69-debug.apk`
     （44,292,525 字节）；aapt 核对 `versionCode=269 versionName=0.2.69`，
     apksigner 证书 SHA-256 与本机 debug keystore 一致（可覆盖升级）。
   - Mac/iOS：Mac 上 fresh clone `ecd5e337`，`corepack pnpm install
     --frozen-lockfile` + `build-nexbot-icons.mjs`，专用模拟器
     （`xcrun simctl create`，用后即删）传 `SIM_ID` 跑
     `release-preview.sh` → DMG（144,606,062 字节）与未签名 IPA
     （41,875,784 字节）。PlistBuddy 核对两包均为 `0.2.64 (66)`；Mac app
     `codesign --verify --deep --strict` 通过、内置 executor 存在。
5. **Core 部署**（Mac Air）：构建 tgz 含 SOURCE_COMMIT=`ecd5e337`；
   `verify-candidate.mjs` 隔离候选通过（16 个 UI 资产逐字节、6 个生产库
   `.backup` 副本迁移演练：schema 64→64 无新迁移、integrity ok、外键 0 错、
   业务表哈希不变）后，detached `deploy-core.py` 等待无活动任务切换
   launchd，备份 `config`/`data` 并核对哈希，失败自动回滚。结果 exit 0：
   本地与公网资产各 16 个核验通过、6 工作区业务哈希不变。
   `run-core.py` 指向 `main-ecd5e337-20261130`；公网 `/health` 200、
   `/api/state` 401、本地与公网 HTML diff 为空、`nexbot-web-version=0.9.71`。
6. **GitHub release**：`nexbot-v0.9.71-preview.1`（pre-release，target
   `ecd5e337`，中文标题与说明），四端安装包 + `SHA256SUMS.txt` +
   `SOURCE_COMMIT.txt`。GitHub 记录的各资产 size 与 SHA-256 逐一与本地
   一致。
7. **OSS 镜像与更新清单**：`mirror-oss.py --dry-run` 通过后 `--apply`；
   四个对象上传后逐个回读校验 SHA-256；manifest 重写，旧清单备份于
   `backups/main-ecd5e337-20261130-pre/client-manifest.json`。
8. **更新通道核验**：`/api/client/update` —— Windows `0.9.70&format=nsis`
   → 0.9.71 offered、`0.9.71` → 无更新；Android `0.2.68` → 0.2.69、
   Mac/iOS `0.2.63` → 0.2.64 offered。四端安装包从 offered URL 下载后
   SHA-256 与清单逐一一致（APK 走 Core `/api/client/installer/android/…`，
   其余走 OSS 签名 URL；本机网络对 OSS 签名 URL 偶发 403，Mac 侧下载
   全部成功）。
9. **README 与主页**：README 下载表与正文版本更新至 0.9.71 四端并链接新
   release；线上主页下载卡消费共享 `/api/client/downloads`，返回
   windows 0.9.71 / android 0.2.69 / mac 0.2.64 / ios 0.2.64，bundle 引用
   该接口（版本运行时读取，无需改官网代码）。

## 限制

- iPhone 真机安装未验证（无设备）；IPA 保持未签名（历次预览一致）。
- Mac 未公证，Gatekeeper 首启拦截路径未在线上复核。
- release 提交 `ecd5e337` 的 CI「Kotlin tests」一次失败为 runner 下载
  Maven 依赖的 IO 抖动（三个测试类同报 `HttpURLConnection` IOException、
  `classMethod` 初始化失败），与代码无关；功能提交上的两处测试失败为
  过期断言，已修复并本地验证。
- CI 在 `ecd5e337` 与后续提交上的完整绿灯未等待即进入发版（凌晨时间窗），
  core tests 于 `a6885196` 修复后的运行结果应在发版后复核。
