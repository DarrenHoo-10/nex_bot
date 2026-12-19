# 人物头像首次发布

仅在包含用户头像功能的首次 Core 发布时执行一次。脚本覆盖主库和 `account-workspaces` 下的账号库，只给没有 `user.avatar` 记录的账号随机分配六款人物头像之一，初始版本为 0，默认开启动效。已有记录保持原样。播放由客户端自动管理，旧记录中的动效开关不再生效。

发布准备时，在本次已推送的 main 提交对应的源码目录中，先对所有工作区的 SQLite 备份副本演练。正式执行时沿用发布流程，在 Core 停止且数据已备份后、启动新版前执行。将 `DATA_DIR` 指向本次操作的 Core 数据根目录。

```sh
node --experimental-strip-types scripts/backfill-user-avatars.ts --data-dir "$DATA_DIR"
node --experimental-strip-types scripts/backfill-user-avatars.ts --data-dir "$DATA_DIR" --apply
node --experimental-strip-types scripts/backfill-user-avatars.ts --data-dir "$DATA_DIR"
```

核对三次输出的 `workspaces` 一致，第二次的 `assigned` 等于首次的 `missingBefore`，最后一次 `missingBefore` 为 0。发布记录只写汇总数量。中断后可重跑，已有记录不会再次抽取。发布回滚沿用发布前的数据备份。
