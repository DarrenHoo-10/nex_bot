// What a change looks like: a dispatch that touches the interface asks the session for a picture before and after, and
// Core copies them from the session's computer onto the collaboration card. The pictures belong to the dispatch.
import { MAX_SEND_TEXT, utf8ByteLength } from "../../../shared/cli-agents.ts";
import { CLI_IMAGE_MAX_BYTES, CLI_IMAGE_PREFIX, cliImageMime } from "../../../shared/cli-images.ts";
import { imageDimensions } from "../../../shared/provider-icon.ts";
import type { BotCollaborationShot, BotCollaborationShots } from "../../../shared/bot-collaboration.ts";

export const SHOTS_MAX = 3;
const NAME_MAX = 20, PATH_MAX = 1024, COLLECT_MS = 25_000;
const FENCE = /(?:^|\n)[ \t]*```nex-shots[ \t]*\n([\s\S]*?)\n[ \t]*```[ \t]*(?=\n|$)/g;

/** Migration 141. The pictures of a dispatch that is deleted, or replaced by a later round, are swept like unsent uploads. */
export const dispatchShotsSchema = `
ALTER TABLE bot_cli_dispatches ADD COLUMN shots_json TEXT CHECK (shots_json IS NULL OR json_valid(shots_json));
CREATE TRIGGER bot_dispatch_shots_removed AFTER DELETE ON bot_cli_dispatches WHEN OLD.shots_json IS NOT NULL BEGIN
  UPDATE cli_agent_images SET published=0 WHERE id IN (
    SELECT json_extract(value,'$.before.id') FROM json_each(OLD.shots_json) UNION SELECT json_extract(value,'$.after.id') FROM json_each(OLD.shots_json));
END;
CREATE TRIGGER bot_dispatch_shots_replaced AFTER UPDATE OF shots_json ON bot_cli_dispatches WHEN OLD.shots_json IS NOT NULL BEGIN
  UPDATE cli_agent_images SET published=0 WHERE id IN (
    SELECT json_extract(value,'$.before.id') FROM json_each(OLD.shots_json) UNION SELECT json_extract(value,'$.after.id') FROM json_each(OLD.shots_json))
    AND id NOT IN (
    SELECT coalesce(json_extract(value,'$.before.id'),'') FROM json_each(coalesce(NEW.shots_json,'[]')) UNION SELECT coalesce(json_extract(value,'$.after.id'),'') FROM json_each(coalesce(NEW.shots_json,'[]')));
END;
`;

const VISUAL = /界面|页面|样式|布局|配色|按钮|图标|弹窗|菜单|导航|侧栏|卡片|动画|深色|浅色|首页|前端|视觉|排版|改版|设计稿|\b(?:ui|ux|css|scss|tailwind|swiftui|frontend|front-end|layout|dark mode)\b/i;
/** The Bot says whether there is something to see; when it does not, the words of the task do. */
export const wantsShots = (flag: unknown, title: string, text: string): boolean => typeof flag === "boolean" ? flag : VISUAL.test(`${title}\n${text}`);

export const SHOTS_REQUEST = `

【画面】这次会改到用户看得见的地方，请让用户直接看到改成什么样：
1. 动手前截一张「之前」，改完在同一处、同样大小截一张「现在」。全新的页面只截「现在」。
2. 存成 PNG，放在仓库外的临时目录，不要提交。最多 ${SHOTS_MAX} 处，挑变化最大的。
3. 最后一条回复的末尾原样附上这一段，路径用绝对路径：
\`\`\`nex-shots
[{"name":"首页","before":"/tmp/shots/home-before.png","after":"/tmp/shots/home-after.png"}]
\`\`\`
由别人实现时，让实现的人截好把路径交给你。项目规则不允许运行，或者没有能截图的环境，就用一句话写明原因，不要为此安装东西。`;
/** Added to a later prompt of work that already showed pictures. */
export const SHOTS_AGAIN = "\n\n【画面】界面有变化就重新截「现在」，仍用 nex-shots 那段附在最后。";

/** Seeing the result is a bonus: a prompt near the limit goes out without it, leaving room for the sender line and media tickets. */
export const askForShots = (prompt: string, request: string): string => utf8ByteLength(prompt + request) + 4096 <= MAX_SEND_TEXT ? prompt + request : prompt;

