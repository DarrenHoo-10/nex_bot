// Native multi-agent collaboration skill (`nexbot-team`) generator, installer,
// and legacy `nex-open` managed-skill cleaner.
import { lstatSync, unlinkSync } from "node:fs";
import path from "node:path";
import {
  MAX_SMALL_FILE_BYTES,
  atomicWriteExclusive,
  claimInstallationLease,
  ensureSafeSubdirs,
  isActiveLease,
  isOwnedSafePosixStat,
  isTrustedUserConfigDir,
  readSafeExistingFile,
  releaseInstallationLease,
  removeEmptyCreatedDirs,
} from "./native-nex-fs.ts";

/** Unique skill name to avoid colliding with user global `nex` skills or `nex-cli` plugins. */
export const NATIVE_SKILL_NAME = "nexbot-team";
export const NATIVE_SKILL_MARKER = "NexBot managed native-nex skill";
export const LEGACY_NEX_OPEN_MARKER = "NexBot managed nex-open launcher";

const NATIVE_SKILL_COMMENT = `<!-- ${NATIVE_SKILL_MARKER} -->`;
const LEGACY_NEX_OPEN_COMMENT = `<!-- ${LEGACY_NEX_OPEN_MARKER} -->`;

/** Renders the concise native-session collaboration skill (team commands only). */
export function renderNativeTeamSkill(platform: NodeJS.Platform): string {
  const windows = platform === "win32";
  const cli = windows ? '& "$HOME\\.nexbot\\bin\\nex.cmd"' : "~/.nexbot/bin/nex";
  const shellNote = windows
    ? "PowerShell 用 `& \"$HOME\\.nexbot\\bin\\nex.cmd\"`（Git Bash 用 `~/.nexbot/bin/nex`）"
    : "命令行用 `~/.nexbot/bin/nex`";
  return `---
name: ${NATIVE_SKILL_NAME}
description: NexBot 原生会话多 Agent 协作（团队派发、评审与跨设备工人；仅开放 team 命令，不含 secret/todo/memory/kb）。
---
${NATIVE_SKILL_COMMENT}

# NexBot 原生多 Agent 协作（\`${NATIVE_SKILL_NAME}\`）

仅在**原生终端/IDE 会话**（未设置 \`NEX_SESSION\`）中用于多 Agent 协作。若已在 NexBot 托管会话内（\`NEX_SESSION\` 已设置），**不要**使用本原生通道，直接使用会话内置 \`nex\` / \`nex_*\`（\`nexbot_cli\`）。

## 调用方式与范围
- ${shellNote}；**Codex 优先使用 \`nexbot_native\` MCP 工具**（\`nex_guide\` / \`nex_start\` / \`nex_send\` / \`nex_inbox\` / \`nex_devices\` / \`nex_board\` 等），避免默认沙箱拦截本地管道/HTTP。
- **仅开放团队协作命令**：\`guide\`、\`agents\`、\`models\`、\`devices\`、\`wake\`、\`start\`、\`status\`、\`pool\`、\`park\`、\`inbox\`、\`send\`、\`reply\`、\`approve\`、\`read\`、\`stop\`、\`decide\`、\`done\`、\`board\`。\`secret\` / \`todo\` / \`memory\` / \`kb\` 等非协作工具不在原生范围。

## 协作规则
首次派活时用 \`--run-title\`（MCP 的 \`runTitle\`）为整场协作起一个简短、具体的名字。每个工人的任务另用 \`--title\` 指定。

1. **先查指南**：发起协作前先运行 \`${cli} guide\`（或 \`nex_guide\`），严格遵守用户协作开关与模式（关闭时不派活；手动模式仅在用户提出协作后派活）。
2. **工人禁止嵌套**：协作工人不得再派发子工人或直接调用 \`claude\`/\`codex\`/\`agy\` 绕过协作。
3. **选模与重用工人**：传 \`--model\` 前先查 \`${cli} agents\` / \`${cli} models <agent>\`；任务正文写入 \`.nex-team/\` 再用 \`--file\`（MCP 直接传 \`body\`）。实现任务自动送审用 \`--review <agent> [--review-model <模型>] [--review-effort <强度>] [--review-rounds <1–5>]\`，默认 3 轮。满轮或无法审查时运行 \`nex decide <实现者> accept|extend|cancel --assignment <通知中的编号>\`。每关最多 extend 两次，可加 \`--review <agent> [--review-model <模型>] [--review-effort <强度>]\` 换人审当前版本。
   - 同一协作内先按任务目标、模块和最近汇报判断能否复用。信息不足时查一次 \`${cli} status\`。相关后续工作优先用 \`${cli} send <工人>\`（\`nex_send\`）交给角色、设备、目录和模型合适的已汇报工人。全部验收后再用 \`${cli} done --file .nex-team/summary.md\`（\`nex_done\`）收尾。
   - 工作独立、需要并行或隔离、没有合适人选时再用 \`${cli} start <agent>\`（\`nex_start\`）新建。独立审查不能交给原实现者，自动审查由调度器安排。
   - 新派工前可用 \`${cli} status --pool\` 或 \`${cli} pool list --area groups/api --role 实现\`（\`nex_pool\`）查本主会话的候选。给 \`start\` 加 \`--role 实现 --area groups/api\` 标明角色和模块，跨场匹配要求角色相同且非空，\`--reuse auto\` 自动匹配，\`--reuse W03\` 只恢复指定候选，\`--reuse never\` 使用全新上下文。
   - \`${cli} park codex-2\`（\`nex_park\`）释放已交付且无待办的工人名额，保留候选资格。\`stop\` 终止并取消资格。\`${cli} pool remove W03\` 移出候选，保留历史。
4. **跨设备派发**：先运行 \`${cli} devices\` 查看同账号在线/休眠设备 ID/唯一名称与可用引擎（休眠云电脑可先 \`${cli} wake <设备>\` 唤醒再查 \`${cli} agents --device <设备>\`，也可直接 \`${cli} start <agent> --device <设备> --cwd "<目标目录>" --run-title "<协作名>" --title "<工人任务>" --file .nex-team/plan.md\` 按需唤醒并派发；\`~/...\` 需加引号）。远端工人看不到本机文件，任务说明需写全，**不得自动执行 \`git pull\`**（仅在用户明确要求时拉取）。
5. **高危操作须用户确认**：未经用户明确批准，不得要求工人执行 \`git push\`、合并主分支、删分支、部署生产、发包、付款或对外发消息。
6. **回报与收件箱**：派活或发消息后立即结束本轮，不要轮询 \`status\`。原生会话**不保证自动推送或唤醒**：Claude/Codex 启用钩子时会在用户下一轮自动附带未读汇报；**无原生 prompt hook 的工具（如 AGY / ZCode）或钩子未生效时，在后续轮次开始先运行 \`${cli} inbox\` 查看未读汇报**。
7. **共享团队板（可选）**：协作进行中可用 \`${cli} board read\` / \`${cli} board post --kind decision|finding|task|blocker --text "..."\`（或 \`nex_board\`）与当前工人共享决策、发现、任务与阻塞；修改/认领/续期/结项/删除用 \`update\` / \`claim\` / \`renew\` / \`resolve\` / \`delete\`（传条目 ID 与 \`--version\`）。条目为可丢失辅助状态，仅供参考，不能替代任务、授权或汇报。
`;
}

