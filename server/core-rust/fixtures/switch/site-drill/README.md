# 隔离站点演练

这个目录有两种测试。commands.py 只给 Windows 的 site_commands 解析回归提供固定样本。真实进程演练只替换 launchctl。它通过 Unix 套接字指挥 supervisor.py 启停真实进程，测试程序从操作系统和数据库观察结果。

## 组件检查

在 WSL 的非 root 用户下准备全新的 0700 目录，目录名以 nex-drill- 开头。放入内容恰好为 synthetic 的 .isolated 文件，创建私有的 bin、run 和 home 目录。只复制当前版本的源码与合成数据。把本目录复制为 fixture。用 cargo-slot.ps1 调用 WSL 的 Cargo，在 fixture 下执行以下目标。

    cargo test --offline --test launchctl --no-run

将输出中的测试可执行文件复制为 bin/launchctl。它只接受所在私有目录的 run/launchd.sock，不能接管系统作业。准备 node24/bin/node、legacy/core/service.js 及同版服务模块、空 source、pg/usr/lib/postgresql/17 和单独初始化的 pg17。PostgreSQL 只开放本目录的 Unix 套接字。在临时根目录运行以下命令。

    python3 -B fixture/test_matrix.py
    python3 -B fixture/smoke.py --node-and-pg-only

完整的组件检查还要求 server/core-rust/target/debug 下已有真实 core-edge 和 core-service。运行 python3 -B fixture/smoke.py。未接通授权端口时，这项检查会失败。上述命令均不生成准入凭据。

## WSL 作业和 PG 属主

在 WSL 非 root 用户的家目录创建全新 0700 目录 `nex-drill-<随机串>`，完整绝对路径限 42 字节。写入仅含 synthetic 的 .isolated。以下 ROOT 均指该目录。解开同版源码归档到 ROOT，不含 .git。精简归档需保留 server/core-rust、server/model-catalog/models-dev.snapshot.json 以及 server/personal-os/skills 下 agent-reach、collaboration、computer、devices、memory、routines 的 SKILL.md，供 core-domain 编译时读取。把发行源验签并校验摘要后的 PG17 客户端、服务端和 libpq 包解开到 ROOT/pg。使用 Ubuntu amd64 的 usr/lib/postgresql/17/bin 和 usr/lib/x86_64-linux-gnu 布局。

在 ROOT 执行 `python3 -B server/core-rust/fixtures/switch/site-drill/instrument.py --wsl`。只改此一次性副本，绑定真实 UID、根路径、Linux 启动号、作业套接字和工具路径，渲染 ops 和钩子摘要。源码位置或调用约定发生变化会拒绝插桩。此副本和它的二进制禁止用于发布。通过 cargo-slot.ps1 串行调用 WSL Cargo，在副本 server/core-rust 下先执行 `test --offline --manifest-path fixtures/switch/site-drill/Cargo.toml --test launchctl --no-run`，把测试可执行文件装到 ROOT/bin/launchctl，权限 0700。

**只验证作业和属主**时使用没有 control 和 source 的独立目录。在上述副本通过同一队列执行 `test --offline --locked -p core-admin --lib --features isolated-site-drill -- wsl_job_and_pg_owner --ignored --test-threads=1`。它用实际 initdb、Unix peer、PG17、控制器的建库 SQL 和 pg_hba 重载，验证作业 PID、延迟 bootout 及退出，不会导入或切换。只检查监督器时也可在 ROOT 运行 `python3 -B server/core-rust/fixtures/switch/site-drill/wsl_check.py "$PWD"`。

两个集群只开私有 Unix 套接字。主库用 56432 和 nex_bootstrap，恢复库用 56433 和 nex_restore_admin。演练的系统用户同时映射到隔离站点的 PG 角色，不验证真机的系统用户隔离、ACL 或 launchd。 单用户组件测试不能冒充端到端的探针权限验证。完整组装须把 control 和批次目录交给 root（0700），把 run/probes 单独交给入口用户（0700），探针开启时仅使用其中的 probes.sock（0600）。没有运行 sudo，也不会连接其他 PostgreSQL 实例。

