# OpenMausBot agent notes

When release verification exercises a server or conversation change, follow
[`docs/verification/README.md`](docs/verification/README.md). Verify mutations
only in an isolated fixture.

More specific `AGENTS.md` files override this note within their directories
except for the commit, push, and release rules below.

## Commits, pushes, and release checks

- 提交和推送代码时只做静态检查，运行 pre-push 的 lint、类型检查和多语言校验。
  严禁在此阶段构建、打包或手动运行测试。
- 构建、打包和手动测试只在用户明确要求的发布准备阶段执行，该阶段无需另行审批。
  此规则也适用于在 Mac 上直接执行或通过 SSH 执行的命令。严禁在日常开发或提交推送时自行发起 Mac 构建或测试。

## Local process docs and interactive prototypes

All interactive prototypes, visual/icon drafts, temporary plans, research notes,
and other working/process documents belong under `docs/local/` (gitignored) and
must **never** be committed to the repository:

- `docs/local/prototypes/` — 交互稿与 HTML 原型（如 `*-prototype.html`）
- `docs/local/design/` — 视觉探索、图标草稿、对比图等设计过程产物
- `docs/local/notes/` — 临时方案、调研笔记、排查记录等过程文档

所有交互稿与过程文档统一放到 `docs/local/` 对应分类子目录下，由 `.gitignore`
忽略，严禁提交到仓库，也不要再往 `docs/design/`、`docs/plans/` 或仓库根目录新增
过程文档。只有发版验收记录（`docs/verification/`）等需长期留存的正式文档才入库。

## Production architecture

- **Standalone Rust Core + PostgreSQL 17 (since 2026-12-31).** Production Core
  runs **`server/core-rust/`** (`core-edge` + `core-service`, plus `core-admin`
  for migrations/ops and Node.js 24 `pi-runner/index.ts` for agent model turns)
  backed by **PostgreSQL 17** (`nexbot_6e89ba2f571b4470a18563ba770a515a` for
  edge + shared multi-tenant workspaces;
  `nexbot_72e29a06e5614934bf880568f8fc67f0` for dedicated workspace). All
  production accounts run 100% standalone on Rust Core (`edge-unified.json` has
  no `passthrough_node`).
- **Retired Core hosts.** Both **Tokyo Core** and **Mac Air Node Core**
  (`cn.nexorai.nexbot-core` / `28799` passthrough) are retired for production
  traffic — never deploy production Core to Tokyo or Mac Air. `mac-air` is now
  used only as the Apple build host for macOS/iOS packaging.
- **Public ingress topology.** `bot.nexorai.com.cn` resolves DNS-only (no
  Cloudflare proxy) directly to the **Seoul relay Nginx** (`seoul`,
  `/etc/nginx/conf.d/nexbot-relay.conf`), which forwards over **TLS 1.3 mTLS**
  (`SNI gcp-tw.nexbot.internal`) to the active GCP Taiwan origin's
  `nexbot-mtls-ingress.service` (`:26443`) → loopback `core-edge`
  (`127.0.0.1:26101`) → `core-service` (`127.0.0.1:26103`).
- **GCP Taiwan origin hosts & migration status.**
  - Active origin (since 2026-12-31 cutover): **`tw-n2d-01`** (`asia-east1-b`,
    4 vCPU AMD EPYC / 16 GiB Debian 13, root `/srv/nexbot-rust`). Reached
    directly from Seoul over public **TLS 1.3 mTLS** (`:26443`, GCP firewall
    restricted to Seoul IP only — **no ZeroTier**), with systemd cgroup v2
    isolation (`postgresql@17-main`: `CPUWeight=200`, `IOWeight=200`,
    `OOMScoreAdjust=-500`; `nexbot-rust-unified`: `CPUQuota=300%`;
    `nexbot-mtls-ingress`: `CPUWeight=150`).
  - Retired NexBot origin (cold archive only): **`gcp-tw`** (`asia-east1-c`,
    2 vCPU / 8 GiB Ubuntu 24.04; `nexbot-rust-unified`, `nexbot-mtls-ingress`,
    and `nexbot-pg-backup.timer` disabled after cutover). Note: `gcp-tw` still
    hosts unrelated services (`nex-stock.service`, `xray.service`) — never stop
    or delete them.
  - Always verify which host `upstream nexbot_unified` on `seoul` points to
    before deploying. Obtain SSH connection info via `manage-vps`
    (`vps_list`/`vps_get` and local `~/.config/nex_cli/private/manage-vps.md`);
    never commit host keys or secrets.
