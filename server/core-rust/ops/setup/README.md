# 首次安装（macOS 隔离主机）

旧 Node 使用 uid 501。操作员通过 sudo 运行固定入口。固定目录 `/Users/Shared/nexbot-local` 归 root、0700，`config` 归 root、0711，均不可为链接。先备好同版的 `current/manifest.json`、`current/migrations`、`current/ops/setup/core-site` （root 0700）、`current/bin/core-admin`、`current/bin/{core-edge,core-service,importer,probes,return-cleaner.mjs}`、`node/bin/node`、`node/core/service.js`。旧 Node 沿用 `/usr/local/bin/node`、原 LaunchAgent 和 `~/nexbot/data`。旧数据及账号目录须为 0700，密钥 0600。安装器不会修改旧端文件。

两个站点的 `current/`、`current/bin/`、`current/migrations/` 和 `current/bin/{core-admin,core-edge,core-service}` 均为 root 0755，迁移 SQL 为 root 0644。站点根目录只给指定用户穿越权限。这样 `_nex_pg` 能经 `ops/pg-migrate` 读取迁移并执行程序，`_nex_edge`、`_nex_work` 能启动各自的服务。安装生成的 `ops/core-admin` 私有副本保持 root 0700。每轮新库重开两个导入角色登录前，先撤销它们和 PUBLIC 在其他库上的 CONNECT，并显式保留备份角色对 `postgres` 的连接权。

在目标平台准备发行目录时，保留 `current/server/core-rust/pi-runner/index.ts` 和原有的相对依赖。准备好 Pi 依赖后，在源码根目录运行 `node server/core-rust/ops/setup/stage-pdf.mjs "$RELEASE"`，参数是将成为 `current` 的全新发行目录绝对路径。它追加同版 `pdf.mjs`、PDF.js 和当前平台所需的 Canvas 包，不覆盖现有 PDF 部署。脚本及 PDF.js 入口为 root 0644，目录 root 0755。主区作业提供绝对路径 `CORE_PI_NODE`、`CORE_PI_RUNNER` 和 `CORE_PDF_READER`。

预置 PostgreSQL 17 到 `/opt/homebrew/opt/postgresql@17/bin`。组 `_nex_pg_clients` 只含 _nex_pg、_nex_work、_nex_edge、_nex_shadow。组 `_nex_edge_callers` 只含 _nex_work，`_nex_work_callers` 只含 _nex_edge。演练库目录仅 _nex_pg 和 root 可进。公网源地址从旧环境的 `NEX_CORE_PUBLIC_ORIGIN` 读取并写入 `edge.json`、`workspace.json` 与 `legacy/config.json`；若同时通过 `sudo --preserve-env=NEX_CORE_PUBLIC_ORIGIN` 传入，不一致即报错停下。

安装器按旧 Core 真实生效的启动链（LaunchAgent plist → 启动脚本 `run-core.py` → `config/runtime-env.json`）核对并合并环境（`runtime-env.json` 覆盖 plist `EnvironmentVariables`），按角色白名单拆分为三份受保护的 `KEY=VALUE` 环境文件：`config/edge.env`（`_nex_edge` 0600）、`config/workspace.env`（`_nex_work` 0600）与 `legacy/legacy.env`（uid 501 0600），并将各输入与产物 SHA-256 摘要固定在 `launchd/` 下。白名单之外出现新键会直接报错并只列出键名；若配置了 `GOOGLE_APPLICATION_CREDENTIALS`，安装器分别为 `_nex_work` 与旧区生成 0400 只读副本并改写各自环境文件中的路径。共享飞书应用编号按上述真实环境写入 `operations.json`、`edge.json` 与 `workspace.json`（均显式一致；缺失或格式非法一律停下，绝不回退写 `null`）。演练站点不读正式环境，仅生成空环境文件。

确认旧根密钥来自可信原件。仅首次缺少入口密钥时在隔离主机本地执行下列预置命令，已有文件或链接一律保留。安装器只核对两份 32 字节密钥一致。