## 真程序往返（等组装版可用后再跑）

使用单独的新 ROOT。组装时先对上述私有副本插桩，再绑定站点、钩子和程序摘要。按 wsl_site.owner_cluster 初始化 PG17 并在该站点的 nex_core 上完成真实迁移和安装器授权，确认集群已停，保留空的 run/drill 和尚未创建的 drill。预置的两份配置必须通过 routes.assert_installation。合成旧库置于 source，run/synthetic-session 只存合成主账号会话（单行 ASCII，0600）。不得复用组件检查的目录。

在副本 server/core-rust 下执行一条命令，NEX_DRILL_ROOT 指向上述已组装站点。需要 /usr/bin/lsof、/proc 和当前用户对本次夹具的独占使用权。

```sh
python3 -B fixtures/switch/site-drill/roundtrip.py "${NEX_DRILL_ROOT:?需要全新合成演练站点}"
```

- 脚本启动独立恢复集群、主 PG 和旧 Node。Supervisor 管理真实作业，真实控制器负责停止旧 Node、建切换库和发许可。入口、工作区和旧区使用 core-launch，导出作业每 300 秒调一次。脚本核对 18799 和工作区套接字的实际监听进程。
- 先由旧端保存一条合成待办。切换时必须依次观察到导入预检、发布准入材料、准入探针，再停旧端、取名单、公共域导入和 ANALYZE、公共域交权、主区导入和 ANALYZE、主区交权。设备核对只在 linked 预检做一次，主区副本的 prepare_receipts 由导入命令负责。脚本不另外调用预处理，不登记第二份名单。
- 主区导入后和切回候选核对后各中断一次，要求退出 86，再重跑原命令。验证 OID、批次、公共域 source_hash、主区 prepared_hash、统计信息、写权和真实待办读写。切回后旧待办仍可见，Rust 期间新增的待办不回写。
- 仍需提供带 isolated-site-drill 插桩的真实 core-admin、组装后的 current/bin/core-edge 和 core-service、node/bin/node 和 node/core/service.js、真实导入预处理、探针、返程程序和实测准入材料。需接通登录、两区租约、旧区私有通道、GET /api/todos 和 POST /api/todos/save。doctor 的 macOS 机器身份、权限及准入测量仍是独立门槛，不能用 WSL 结果替代。
- 失败时保留 controller.log 和现场。只有全部通过才输出 real-process roundtrip passed，不发布正式准入证据。

## 故障点与分片

在临时根目录展开独立的 Git 源码归档，再运行 python3 -B fixture/instrument.py。它只修改私有副本，检查控制器的日志和外部动作观测点数量。通过排队脚本构建该副本的 core-admin，启用 isolated-site-drill 特性。仓库里的正常 core-admin 没有此特性。超时回归只在该 Linux 副本编译，显式用 root 身份运行被忽略的 site::timeout_fixture::timed_out_program_leaves_no_live_descendant。它启动持续 38 秒的独立计时程序，检查控制器在 30 秒时是否也回收了后代。

每次启动须由安装程序准备独立站点。作业、数据、PG、套接字和端口必须符合演练约定。使用独立的 PID 和网络命名空间，运行分片时不能把不同安装的服务放在同一网络空间。init_replay.initialize 在三个独立的新目录分别执行基准、首行写入前崩溃、首行写入后崩溃。保留失败时的交接库，不删除锁或重置状态。

routes.matrix 的 factory 参数须返回一个全新、已安装、已初始化的合成站点上下文，进入后提供 Supervisor。pool 使用进程池。每个分片单独创建夹具，不能共享运行中的服务。先跑基准确定边界，再为每个序号分别执行前后崩溃。matrix.assemble 拒绝漏项、重复、重跑失败、双写、残留进程、错误自动退回以及注销状态复活。没有有效登录、已退出登录和已注销账号样本时，相关场景无法验收。

evidence.publish 仅在受保护的演练目录接收完整实测记录。它先核对所有场景、时间和返程报告，再发布明细和 measurements.json。仍需由 core-site admission 在目标站点逐项核实。没有完成的演练不得生成、复制或修改成功记录。
