import { stripLeadingMemoryContext, summarizeUserMessage } from "../../../shared/cli-agents.ts";
import { privateCliImageLinks, stripLocalCliMediaHints } from "../../../shared/cli-images.ts";
import { isTeamPointerLine, stripTeamMessageFraming } from "../../../shared/cli-team.ts";
import { revisedUserText } from "./regeneration.ts";

const TITLE_CHARS = 60;
const ATTACHMENT_LINE = /^\s*(?:本地(?:图片|视频)|附件(?:视频|图片|文件)?|图片|视频|文件)[：:]\s*\S.*$/;
const STANDALONE_PATH_LINE = /^\s*(?:(?:[A-Za-z]:\\|\/(?:Users|home|tmp|var|private|mnt|opt|etc|Volumes)\/|~\/|\.{1,2}[\\/])\S+)\s*$/;
const MARKDOWN_IMAGE = /!\[([^\]\n]*)\]\((?:\/api\/cli-agents\/images\/[\w-]+|[^)\n]+)\)/g;
const TEAM_ENVELOPE_RE = /^\s*<!--\s*nexagent-team:([\s\S]*?)-->/;

/** Extracts the task title from a `<!-- nexagent-team:{...} -->` envelope when present. */
export function teamEnvelopeTitle(raw: string): string | undefined {
  const match = TEAM_ENVELOPE_RE.exec(raw);
  if (!match) return undefined;
  try {
    const parsed = JSON.parse(match[1].trim()) as Record<string, unknown>;
    const title = typeof parsed.taskTitle === "string" && parsed.taskTitle.trim()
      ? parsed.taskTitle.trim()
      : typeof parsed.subtitle === "string" && parsed.subtitle.trim()
        ? parsed.subtitle.trim()
        : "";
    return title ? Array.from(title.replace(/\s+/g, " ")).slice(0, TITLE_CHARS).join("") : undefined;
  } catch {
    return undefined;
  }
}

/** Extracts a concise, clean fallback title from the first user prompt.
 * Strips memory envelopes, team framing, and attachment/media path hints; returns "" when nothing remains. */
export function firstUserPromptTitle(raw?: string): string {
  if (!raw) return "";
  const original = revisedUserText(raw);
  const withoutMemory = stripLeadingMemoryContext(original);
  if (!withoutMemory.trim() || isTeamPointerLine(withoutMemory)) return "";
  const teamTitle = teamEnvelopeTitle(withoutMemory);
  if (teamTitle) return teamTitle;
  const withoutTeam = stripTeamMessageFraming(withoutMemory);
  if (!withoutTeam.trim() || isTeamPointerLine(withoutTeam)) return "";
  const withoutMediaHints = privateCliImageLinks(stripLocalCliMediaHints(withoutTeam));
  const lines = withoutMediaHints
    .replace(/\r\n?/g, "\n")
    .split("\n")
    .filter((line) => !ATTACHMENT_LINE.test(line));
  const nonPathLines = lines.filter((line) => !STANDALONE_PATH_LINE.test(line));
  const body = (nonPathLines.some((line) => line.trim()) ? nonPathLines : []).join("\n");
  const withoutImages = body.replace(MARKDOWN_IMAGE, " ").trim();
  const summarized = summarizeUserMessage(withoutImages).replace(/\s+/g, " ").trim();
  if (!summarized || isTeamPointerLine(summarized)) return "";
  return Array.from(summarized).slice(0, TITLE_CHARS).join("");
}