- **Server code boundaries.** `server/core-rust/` is the production cloud Core
  (Rust + PG17 migrations under `server/core-rust/migrations/` + `pi-runner/` +
  built-in `skills/`). `server/personal-os/` has been stripped of the retired
  Node Core server and now holds only the desktop/Linux **client daemon
  runtime** (`cli-agents-node/`, `desktop-daemon.ts`, `client-node.ts`,
  `node.ts`, `linux-node.ts`, `computer*.ts`, etc.) bundled into
  Windows/Mac/Linux clients. Local web development (`pnpm dev` / `pnpm dev:ui`)
  and packaged Electron shell smoke checks (`scripts/smoke-shell-login.mjs`)
  use the lightweight `scripts/mock-core.mjs`.

线上架构说明（2026-12-31 起）：生产 Core 已全量切换为 **`server/core-rust/` + PostgreSQL 17** 独立运行（`core-edge` + `core-service` + Node 24 `pi-runner`）；**Tokyo、Mac Air Node Core 与旧 `gcp-tw` NexBot 实例均已退役**，严禁再向这些旧节点部署线上 Core（Mac Air 仅作为 macOS/iOS 打包机；`gcp-tw` 仅保留冷备与无关服务 `nex-stock`/`xray`）。公网 `bot.nexorai.com.cn` 直连首尔中转 Nginx（无 CF 代理），再经公网白名单 TLS 1.3 mTLS（无 ZeroTier）回源至 GCP 台湾 4c16g 源站 `tw-n2d-01` 的 `/srv/nexbot-rust`（部署前仍以首尔 `nexbot-relay.conf` 的 `upstream nexbot_unified` 为准）。

## Production deploys and releases

Branching model: **`dev` → `release/*` → `main`**.

- `dev` is the default integration branch for day-to-day development and PRs.
- `main` is the stable production branch and holds only verified released
  versions.
- For every production deploy (Core, web UI) and published client release, cut a
  **new** `release/*` branch (for example `release/v<version>` for client
  releases or `release/core-<sha8>-<date>` for Core-only releases) from the
  target pushed commit on `dev`, push it to `origin`, finish any release fixes
  and verification on it, and deploy/build exclusively from that pushed
  `release/*` branch.
- After the release is verified and published, automatically open a PR from
  `release/*` into `main` and merge it with `gh pr merge --merge` (merge commit
  only, never squash; `main-protect` has 0 required approvals), tag it if
  applicable, and open a PR to sync `release/*` back into `dev` so release fixes
  and version bumps are preserved. Never merge into `main` if any deploy or
  verification check failed.
- Hotfixes branch from `main` (e.g. `release/v<patch>` or `hotfix/*`), deploy
  from a pushed `release/*` branch, and merge back into both `main` (via PR
  `--merge`) and `dev` (via PR).
- GitHub rulesets: `dev-protect` requires PRs into `dev` (0 approving reviews,
  admin bypass `always`) — after pre-push static checks pass, agents may open a
  PR into `dev` and merge it directly without waiting for human approval;
  `main-protect` keeps 0 required approvals and allows only merge commits
  (`merge`) so verified `release/* → main` PRs finish automatically.
- Never deploy or publish directly from `main`, `dev`, a feature/worktree
  branch, or uncommitted files. To roll back, redeploy a previous `release/*`
  branch or tag (or its staged release directory / `manifest*` snapshot). This
  rule is not overridden by subdirectory `AGENTS.md` files.

分支流程：**`dev` → `release/*` → `main`**。`dev` 承接日常开发与 PR（`dev-protect` 要求 PR、0 审批、禁直推/强推/删除，管理员可绕过；静态检查通过后 Agent 可直接提 PR 并合入 `dev`，无需等待人工审批）；`main` 仅保留已验证上线的稳定版本（`main-protect` 要求 PR、0 审批、仅允许 merge commit）。每次发版或部署线上（Core、Web UI 及客户端安装包）必须基于已推送的 `dev` 新拉一条 `release/*` 分支（如 `release/v0.9.108` 或纯 Core 的 `release/core-<sha8>-<date>`）并推送到 `origin`，仅从该已推送的 `release/*` 分支构建和部署；严禁直接从 `main`、`dev`、功能/工作树分支或未提交代码部署或打包发布。发布验收全部通过后，由发版收尾自动执行 `gh pr create --base main --head release/*` + `gh pr merge --merge`（禁止 squash，任意校验失败绝不合入 `main`）；若 `release/*` 存在尚未合入 `dev` 的提交，再提 PR 同步回 `dev`。紧急热修从 `main` 拉出，走 `release/*` 验证部署后同样通过 PR 合回 `main` 与 `dev`；回滚时切回上一条 `release/*` 分支 / tag（或对应发布目录 / `manifest*` 快照）。

