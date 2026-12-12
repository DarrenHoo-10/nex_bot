# NexBot 绒毛头像

[交互设计稿](../../../docs/design/nexbot-plush.html)展示六款角色和八种状态。正式客户端共用 [绒毛、眼睛和键帽图层](../../../public/companions/plush/)。Web 和飞书静态头像的眼睛定位见 [plush-art.ts](../../../shared/plush-art.ts)，Apple 原生端的对应数据见 [PlushAvatarBody.swift](../../../apps/apple/Shared/PlushAvatarBody.swift)。

`bot_appearance.appearance_json` 接受 `plush` 和 `custom`。新建助手没有显式选择时，首个助手使用蓝色 NexBot，其他助手按 ID 稳定分配。用户上传的图片继续存入当前工作区的 `bot_custom_avatars`。

Core 的第 92 号迁移在各工作区首次升级时执行。旧内置形象按颜色、轮廓或助手 ID 转成绒毛头像，并递增形象版本。没有选择记录的已有助手会保存默认头像。自定义上传和已有绒毛头像保留原记录。迁移后的旧版客户端需要更新后才能显示和选择新形象。
