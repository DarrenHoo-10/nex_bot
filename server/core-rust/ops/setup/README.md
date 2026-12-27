# 首次安装

仅在已备好的隔离主机上执行。固定根目录为 `/Users/Shared/nexbot-local`，下文以该目录为当前目录。管理员先核对同版的 `current/manifest.json`、`current/migrations` 和 `current/bin` 中的 core-admin、core-edge、core-service、importer、probes、return-cleaner.mjs，另备旧版 `node/bin/node` 和 `node/core/service.js`。根目录归 root，0755，配置目录归 root，0711，不能用链接。安装入口为本页同目录的 `core-site`。

桌面用户为 uid 501。沿用其 `~/nexbot/data` 和原 LaunchAgent，不改权限或作业。入口服务预置的 `config/edge-root.bin` 归 _nex_edge，须与原 `data/vault-key.bin` 相同，两者均为 32 字节、0600。缺失或不一致时停下核对可信原件。系统账号 _nex_edge、_nex_work、_nex_pg、_nex_shadow 须已加入 _nex_pg_clients。PostgreSQL 17 工具位于 `/opt/homebrew/opt/postgresql@17/bin`。从既有服务配置取得 HTTPS 公共源，设为 NEX_CORE_PUBLIC_ORIGIN。

```sh
cd /Users/Shared/nexbot-local
sudo --preserve-env=NEX_CORE_PUBLIC_ORIGIN current/ops/setup/core-site install --plan
sudo --preserve-env=NEX_CORE_PUBLIC_ORIGIN current/ops/setup/core-site install --apply
sudo --preserve-env=NEX_CORE_PUBLIC_ORIGIN ops/core-site install --plan
```

1. 计划仅查询源库最近检查点和文件，打印拟创建的路径、用户、权限、账号数及数据库步骤。核对 peer_mappings 中源库与演练库各自的套接字、端口和每条 pg_ident、pg_hba 规则。以安装器输出为准，旧单角色示例不适用。
2. 应用会启动专用 PG17 和独立演练集群，建立空库、应用迁移、登记角色并核对权限。不会启停业务服务、签发许可或切流量。失败时检查 `log/pg17/startup.log`、`log/drill/startup.log`。不要覆盖已有文件或重新生成遗失的密钥。
3. 应用时 root 经源库套接字实连 nex_controller、nex_import_edge 和 nex_import_workspace，分别核对公共域和主区。已封存的导入角色保持禁登。退出 20 时按标准错误的 install_error 核对冲突项或失败角色。
4. 第二次计划的 create 应为空。重复应用会再次核对数据库和文件。预检账号与五份清单在 `control/inventory`，另有 `control/site.json` 和 `control/operations.json`。正式名单由切换控制器在停稳后重取。完成控制器只读自检和隔离演练后才能安排切换。

Windows 只运行临时目录和合成数据测试。系统属主、权限、已安装服务配置、实际 peer 认证、导入封存禁登和 launchd 作业仍须在 macOS 隔离环境验证。