## Shipping a change

For a user-requested release, follow the steps below and report any verification
limits.

1. **Source.** Land changes and PRs on `dev` and push. Re-check `origin/dev`
   right before pushing; if it moved, integrate it without rewriting pushed
   history, then rerun the static checks on the merged tree. For the release
   itself, cut a new `release/*` branch from the pushed `dev` commit (e.g.
   `release/v<windows>` or `release/core-<sha8>-<date>`), push it to `origin`,
   finish any release fixes on it, and build all release artifacts from the
   pushed `release/*` commit. After verification and publish (steps 2–6) all
   pass, automatically open and merge a PR from `release/*` into `main`
   (`gh pr create --base main --head <release>` && `gh pr merge --merge`, no
   squash), and open/merge a PR to sync `release/*` back into `dev` when
   `release/*` has commits ahead of `dev`. If GitHub is
   unreachable, use the machine's proxy on git/`gh` commands only
   (`git -c http.proxy=…`, `HTTPS_PROXY=… gh`). Never change global config.
   Use the static-only pre-push hook (lint, typecheck, locale catalogs). Perform
   artifact checks during release preparation as described below.
2. **Core and web UI → GCP Taiwan Rust Core** (active host from `seoul`
   `upstream nexbot_unified`: **`tw-n2d-01`**, root `/srv/nexbot-rust`). Managed by systemd
   **`nexbot-rust-unified.service`** (runs
   `/usr/bin/python3 -I /srv/nexbot-rust/bin/unified-run.py`, pointing at
   `/srv/nexbot-rust/current`) and **`nexbot-mtls-ingress.service`** (Nginx
   mTLS `:26443 → 127.0.0.1:26101`). Internal loopback ports: `26101`
   (`core-edge` public), `26102` (`core-edge` internal), `26103` (`core-service`
   internal), `26104`/`26105` (admin). Daily PG17 backups run via
   `nexbot-pg-backup.timer` (`/srv/nexbot-rust/bin/backup-pg.sh`).
   - **Build from the pushed `release/*` commit:**
     - Rust binaries (when `server/core-rust/` Rust code changed): cross-compile
       from Mac in `server/core-rust/` with
       `cargo zigbuild --release --target x86_64-unknown-linux-gnu.2.35 -p core-service -p core-edge --features local-compose`
       and `... -p core-admin`. Upload via pure binary tar stream (never mix
       binary stdin with `bash -s <<'EOF'`) to
       `/srv/nexbot-rust/release-<sha8>/bin/` (`chmod 700`) and verify SHA-256
       byte-for-byte. Sync `server/core-rust/pi-runner/` (into
       `release-<sha8>/src/server/core-rust/pi-runner/`), link
       `release-<sha8>/src/node_modules -> /srv/nexbot-rust/runtime-deps/node_modules`
       and copy `/srv/nexbot-rust/runtime-deps/package.json` into
       `release-<sha8>/src/package.json` (required by Node ESM resolution for
       `pi-runner`, enforced by `unified-run.py --preflight`), sync
       `server/core-rust/migrations/` (into `release-<sha8>/migrations/`), and
       write `SOURCE_COMMIT`.
     - Web UI (only when `src/personal/` or `shared/` changed): build with
       `node scripts/build-personal.mjs --core` (or `pnpm build:core`), upload
       `dist-personal/server/ui/` to `/srv/nexbot-rust/ui-<sha8>`, and swap
       `/srv/nexbot-rust/ui` atomically inside the switch script.
   - **Migrations:** before deploying any new file in
     `server/core-rust/migrations/`, rehearse it on an isolated/backup copy.
     Apply inside the switch script with
     `psql -v ON_ERROR_STOP=1 --single-transaction` on every active PG17
     database (`nexbot_6e89ba2f571b4470a18563ba770a515a` and
     `nexbot_72e29a06e5614934bf880568f8fc67f0`), insert into
     `public._sqlx_migrations` where that table exists, run
     `SELECT control.attach_bot_scope();` when schema/grants change, and run
     `ANALYZE`.
   - **Detached switchover & rollback:** reuse the newest
     `/srv/nexbot-rust/bin/switch-*.sh` as template and run it detached
     (`nohup ... >/dev/null 2>&1 </dev/null &`) so a dropped SSH session cannot
     interrupt it:
     1. Back up `/srv/nexbot-rust/cfg` to `/srv/nexbot-rust/backups/cfg-pre-<sha8>`
        (plus run `backup-pg.sh` before schema migrations) and record pre-switch
        row counts (`app.devices`, `app.cli_agent_sessions`, `app.message`).
     2. Record active runners and the counts of `in_flight` model invocations
        and `sent` CLI operations. Switch directly without waiting for zero
        active tasks. Preserve the backup, lease, rollback and verification
        steps and check for interrupted work after restart.
     3. Stop `nexbot-rust-unified.service`, wait for ports `26101..26105` to
        close and all active `control.lease` rows in both DBs to clear.
     4. Rotate `service.log`/`edge.log` to `.pre-<sha8>`, apply any migrations,
        switch `/srv/nexbot-rust/current -> /srv/nexbot-rust/release-<sha8>`
        (and `/srv/nexbot-rust/ui` if UI changed), run
        `/usr/bin/python3 -I /srv/nexbot-rust/bin/unified-run.py --preflight`,
        and start `nexbot-rust-unified.service`.
     5. Wait for all 5 ports, `/health == 200`, unauthenticated
        `/api/state == 401`, and **all 16/16 leases** (`15` shared + `1`
        dedicated); confirm post-switch DB row counts match and roll back
        automatically (`trap rollback ERR`) on any failure.
   - **Pruning:** after a verified deploy, keep only the active release plus the
     5 newest `/srv/nexbot-rust/release-*` directories (6 total), remove
     temporary staging dirs, and keep PG backups (`backup-pg.sh` retains 7) plus
     special cutover snapshots.
   - **Public verification:** verify over `https://bot.nexorai.com.cn`: if UI
     changed, HTML and every referenced asset match the local build byte for
     byte; `/health` is 200, `/` and `/api/client/downloads` are 200, and
     unauthenticated `/api/state` is 401.
   - **Mandatory post-deploy live observability gate (发布后线上核心指标观测，硬门禁).**
     `/health = 200` and `/api/state = 401` are only the minimum liveness floor
     and **never** prove a healthy release. After every Core, gateway, Nginx, or
     database deploy/cutover, the releasing agent **must** observe real
     production traffic for **at least 3–5 minutes** (at least 5 minutes for
     cross-host, database migration, or architecture cutovers) and confirm all
     core metrics are healthy **before** declaring success, closing the task, or
     merging `release/*` into `main` (see the checklist in
     [`docs/verification/README.md`](docs/verification/README.md)):
     1. **Real request status & latency across every hop** (Seoul Nginx +
        backend ingress): check `access.log` and `error.log` for real traffic —
        zero sustained `5xx` (`500/502/503/504`), no abnormal `499` spikes, no
        `Permission denied` / `worker_connections` / `nofile` / upstream reset
        errors; verify real business API latency (e.g. `/api/state`,
        `/api/cli-agents`, `/api/events`, large-body `POST` uploads/webhooks),
        not just `/health`.
     2. **Long-lived connections & device stability**: verify WebSocket / DCP
        (`/dcp/v1/connect`, `/api/cli-agents/stream`) and SSE (`/api/events`)
        are not stuck in rapid disconnect/reconnect loops, and paired devices
        stay online and finish session sync cleanly.
     3. **Service & ingress error logs**: inspect `service.log`, `edge.log`,
        `ingress-error.log`, `serve.err`, and `journalctl` / launchd logs over
        the observation window; never dismiss recurring `failed (internal)`,
        `failed (busy)` storms, `timeout`, or `Permission denied` errors as
        "better than before".
     4. **Database health, locks, and timeouts**: check `pg_stat_activity`
        (connection count, active query count, long transactions, advisory/row
        lock pileups) and PG logs for `statement_timeout` /
        `transaction_timeout` errors. After any `pg_restore` or bulk import,
        **always run `ANALYZE`** on every restored database so query statistics
        are populated before traffic lands.
     5. **Host resource headroom & runtime limits**: check CPU utilization,
        `load average` vs actual vCPU count, available memory/swap trend, disk
        usage, `LimitNOFILE` / `worker_rlimit_nofile`, and writable
        `*_temp_path` directories for non-root Nginx workers.
     6. **Stop-bleeding obligation**: if any core metric degrades or errors
        appear during observation, the releasing agent **must immediately
        diagnose and fix or roll back to restore production**, then re-verify
        recovery — never hand off a broken production service or walk away.
     Record the observed numbers for every category above in
     `docs/verification/<topic>.md`.

   **发布后线上核心指标观测铁律**：`/health=200` 绝不等于上线成功。每次 Core / 网关 / 数据库发布或切流后，负责发布的 Agent 必须盯住真实线上流量持续观测 **3–5 分钟**（跨机/迁库/架构变更不少于 5 分钟），逐项核验入口与业务请求状态码及真实耗时（不能只测 `/health`）、WS/DCP/SSE 长连接与设备在线稳定性、`service.log`/`edge.log`/`ingress-error.log` 及系统日志错误净度、PG 连接/锁等待/`statement_timeout`/`transaction_timeout`（`pg_restore` 后必须执行 `ANALYZE`）、主机 CPU/`load average`/内存/磁盘/`nofile`/非 root Nginx 临时目录权限；**未全部确认平稳前严禁宣称成功、严禁合入 `main`、严禁结束任务**。一旦发现 5xx、持续超时、高负载雪崩、设备掉线循环或日志持续报错，必须立即止血（热修或回滚并复验恢复），绝不允许发布完有线上问题就不管。
