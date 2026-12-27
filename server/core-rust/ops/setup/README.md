# 首次安装（macOS 隔离主机）

以下命令由 uid 501 的桌面用户执行。固定目录 `/Users/Shared/nexbot-local` 归 root、0755，`config` 归 root、0711，均不可为链接。先备好同版的 `current/manifest.json`、`current/migrations`、`current/ops/setup/core-site`（root 0700）、`current/bin/{core-admin,core-edge,core-service,importer,probes,return-cleaner.mjs}`、`node/bin/node`、`node/core/service.js`。旧 Node 沿用 `/usr/local/bin/node`、原 LaunchAgent 和 `~/nexbot/data`。旧数据及账号目录须为 0700，密钥 0600。安装器不会修改旧端文件。

预置 PostgreSQL 17 到 `/opt/homebrew/opt/postgresql@17/bin`。组 `_nex_pg_clients` 只含 _nex_pg、_nex_work、_nex_edge、_nex_shadow。组 `_nex_edge_callers` 只含 _nex_work，`_nex_work_callers` 只含 _nex_edge。演练库目录仅 _nex_pg 和 root 可进。按现有配置导出环境变量 `NEX_CORE_PUBLIC_ORIGIN`，填 HTTPS 源地址。

确认旧根密钥来自可信原件。仅首次缺少入口密钥时在隔离主机本地执行下列预置命令，已有文件或链接一律保留。安装器只核对两份 32 字节密钥一致。

```sh
cd /Users/Shared/nexbot-local
sudo sh -eu -c '
  dst=config/edge-root.bin
  if [ ! -e "$dst" ] && [ ! -L "$dst" ]; then
    umask 077
    tmp=$(mktemp config/.edge.XXXXXXXX)
    trap "rm -f -- \"$tmp\"" EXIT
    /usr/bin/install -o _nex_edge -m 0600 "$1" "$tmp"
    ln "$tmp" "$dst"
  fi' sh "$HOME/nexbot/data/vault-key.bin"
sudo --preserve-env=NEX_CORE_PUBLIC_ORIGIN current/ops/setup/core-site install --plan
sudo --preserve-env=NEX_CORE_PUBLIC_ORIGIN current/ops/setup/core-site install --apply
sudo --preserve-env=NEX_CORE_PUBLIC_ORIGIN ops/core-site install --plan
```

1. 计划不写盘。核对 create、repair_legacy_acl、preflight 及 peer_mappings 两个集群的套接字、端口和每条认证规则。提示“正在切换，已保留”时不会执行安装。
2. 应用启动专用 PG 与演练集群、续跑迁移、核对角色和拒连、启用并加载导出作业。无批次时导出空退。不会启动业务或签发许可。预检快照在 `control/preflight/`。旧账号由公共域导入按停稳名单登记。控制器在新库复用 `control/grants.sql`。
3. 输入不变时第二次计划的 create 为空。账号、附件或注销变化时只新增预检快照。退出 20 看 install_error、`control/logs/install-pg.log`（0600）和 `log/{pg17,drill}/startup.log`。旧库正在做检查点时稍后重试。修复原因后重跑应用，勿覆盖密钥。切换前仍须完成 doctor 和隔离演练。

演练库应用后常驻，重启后不自启。空闲时可停，需用时重启。

```sh
sudo -u _nex_pg /opt/homebrew/opt/postgresql@17/bin/pg_ctl -D "$PWD/drill" -m fast stop
sudo -u _nex_pg /opt/homebrew/opt/postgresql@17/bin/pg_ctl -D "$PWD/drill" -l "$PWD/log/drill/startup.log" -o "-c config_file=$PWD/config/drill/postgresql.conf" -w start
```

Windows 验证替身目录，Linux 隔离验证 peer、授权和封存。macOS 属主、ACL、服务启动和 launchd 仍待真机验证。
