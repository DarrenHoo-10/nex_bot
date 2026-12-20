# 官网标语改为 Vibe Coding Anywhere · Core / Web 部署（2026-12-13）

[线上首页](https://bot.nexorai.com.cn/#home) 大标题与 README 标语由「Vibe Coding Any Where」改为拼写正确的「Vibe Coding Anywhere」。产品强调随时随地在手机上继续编程，所以保留 anywhere 的含义，只把误拆的两个词合为一个。标题字号等比缩放，第二行宽度始终小于第一行「Vibe Coding」（82.6 像素字号下为 376 对 446），排版不变。只部署网站，未重发客户端或变更更新清单。

## 来源与切换

- `b5211734` 快进推送到 `main`，预推送 lint、类型检查和 10 个语言目录校验通过。相对线上 `a0d1e81a`，只多了这两行标语改动和上一份验收记录。从已推送的 `b5211734d4087f2cf0d75b5c7d3c1e3ef67e5ee3` 在干净工作树构建。`core/index.js`、`core/service.js`、`package.json` 与 `a0d1e81a` 字节一致，覆盖包 SHA-256 为 `e1d4a3207a86a4fa2be28bc1c08e59c282f99c72dbf1bfb0bff524b8208bf341`。源码 CI [运行](https://github.com/DarrenHoo-10/nex_bot/actions/runs/48996940011)在部署时仍在排队。
- 临时 Core 只用合成数据，迁移版本 91，33 个资源逐字节匹配。WebSocket 未登录 401、跨源 403、正常升级 101。产物含「Anywhere」且不含「Any Where」，磨砂蓝底和防跳动样式仍在。8 个工作区 `.backup` 演练为 91 → 91，旧版 `a0d1e81a` 回开通过，完整性检查通过，外键错误为 0，无新增表，业务稳定表不变。
- 脱离 SSH 的进程在无活动任务时停服，逐文件校验私有备份 `~/nexbot/backups/main-b5211734-20261213-pre` 后切至 `main-b5211734-20261213`（00:23:17–00:23:39）。配置及 8 个工作区各 12 组业务哈希第一次比对即与备份一致，记忆插件地址不变，退出码 0，未触发回滚。

## 公网核对

- Mac 本机和公网首页 HTML 与全部 33 个资源逐字节符合构建，`/health` 为 200，14 个受保护接口未登录为 401。Windows 外部复核相同，HTML SHA-256 为 `4d789a4b60635a2314f236fa5b4d4cc6ff870f0c3131f31db9b5dba9be158404`，线上脚本中标题为「Anywhere」。
- 未验证：本次未在浏览器中打开公网页面（以逐字节比对代替），未做手机真机测试。