```sh
sudo sh -eu -c '
  cd /Users/Shared/nexbot-local
  dst=config/edge-root.bin
  if [ ! -e "$dst" ] && [ ! -L "$dst" ]; then
    umask 077
    tmp=$(mktemp config/.edge.XXXXXXXX)
    trap "rm -f -- \"$tmp\"" EXIT
    /usr/bin/install -o _nex_edge -m 0600 "$1" "$tmp"
    ln "$tmp" "$dst"
  fi' sh "$HOME/nexbot/data/vault-key.bin"
sudo --preserve-env=NEX_CORE_PUBLIC_ORIGIN /Users/Shared/nexbot-local/current/ops/setup/core-site install --plan
sudo --preserve-env=NEX_CORE_PUBLIC_ORIGIN /Users/Shared/nexbot-local/current/ops/setup/core-site install --apply
sudo --preserve-env=NEX_CORE_PUBLIC_ORIGIN /Users/Shared/nexbot-local/ops/core-site install --plan
```

1. 计划不写盘。核对 create、repair_legacy_acl、preflight 及 peer_mappings 两个集群的套接字、端口和每条认证规则。提示“正在切换，已保留”时不会执行安装。
2. 应用启动专用 PG 与演练集群、续跑迁移、核对角色和拒连、启用并加载导出作业。无批次时导出空退。不会启动业务或签发许可。预检快照在 `control/preflight/`。旧账号由公共域导入按停稳名单登记。控制器在新库复用 `control/grants.sql`。
3. 输入不变时第二次计划的 create 为空。账号、附件或注销变化时只新增预检快照。退出 20 看 install_error、`control/logs/install-pg.log`（0600）和 `log/{pg17,drill}/startup.log`。旧库正在做检查点时稍后重试。修复原因后重跑应用，勿覆盖密钥。切换前仍须完成 doctor 和隔离演练。切回并封存后，重复计划和应用都报告保留原轮次配置，不修改库名、连接规则或已关闭的导入登录。下轮由控制器分配新库。

根目录保持 0700，仅为四个服务账号和桌面账号补充不可继承的目录穿越权限，其他 ACL 会阻止安装。安装预检以 uid 501 只读访问在线库，正式输入取自停稳快照。安装器检查 `legacy/` 和 `legacy/cuts/` 的属主均为 uid 501、权限均为 0700，按 `legacy_search` 清单补齐 `_nex_edge` 的非继承 search 权限，拒绝额外的列目录或读权限。通过 UUID 核对后，启动器仅为 `legacy/cuts/<切换号>/legacy.sock` 授予入口读写权限。登记库和配置同在该轮目录。

## 独立演练站点

只在 root 拥有的 `/Users/Shared/nexbot-drill` 准备同版程序和独立合成数据。演练入口 `current/ops/setup/drill/core-site` 归 root，权限 0700，发布目录与二进制权限同上。旧 Node 输入放在 `source/`，目录及权限同上，两份根密钥须来自同一个合成站点。首次安装前关闭合成库，确认没有 `-wal`、`-shm` 和 `-journal`。不要复制正式数据库、账号编号、令牌或作业。用下列固定入口先预览再应用。

```sh
sudo /Users/Shared/nexbot-drill/current/ops/setup/drill/core-site install --plan
sudo /Users/Shared/nexbot-drill/current/ops/setup/drill/core-site install --apply
```

核对 `site_mode=drill`、端口 18799、56432、56433 和 `cn.nexorai.drill` 作业。安装器创建 `source/.nexbot-drill`（root 0600，仅含新生成的 wid 和 edge），独立旧 Node 作业位于 `launchd/cn.nexorai.drill.node.plist`，由演练控制器启动。同版两站的 `control/template.sha256` 应一致，站点指纹和入口脚本摘要应不同。站点类型固定，命令和环境变量不能更改。

每个站点的恢复集群应用后常驻，重启后不自启。空闲时可停，需用时重启。下例只操作正式站点的恢复集群。

```sh
sudo -u _nex_pg /opt/homebrew/opt/postgresql@17/bin/pg_ctl -D "/Users/Shared/nexbot-local/drill" -m fast stop
sudo -u _nex_pg /opt/homebrew/opt/postgresql@17/bin/pg_ctl -D "/Users/Shared/nexbot-local/drill" -l "/Users/Shared/nexbot-local/log/drill/startup.log" -o "-c config_file=/Users/Shared/nexbot-local/config/drill/postgresql.conf" -w start
```

Windows 验证替身目录，Linux 隔离验证 peer、授权和封存。macOS 属主、ACL、服务启动和 launchd 仍待真机验证。
