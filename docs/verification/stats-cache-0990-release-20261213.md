# 今日用量统计、异步缓存与知识库 · 0.9.90 四端发布（2026-12-13）

Core、Web 和四端客户端采用同一个已推送的 `main` 提交 `c660e7cbf059995755ceda40a482addea49189bb`，不含随后合入的 Windows 悬浮窗。[发布说明和安装包](https://github.com/DarrenHoo-10/nex_bot/releases/tag/nexbot-v0.9.90-preview.1) · [官网下载](https://bot.nexorai.com.cn/#platforms)

## 统计与回归检查

- 统计入口默认今日总览；从活动热力图进入保留所选日期。正常数据在内存中保留，按需在前台异步刷新（总览、模型与 Skill 5 分钟，配额 1 分钟）。工作区切换、鉴权失效及上海时间跨日单独处理。
- 旧主线 CI 的 XLSX 预览和图片上传断言失败已在本地复现并修复。Vitest 原先未匹配 `.test.tsx`，补入该范围并修正录音长按用例中计时器覆盖 `performance.now` 模拟的问题。11 个文件 164 条专项用例通过，包括 8 条统计页缓存与交互用例、5 条图表处理用例、10 条 TokenDance 客户端用例。
- 本地 Chromium 使用合成统计数据和发布版 CSS 检查 320、390、1120 像素宽度下的今日总览、指标卡、趋势图和时间轴。未读取真实用户的用量或对生产会话做测试性修改。
- 推送前 lint、类型检查、10 种语言的 3,686 个英文源词条校验通过。

- 发布提交全量 Vitest 首轮 3,110 通过、3 失败、9 跳过。两条上下文用例继承了启动终端的 `CLAUDE_CODE_MAX_CONTEXT_TOKENS`，一条 HTTP 回退用例继承了 `NEX_PIPE`。移除父进程覆盖后原提交的三条失败用例均通过，并非全套重新跑绿。本记录同时更新测试启动隔离，注入模拟外部会话参数后复测 6 个相关文件，91 通过、1 跳过。该调整仅作用于测试。
- [发布提交 CI](https://github.com/DarrenHoo-10/nex_bot/actions/runs/49013778482) 首次排队被后续推送取消，已重启。记录时静态检查通过，其他作业执行中。[后续主线 CI](https://github.com/DarrenHoo-10/nex_bot/actions/runs/49013989327) 的核心测试和门禁通过，非门禁的 Android 作业因 Maven 限流失败，离线补测见下文。

## Core 和 Web

- 在 Mac Air 上对 8 个工作区逐一做 SQLite `.backup`，仅在隔离副本上启动候选和旧版。全部从 91 迁移到 94，完整性检查通过、外键错误为 0，旧版均可重新启动。迁移演练核对了内置头像和飞书资料标记、4 张知识库表、22 个失效触发器、设备行哈希、原有索引和触发器，以及新增的 Android 会话唯一索引。
- 独立临时 Core 使用合成会话，验证管理员和非管理员状态、匿名访问、WebSocket 401/403/101 及静态资源。正式切换由独立进程执行，持有发布锁，停止服务前后均检查空闲状态。沿用上版对 1 条已停止会话、无关联操作且后续已有 25 条送达记录的历史遗留占用记录的精确识别，未修改该记录。
- 数据、配置和启动脚本已私密备份并逐字节核对。切换至 `main-c660e7cb-20261213` 后，8 个工作区均达到 schema 94，快速检查和外键检查通过。12 组业务数据哈希与备份一致，另核对了记忆插件地址。与备份逐项对比，20 个原内置或缺省头像已迁移，另 1 个非迁移头像保持不变。未触发自动回退。
- Mac 和 Windows 两侧核对公网 HTML 与全部 42 个静态资源，与构建产物逐字节一致。首页 SHA-256 为 `24cd9496c3dac039f47b9072c915e10db1d9c4c35cbace8a0984b7c024c9b893`，`/health` 返回 200，14 个匿名受保护接口返回 401。

## 安装包

- Windows：从 NSIS 解出的 731 个文件与 `win-unpacked` 一致，包括 58 个内置 UI 文件。实际客户端版本 `0.9.90.0`，隔离登录和账号工作区检查 24 项通过。核对 herdr-core、ConPTY、OpenConsole、采集器和 Canvas 二进制。Setup 无发布者签名。
- Android：JDK 17、SDK 36，`aapt2` 核对 `com.nexorai.nexbot.debug` 版本 0.2.89（289）。53 个内置 UI 文件一致。`apksigner` 核对与已发布 0.2.88 证书指纹相同（`af012179…cb4b`）。包体缩小主要来自头像由 PNG 换为 WebP。后续主线的 Android CI 下载 Robolectric 时收到 Maven Central HTTP 429；在本次发布提交上使用本地缓存离线执行 `:core:test` 和 `:app:testDebugUnitTest`，71 + 33 条用例全部通过，另用隔离 Core 验证 7 份协议样例一致。
- Apple：在 Mac Air 上全新克隆，校验来源，安装锁定依赖并生成图标。在专用模拟器上完成预览构建（Mac、iOS 模拟器与设备），修复了 `QLPreviewControllerDelegate` 的隔离声明。Xcode 27.2 导出 Apple Distribution 归档；核验 Mac 应用与 DMG 的 Developer ID、公证、stapler、Gatekeeper、6 个内嵌可执行文件及执行器；核对两份 IPA 的归档渠道、版本、资源与隐私清单。已删除专用模拟器和两轮临时克隆。

| 平台 | 版本 | 文件 | 字节 | SHA-256 |
|---|---|---|---:|---|
| iPhone 分发 | 0.2.83（86） | `NexBot-0.2.83-ios-signed.ipa` | 26,482,924 | `487a90b401e4ffee2587997b39413482b3583d3d1ebbf5774c6a9e3ff715fe35` |
| iPhone 侧载 | 0.2.83（86） | `NexBot-0.2.83-ios-unsigned.ipa` | 17,665,571 | `92feb0941c7209a1f0a7da7c7f76312c78281048ddbc1c0435662258f90f25d7` |
| Mac arm64 | 0.2.83（86） | `NexBot-0.2.83-mac-arm64.dmg` | 102,126,445 | `f23db76b4dc6ef55ed0cbe4b0168eeca6d0b70c73929719425829ed0c3164f07` |
| Windows x64 | 0.9.90 | `NexBot-0.9.90-x64-Client-Setup.exe` | 128,509,101 | `38923045c360f61aee0ccaa9a9e1e59e56180af3162dd20dd315c13ea3d393a9` |
| Android | 0.2.89（289） | `nexbot-0.2.89-debug.apk` | 17,601,675 | `a92855afea02f93e00c788230bc55204f904ab0e20a87aafc82c13ce323e0aca` |

## 发布和下载验证

- GitHub 预发布 `nexbot-v0.9.90-preview.1` 的远端标签指向构建提交。草稿与发布后各核对一次，5 个包、`SHA256SUMS.txt` 和 `SOURCE_COMMIT.txt` 共 7 项的实际大小和 SHA-256 与本地一致。README 的 5 个下载链接及发布说明链接与 GitHub 一致。
- 私密备份 0.9.89 更新清单，先干跑并核对版本、来源、大小和摘要，再上传四个更新包（共 265,902,792 字节），逐个回读验证。线上清单与干跑一致，保留 Windows 便携版 0.9.51 条目。正式签名 IPA 供 Apple 分发，不用作侧载更新。
- 公网 `/api/client/update`：Windows Setup 0.9.89（`format=nsis`）、Android 0.2.88、Mac 和 iPhone 0.2.82 都能获取对应新版本；当前版本均不再提示更新。按接口返回的地址实际下载四个文件，字节数与 SHA-256 全部匹配。
- 独立 Chrome 核对实际首页四端版本、下载地址、安装说明、Mac 公证标记、iPhone 的中国大陆区 TestFlight 和其他地区 App Store 入口，以及指向本次预发布的链接。切换清单前、后分别验证过旧版、新版。
- iOS 0.2.83（86）的 Apple Distribution 归档已通过 `altool` 上传，App Store Connect 返回 `VALID`。已分配到现有内部及外部测试组，内测状态 `IN_BETA_TESTING`，提交外部审核后状态 `WAITING_FOR_BETA_REVIEW`。外部用户实际可安装的版本取决于 Apple 审核。

## 验证边界

未在实体 Android 手机、实体 iPhone 或独立 Windows 虚拟机上覆盖安装；未执行 Apple 渲染测试、真实账号跨端统计对账或 App Store 正式版发布。