3. **Every client the change touches.** Web UI code (`src/personal/`) is shared
   by Web (loaded live from Core), Windows (bundled into `resources/client-ui` and
   served locally by `installLocalUi`, overriding Core's static assets), and
   Android (bundled into `assets/workspace/` and served exclusively from the APK
   by `WorkspaceScreen.kt`). macOS and iOS are native SwiftUI in `apps/apple`:
   when a UI behaviour changes, update its Apple equivalent in the same task. During release
   preparation, use `ssh mac-air` for Apple builds and tests. Copy sources into a
   fresh temporary directory there, convert CRLF to LF (a Windows checkout
   breaks bash scripts), and never touch the user's existing checkouts.
   Release builds reuse a dedicated persistent checkout on the Mac (e.g.
   `~/nexbot-release`, separate from the user's own checkouts; the Mac reaches
   GitHub directly): update it to the pushed commit with `git fetch --depth 1 origin <sha>`
   and `git checkout --force <sha>` (keeping untracked caches such as `node_modules`,
   `apps/apple/build/native`, `apps/apple/build/cache`, `apps/apple/Shared/Fonts`,
   and `apps/mac-computer/.build` intact, or passing persistent `DERIVED_DATA_PATH`,
   `NEXBOT_APPLE_CACHE_DIR`, `NEXBOT_FONT_CACHE_DIR`, `NEXBOT_MAC_COMPUTER_BUILD_DIR`,
   and `NEX_HERDR_CORE_ARCHIVE_DIR`). Run `corepack pnpm install --frozen-lockfile --prefer-offline`
   and `node scripts/build-nexbot-icons.mjs` (the icon files are generated, not tracked;
   `release-preview.sh` also fetches and SHA-256-verifies MiSans and Inter with
   `scripts/fetch-apple-fonts.mjs`). Only when `RENDER_TESTS=true` (or
   `BUILD_IOS_SIMULATOR=true`) is a dedicated simulator needed: create one with
   `xcrun simctl create`, pass it as `SIM_ID`, and delete the simulator afterwards
   so the user's booted simulator is never used.
4. **Packages.** Ship only the platforms affected by the changes since the last
   release, unless the user explicitly asks for all four client platforms or a
   specific subset:
   - `server/core-rust/` only: deploy Rust Core alone (no client rebuilds).
   - `server/personal-os/cli-agents-node/` or desktop runtime: rebuild Windows
     and Mac (deploy Rust Core only if `server/core-rust/` also changed).
   - `src/personal/` or `shared/`: deploy Web UI to Rust Core
     (`/srv/nexbot-rust/ui`) and rebuild **Windows and Android** (both serve
     bundled Web UI assets rather than loading live from Core; only plain
     browser Web updates from Core alone).
   - `apps/apple/` or `apps/mac-computer/`: rebuild Mac and iOS.
   - `electron/` or `apps/windows-computer-preview/`: rebuild Windows; `android/`
     (Kotlin/resources/manifest): rebuild Android.
   Run local builds (Core, Windows, Android) and the Mac Air SSH
   build in parallel when building multiple targets. Build every shipped artifact
   from the pushed commit:
   Windows `pnpm package:client:win` (pass `NEXBOT_REUSE_UI=1` after `build:core`
   on the same commit to reuse `dist-personal/server/ui`); Android
   `./gradlew :app:assembleDebug`
   in `android/` (reuses the Gradle daemon and configuration cache; JDK 17, Android
   SDK 36, the machine's debug key, so updates only install over builds signed with
   it); Mac/iOS `apps/apple/scripts/release-preview.sh`
   on the Mac (skips render tests, `Testing` project generation, and the unused iOS
   Simulator Debug build unless `RENDER_TESTS=true` or `BUILD_IOS_SIMULATOR=true`;
   defaults to `MAC_ARCHS=arm64` to match `mac-arm64.dmg`; supports
   `PARALLEL_XCODEBUILD=true` when RAM allows). For formal signing/TestFlight,
   `apps/apple/scripts/release-signed.sh` automatically selects `/Applications/Xcode.app`
   when the active iOS SDK is below 26 (App Store Connect requires iOS 26+ SDK) and
   `DEVELOPER_DIR` is unset. When invoking Node `fetch` scripts (such as
   `fetch-apple-fonts.mjs`) over a local proxy in non-interactive SSH on the Mac,
   also set `NODE_USE_ENV_PROXY=1`. Clients update by comparing
   version numbers, so bump the version (`electron-builder.client.yml`,
   `android/app/build.gradle.kts`, `apps/apple/project.yml`) for every platform you
   ship, and never replace the bytes of an already published version or asset name.
   Check each exact artifact, not only the source: Windows with
   `node scripts/smoke-shell-login.mjs --exe=<exe>`, Android's version and
   `apksigner` (same certificate as the published build), Mac/iOS version, signature
   and bundle contents.

   默认按变更范围按需打包与发布（注意：只有纯浏览器 Web 会在线加载 Core 的 UI，Windows 与 Android 均默认读取安装包内内置的 UI 副本；因此只要改动 `src/personal/` 或 `shared/`，必须同步更新 Rust Core 的 `/srv/nexbot-rust/ui` 并重打 Windows 与 Android；仅改 `server/core-rust/` 时只部署 Rust Core 即可，仅改 `cli-agents-node/` 时重打 Windows/Mac 客户端）。如用户明确指定全量四端或特定平台，则按用户要求执行。未重发的平台保留其最新已验证版本。
5. **Publish.** Create a GitHub pre-release tagged `nexbot-v<windows>-preview.N`
   (or `nexbot-apple-v<version>-preview.N` only when the user explicitly requests
   an Apple-only release) at the build commit, with a
   Chinese title and notes (platform/version table, install notes, what was and
   was not verified), the installers, `SHA256SUMS.txt` and `SOURCE_COMMIT.txt`.
   Check uploaded sizes and digests against the local files. Then mirror to OSS
   and update the in-app update manifest with `scripts/publish-client-update.mjs`
   using the `OSS_*` credentials (e.g. sourced from `/srv/nexbot-rust/cfg/edge-secrets.json`
   on the Rust Core host, `--dry-run` first; see
   [`docs/verification/client-updates.md`](docs/verification/client-updates.md)).
   Keep the previous manifest privately for rollback. Then verify the result: GitHub
   asset digests match the local files; `/api/client/update?platform=<p>&version=<old>`
   offers the new version (`core-edge` re-reads `nexbot/releases/manifest.json`
   from OSS every five minutes) while the
   current version gets none; downloading each offered installer matches the
   manifest size and SHA-256. A finished background command is not success: read
   its result before moving on.
6. **README, homepage and records.** Every release must update both the README
   and the public website homepage together. Keep each platform's displayed
   version, download entry, release link and installation note consistent with
   its latest published installer; platforms not rebuilt retain their latest
   verified release. The homepage must consume the shared download manifest for
   every published platform, including Mac and iPhone, rather than link to source
   build instructions. Verify the deployed homepage's actual download links and
   versions against the published files; updating only the README or only the
   release page is incomplete. Add a `docs/verification/<topic>.md` record with
   the evidence and limits, and link it from `docs/verification/README.md`.

   只要有发版，README 和网站主页必须一起更新，并核对线上实际版本号与下载链接；
   不能只更新发布页或其中一处。未重发的平台保留其最新已验证版本。

## Product UI copy

Keep product screens concise. Do not add explanatory paragraphs, implementation
notes, permission tutorials or redundant subtitles unless the user requests them.
Use labels, actual status, necessary errors and direct controls. Device login
starts local control automatically and keeps it for the whole login; there is no
pause (user decision, 2026-12-06). Logging out stops it.
