# NexBot 头像

## 账号

[用户头像交互稿](../../../docs/design/nexbot-avatar-upload.html)默认展示手机深色界面，顶部可切换桌面、浅色与流程状态。可从[账号菜单](../../../docs/design/nexbot-avatar-upload.html#menu)或[账号设置](../../../docs/design/nexbot-avatar-upload.html#settings)进入，也可直接看[选图后](../../../docs/design/nexbot-avatar-upload.html#preview)、[上传失败](../../../docs/design/nexbot-avatar-upload.html#error)和[保存后](../../../docs/design/nexbot-avatar-upload.html#saved)。离线稿使用演示账号，选图和保存仅在页面内生效，刷新后重置。

当前只提供墨镜、蓝帽、金环、红帽、晚风和节拍。可在账号菜单选择「更换头像」，也可在「账号与登录设备」直接点头像。选图时上传原文件，点击「保存头像」后才更新账号。取消不修改头像。

首次发布时[一次性回填已有账号](../../../docs/verification/user-avatar-backfill.md)。Core 启动和读取头像时都不写入默认值。没有头像记录的账号按工作区 ID 稳定显示一款人物头像。已选头像保存在 `user_preferences` 的 `user.avatar` 记录中。自定义头像与助手共用加密图片存储，删除前检查两类引用。

[六款人物动效预览](../../../docs/design/nexbot-portrait-motion.gif)展示了[手绘动效源文件](../../../docs/design/portrait-motion.mjs)中的独立动作。透明帧图 `motion-*.webp` 为 8 列 × 6 行，每帧 192 像素，按行从左到右播放。每秒 20 帧，动作 2.4 秒，停留 4 秒。点预览可重播。动效自动播放，无单独开关。系统减少动态效果或页面不可见时使用静态图。

本人私聊中可让助手调用 `user.avatar`。用 `name` 选择预设，或用 `attachmentId` 指定当前对话里上传或生成的图片。名称见 [账号头像清单](../../../shared/personal-appearance.ts)，生成素材使用的[美术提示词](../../../docs/design/nexbot-user-avatars-prompts.md)可供后续扩展。

## 助手

[交互设计稿](../../../docs/design/nexbot-plush.html)展示六款角色和八种状态。正式客户端共用 [绒毛、眼睛和键帽图层](../../../public/companions/plush/)。Web 和飞书静态头像的眼睛定位见 [plush-art.ts](../../../shared/plush-art.ts)，Apple 原生端的对应数据见 [PlushAvatarBody.swift](../../../apps/apple/Shared/PlushAvatarBody.swift)。

`bot_appearance.appearance_json` 接受 `plush` 和 `custom`。新建助手没有显式选择时，首个助手使用蓝色 NexBot，其他助手按 ID 稳定分配。用户上传的图片继续存入当前工作区的 `bot_custom_avatars`。

Core 的第 92 号迁移在各工作区首次升级时执行。旧内置形象按颜色、轮廓或助手 ID 转成绒毛头像，并递增形象版本。没有选择记录的已有助手会保存默认头像。自定义上传和已有绒毛头像保留原记录。迁移后的旧版客户端需要更新后才能显示和选择新形象。
