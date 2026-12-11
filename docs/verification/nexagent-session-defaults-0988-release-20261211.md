# NexAgent 续接与新建会话默认项 · 0.9.88 四端发布记录

版本源自已推送到 `main` 的 `b56e929482f7223770b9f799e7575416d43849e0`。会话再次休眠后可自动续接，返回前台时减少重复同步，轻点输入框直接输入。Codex 发送后直接显示输出动画，Antigravity 新会话默认完全访问，目录默认使用项目根目录。[预发布](https://github.com/DarrenHoo-10/nex_bot/releases/tag/nexbot-v0.9.88-preview.1) · [官网下载](https://bot.nexorai.com.cn/#platforms)

| 平台 | 版本 | 安装包 | 字节数 | SHA-256 |
| --- | --- | --- | ---: | --- |
| Windows x64 | 0.9.88 | `NexBot-0.9.88-x64-Client-Setup.exe` | 154,177,710 | `3b057f5b…bc7a` |
| Android | 0.2.87（287） | `nexbot-0.2.87-debug.apk` | 44,452,519 | `a6e8f8d1…0f3d` |
| Mac | 0.2.81（84） | `NexBot-0.2.81-mac-arm64.dmg` | 129,322,882 | `c8f33a0f…91f8` |
| iPhone | 0.2.81（84） | `NexBot-0.2.81-ios-unsigned.ipa` | 44,211,823 | `5c0f87da…dcfa` |
| iPhone 分发归档 | 0.2.81（84） | `NexBot-0.2.81-ios-signed.ipa` | 52,646,439 | `2bd4aecc…acb9` |

## 源码与安装包

- 推送前 Lint、TypeScript 类型检查和多语言校验通过。发布提交的 6 组隔离回归全部通过，共 239 项。同步更新了旧 CI 中对滚动事件、消息时间、事件增量及 `seq` 的 6 条过期测试断言。
- GitHub CI 的静态检查通过。Android 作业首次运行时无法从依赖仓库解析 Kotlin Gradle 插件，Mac Air 上的同提交 Android 构建、测试和夹具校验通过。[发布提交 CI](https://github.com/DarrenHoo-10/nex_bot/actions/runs/48722840311)
- Windows 验收从最终 Setup 内提取的客户端。内嵌版本为 `0.9.88.0`，隔离登录和账号工作区共 24 项通过。Setup 没有发布者签名。
- Android 在 JDK 17 和 SDK 36 上编译，核对包名 `com.nexorai.nexbot.debug`、版本、对齐以及与 0.2.86 一致的签名证书。Android 测试夹具校验通过，`:core:test` 与 `:app:testDebugUnitTest` 共 105 项通过。
- Apple 在 Mac Air 的临时克隆构建，专用模拟器已删除。NexClientKit 会话测试 44 项通过。最终 Mac DMG 与应用通过 Developer ID 签名、Apple 公证和 stapler 校验。iOS 正式 IPA 通过 Apple Distribution 签名校验，已上传 App Store Connect 并加入公开 TestFlight 组。

## 生产 Core 与 Web

- `main-b56e9294-20261211` 通过 6 项隔离测试和 8 个数据库备份副本启动演练。数据库 schema 为 88，无新迁移。旧版可重新打开演练副本。
- 首次切换的就绪检查未通过，自动回滚并验证旧版公网服务。第二次切换以 launchd 的进程和实际提供的首页核对就绪，在工作区无活跃任务时完成。配置备份校验通过，8 个工作区各 12 组业务数据的哈希一致。
- 公网首页和 17 个静态资源与发布产物逐字节一致，`/health` 返回 200，14 个受保护接口匿名访问返回 401。

## 发布与线上更新

- GitHub 预发布于北京时间 14:06 发布，标签指向构建提交。7 个上传资产的字节数与 SHA-256 均和本地一致。[资产与校验文件](https://github.com/DarrenHoo-10/nex_bot/releases/tag/nexbot-v0.9.88-preview.1)
- OSS 原清单已私密备份。干跑与实际写入的四端条目一致，保留了旧版 Windows 便携更新条目。
- 公网更新接口对四端上一版本返回新安装包，对当前版本不再提示更新。实际从公网下载四个安装包，其字节数与 SHA-256 均匹配更新清单。
- 在无头浏览器核对官网四端版本、下载链接与说明，包含 Mac 已公证提示、iPhone 商店与 TestFlight 入口以及本版发布链接。README 的下载表与侧载链接已同步。[官网下载](https://bot.nexorai.com.cn/#platforms)

## 验证范围

- 未在实体 Android、iPhone 或独立 Windows 虚拟机上手动覆盖安装。iPhone 的 TestFlight 外部测试版本仍待 Apple 审核。