/** Installs `<rootDir>/skills/nexbot-team/SKILL.md` only when `rootDir` is an existing
 * trusted personal config root and never overwrites user-owned files without our marker. */
export function installNativeSkill(options: {
  rootDir: string;
  home: string;
  platform: NodeJS.Platform;
}): (() => void) | undefined {
  const { rootDir, home, platform } = options;
  if (!isTrustedUserConfigDir(rootDir, home)) return;

  const text = renderNativeTeamSkill(platform);
  const ensured = ensureSafeSubdirs(rootDir, ["skills", NATIVE_SKILL_NAME]);
  if (!ensured.ok) return;

  const file = path.join(ensured.dir, "SKILL.md");
  const read = readSafeExistingFile(file, MAX_SMALL_FILE_BYTES);
  if (read.status === "unsafe") {
    removeEmptyCreatedDirs(ensured.createdDirs);
    return;
  }

  if (read.status === "ok") {
    if (read.content !== text) {
      if (!read.content.includes(NATIVE_SKILL_COMMENT)) {
        removeEmptyCreatedDirs(ensured.createdDirs);
        return;
      }
      atomicWriteExclusive(file, text, 0o600);
    }
  } else {
    atomicWriteExclusive(file, text, 0o600);
  }

  let installed: ReturnType<typeof lstatSync>;
  try {
    installed = lstatSync(file);
    if (installed.isSymbolicLink() || !installed.isFile() || !isOwnedSafePosixStat(installed)) return;
  } catch {
    return;
  }

  const leaseKey = `skill:${file}`;
  const lease = claimInstallationLease(leaseKey, platform);
  const createdDirs = ensured.createdDirs;
  let cleaned = false;

  return () => {
    if (cleaned) return;
    cleaned = true;
    if (!isActiveLease(leaseKey, lease, platform)) return;
    releaseInstallationLease(leaseKey, lease, platform);
    try {
      if (!isTrustedUserConfigDir(rootDir, home)) return;
      const current = readSafeExistingFile(file, MAX_SMALL_FILE_BYTES);
      if (
        current.status === "ok" &&
        current.stat.dev === installed.dev &&
        current.stat.ino === installed.ino &&
        current.stat.size === installed.size &&
        current.content === text
      ) {
        unlinkSync(file);
        removeEmptyCreatedDirs(createdDirs.length > 0 ? createdDirs : [ensured.dir]);
      }
    } catch {
      // Already removed or no longer accessible.
    }
  };
}

/** Removes any stale NexBot-managed `nex-open` skill left by earlier releases without
 * touching user-owned files or following symlinks. */
export function removeStaleNexOpenSkill(options: { rootDir: string; home: string }): void {
  const { rootDir, home } = options;
  if (!isTrustedUserConfigDir(rootDir, home)) return;
  const skillsDir = path.join(path.resolve(rootDir), "skills");
  const nexOpenDir = path.join(skillsDir, "nex-open");
  const file = path.join(nexOpenDir, "SKILL.md");

  try {
    for (const dir of [skillsDir, nexOpenDir]) {
      const st = lstatSync(dir);
      if (st.isSymbolicLink() || !st.isDirectory() || !isOwnedSafePosixStat(st)) return;
    }
  } catch {
    return;
  }

  const read = readSafeExistingFile(file, MAX_SMALL_FILE_BYTES);
  if (read.status !== "ok") return;
  if (!read.content.includes(LEGACY_NEX_OPEN_COMMENT)) return;
  try {
    unlinkSync(file);
    removeEmptyCreatedDirs([nexOpenDir]);
  } catch {
    // Best effort.
  }
}
