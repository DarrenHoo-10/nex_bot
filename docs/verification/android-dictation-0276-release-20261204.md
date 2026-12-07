# Android 0.2.76 听写修复

Android 0.2.76（276）于 2026 年 12 月 4 日 01:38（北京时间）发布，APK 构建自已推送到 main 的 `e74efca8`。0.2.75 可以覆盖安装。Windows 0.9.77、Mac 和 iPhone 0.2.70 沿用上一版。[Android 发布页](https://github.com/DarrenHoo-10/nex_bot/releases/tag/nexbot-v0.9.77-preview.2)

## 复现与修复

在 Android 15（API 35）、系统 WebView 124.0.6367.219 上安装 0.2.75 并授予麦克风权限。从聊天输入框开始听写时，采音模块加载成功，但 WebView 选择录音设备失败。`getUserMedia` 返回 `NotReadableError: Could not start audio source`。此时客户端尚未连接 Google。

在同一模拟器上，用相同的录音参数和麦克风授权对照测试。只声明 `RECORD_AUDIO` 时复现原报错，加上 `MODIFY_AUDIO_SETTINGS` 后取得活动音轨。客户端继续向用户请求麦克风授权，并校验请求来自本地工作区。[Chromium 的设备选择实现](https://github.com/chromium/chromium/blob/124.0.6367.219/media/base/android/java/src/org/chromium/media/AudioManagerAndroid.java#L246-L251)

## 安装包与听写验证

- 0.2.76 的 APK v2 签名与 0.2.75 使用同一证书。覆盖安装后，隔离账号的登录状态和录音授权均保留。包内 29 个工作区资源与构建产物逐项匹配，验证安装清单权限的 Android 回归测试通过。
- 关闭宿主机麦克风，向模拟器的虚拟麦克风注入 6.345 秒合成普通话。在新版输入框开始听写，经隔离 Core 和真实 Google Speech-to-Text 收到临时结果。结束后，草稿为「明天下午3点,我们在会议室开会,请记得带上电脑。」，任务数保持为零。实体手机和蓝牙耳机尚未实测。
- APK 共 44,368,214 字节，SHA-256 为 `b8e8136aee3776460bc6934bc8d65570cc2ba6dbc5843506269ae92944f68b2d`。GitHub 三个附件的字节数与 SHA-256 均已核对。镜像清单已私有备份、预演和回读比对。Android 0.2.75 获得此更新，0.2.76 显示已是最新版。

- 通过公开更新接口重新下载四个实际安装文件，字节数与 SHA-256 均匹配。Android 下载指向本次发布，Windows、Mac、iPhone 的安装文件与发布标签保持上一版记录。

## iPhone 对照

iOS 0.2.70（73）的正式签名 IPA 包含麦克风用途声明。客户端通过 AVFoundation 请求麦克风授权，并用 AVAudioSession 和 AVAudioEngine 采音。Android 的 WebView 设备选择权限不适用于这条路径。本次没有在实体 iPhone 上验录。
