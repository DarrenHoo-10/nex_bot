# 配额采集器与 Apple 原生界面 · 0.9.76 四端发布

2026 年 12 月 2 日 09:09（北京时间）发布了四端预览版。Windows 和 Android 使用独立检出的 `main` 构建。Mac 和 iPhone 使用从 GitHub 全新克隆的同一提交构建。打包时远端 `main` 与发布标签均指向 `eb3e7ab49e71a0a4e41b6140754e30a5be7c6922`。[构建提交](https://github.com/DarrenHoo-10/nex_bot/commit/eb3e7ab49e71a0a4e41b6140754e30a5be7c6922) · [GitHub 预览版](https://github.com/DarrenHoo-10/nex_bot/releases/tag/nexbot-v0.9.76-preview.1)

## 本次交付

Windows 和 Mac 随包提供新版 TokenDance 采集器。Core 根据 Harness 与账号标识合并多台设备的上报，保留最新读数和设备来源，缺少标识的记录显示为「待识别账号」。Android 和 iPhone 从 Core 读取配额。Mac 和 iPhone 的原生配额页与连接器目录已同步更新。手机统计页保留总览、模型、配额和 Skill，筛选项可展开，活动明细已移除。[Core 与网页的部署和合成账号去重验证](quota-connectors-mobile-stats-core-20261202.md)

## 安装包

| 平台 | 安装包 | 字节数 | SHA-256 |
| --- | --- | ---: | --- |
| Windows 0.9.76 | `NexBot-0.9.76-x64-Client-Setup.exe` | 154079910 | `80b6a46959eb3183b589db4716f2f62fb3516197fb1129c618291963307369b5` |
| Android 0.2.74（274） | `nexbot-0.2.74-debug.apk` | 44353521 | `26292c46580f7b70426bf2ba57e049e10ac579f93cf7790d28c53ec7546673cb` |
| Mac 0.2.69（71） | `NexBot-0.2.69-mac-arm64.dmg` | 147341762 | `df2f8d27b41154ea9c6d4408085da0d113b58a76761adee6e95c42cda3b27499` |
| iPhone 0.2.69（71） | `NexBot-0.2.69-ios-unsigned.ipa` | 42850706 | `73488df0e3780d33eb004901a0307d370ef8c93c495f05ad33a4dc56819097d5` |

## 安装包验收

- **Windows** 从 NSIS 安装包提取了 706 个文件，每个文件都与打包目录逐字节一致。从提取出的程序和网页资源启动客户端，登录、设备身份、重连、退出等 20 项隔离检查通过。EXE 尚无 Authenticode 发布者签名。
- **Android** APK 包名为 `com.nexorai.nexbot.debug`，版本码 274。v2 签名通过，证书与已发布的 0.2.73 一致。28 个内置网页资源逐字节匹配，并覆盖新版统计与连接器界面。
- **桌面采集器** Windows 和 Mac 的安装包都包含修订号 `e0c52325917e3d855e42223babaec8c6d1178ed7-1a7381c1d2c5db10`。它由固定的上游源码提交和本仓库补丁摘要组成。包内二进制包含本版账号标识逻辑。相同源码的 5 项 Rust 隔离测试通过，覆盖账号隔离、Codex 额度读取与超时、Antigravity 本地服务选择及配额上报。
- **Mac** 只读挂载 DMG 后验证了构建号 71、主程序、内置 arm64 Node 与 arm64 采集器。主程序与 Release 产物一致，`codesign --verify --deep --strict` 通过。DMG 面向 Apple 芯片和 macOS 14 及以上，采用临时签名，尚未公证。
- **iPhone** IPA 包名为 `com.nexbot.ios`，构建号 71，面向 arm64 与 iOS 17 及以上。主程序与设备 Release 产物逐字节一致，IPA 未签名，需要重签安装。两个 Apple 安装包内的主程序都包含原生用量统计和连接器目录。
- **iPhone 原生界面** 用独立的 iPhone 16 Pro 模拟器（iOS 18.6）登录隔离 Core。原生统计页截图中「总览」「模型」「配额」「Skill」位于同一行。连接器截图中可见 Gmail、GitHub 和飞书。截图使用相同源码的模拟器构建。

## 公开发布与下载验证

- GitHub 上的四个安装包、`SHA256SUMS.txt` 与 `SOURCE_COMMIT.txt` 的字节数和 SHA-256 均与本地文件一致。公开后再次核对，远端标签仍指向构建提交。该提交的静态检查、Android 检查与核心测试均已通过。[构建 CI](https://github.com/DarrenHoo-10/nex_bot/actions/runs/46783092806)
- 更新镜像前已私下备份旧清单。预演核对了四个新版条目，并保留原有 Windows 便携版条目。四个安装包上传并回读校验后才更新清单，线上清单与预演结果相同。
- 从公网分别检查上一版和当前版。Windows 安装版 0.9.75、Android 0.2.73、Mac 和 iPhone 0.2.68 均收到对应新版。四个当前版本均返回 `available: false`。从四条更新响应的实际 URL 完整下载，字节数和 SHA-256 均与上表一致。
- 以全新的浏览器配置打开公开首页，核对四张卡片显示的版本、说明、实际下载目标和发布说明链接。README 的四个平台链接及校验文件也已核对。[官网下载](https://bot.nexorai.com.cn/#platforms)

本轮使用隔离账号与模拟器。未在实体手机上覆盖安装，也未在用户日常使用的 Windows 或 Mac 上运行安装向导。线上 Core 和网页沿用已部署的 `93b88c5b`，本次官网通过共享下载清单显示新版本。