interface ShotPaths { name: string; before?: string; after?: string }
/** Takes the picture list out of the session's reply: it is for Core, not for reading. */
export function splitShots(reply: string): { text: string; entries: ShotPaths[] } {
  const blocks = [...reply.matchAll(FENCE)];
  if (!blocks.length) return { text: reply, entries: [] };
  let parsed: unknown;
  try { parsed = JSON.parse(blocks.at(-1)![1]); } catch { return { text: reply, entries: [] }; }
  const path = (value: unknown) => typeof value === "string" && value.trim() && value.length <= PATH_MAX ? value.trim() : undefined;
  const entries = (Array.isArray(parsed) ? parsed : []).flatMap((value): ShotPaths[] => {
    const item = value && typeof value === "object" ? value as Record<string, unknown> : {};
    const before = path(item.before), after = path(item.after);
    const name = typeof item.name === "string" ? Array.from(item.name.replace(/\s+/g, " ").trim()).slice(0, NAME_MAX).join("") : "";
    return after || before ? [{ name: name || "界面", ...(before && { before }), ...(after && { after }) }] : [];
  });
  const unique = [...new Map(entries.map((entry) => [entry.name, entry])).values()].slice(0, SHOTS_MAX);
  return { text: reply.replace(FENCE, "").trim(), entries: unique };
}

export interface ShotSource {
  read(path: string, maxBytes: number): Promise<{ data: string; truncated: boolean }>;
  store(bytes: Buffer): Promise<{ path: string }>;
}
/** Copies the listed pictures. One that cannot be read is counted, never a reason to hold the result back. */
export async function collectShots(entries: readonly ShotPaths[], source: ShotSource, at: number, clock: () => number = Date.now): Promise<{ shots: StoredShots[]; missed: number }> {
  const until = clock() + COLLECT_MS, shots: StoredShots[] = [];
  let missed = 0;
  const one = async (path: string | undefined): Promise<BotCollaborationShot | undefined> => {
    if (!path) return undefined;
    try {
      if (clock() > until) throw new Error("timeout");
      const read = await source.read(path, CLI_IMAGE_MAX_BYTES), bytes = Buffer.from(read.data, "base64"), mime = read.truncated ? undefined : cliImageMime(bytes);
      const size = mime && imageDimensions(bytes, mime);
      if (!size || !size.width || !size.height) throw new Error("not an image");
      return { id: (await source.store(bytes)).path.slice(CLI_IMAGE_PREFIX.length), width: size.width, height: size.height };
    } catch { missed += 1; return undefined; }
  };
  for (const entry of entries) {
    const before = await one(entry.before), after = await one(entry.after);
    if (before || after) shots.push({ name: entry.name, ...(before && { before }), ...(after && { after }), at });
  }
  return { shots, missed };
}

/** `at` is when the prompt of the turn that took the pictures went out (`sent_at`): it tells one round from the next,
 * a rework as well as a follow-up after the user's answer. */
export type StoredShots = Omit<BotCollaborationShots, "outdated"> & { at: number };
export function storedShots(raw: unknown): StoredShots[] {
  if (typeof raw !== "string" || !raw) return [];
  try { return JSON.parse(raw) as StoredShots[]; } catch { return []; }
}
/** A rework usually takes only a new 「现在」: 「之前」 stays the one from before any of the work. */
export function mergeShots(earlier: readonly StoredShots[], taken: readonly StoredShots[]): StoredShots[] {
  if (!taken.length) return [...earlier];
  const known = new Map(earlier.map((shot) => [shot.name, shot]));
  const now = taken.map((shot): StoredShots => {
    const old = known.get(shot.name);
    known.delete(shot.name);
    const before = old?.before ?? shot.before, after = shot.after ?? old?.after;
    return { name: shot.name, ...(before && { before }), ...(after && { after }), at: shot.after ? shot.at : old?.at ?? shot.at };
  });
  return [...now, ...known.values()].slice(0, SHOTS_MAX);
}
export const shotIds = (shots: readonly StoredShots[]) => shots.flatMap((shot) => [shot.before?.id, shot.after?.id]).filter((id): id is string => !!id);
/** For the card. Pictures from an earlier round say so instead of passing for the latest result. */
export function shotsView(raw: unknown, sentAt: number): { shots?: BotCollaborationShots[] } {
  const shots = storedShots(raw).map(({ at, ...shot }): BotCollaborationShots => ({ ...shot, ...(at < sentAt && { outdated: true }) }));
  return shots.length ? { shots } : {};
}
