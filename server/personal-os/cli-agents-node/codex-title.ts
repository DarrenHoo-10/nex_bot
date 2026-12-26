import { stripLeadingMemoryContext } from "../../../shared/cli-agents.ts";
import { privateCliImageLinks, stripLocalCliMediaHints } from "../../../shared/cli-images.ts";
import { revisedUserText } from "./regeneration.ts";

const LEGACY_NAME = "NexAgent 新会话";
const INJECTED = /^\s*(<environment_context>|<user_instructions>|<user_shell_command>|<turn_aborted>|<permissions instructions>|# AGENTS\.md|<INSTRUCTIONS>)/;

export function emptyCodexTitle(id: string): string {
  return `${LEGACY_NAME} · ${id.slice(-8)}`;
}

export interface CodexPrompt {
  title: string;
  /** Exact name the old 60-character extraction would have saved for this prompt. */
  legacyMemoryName?: string;
}

export interface CodexRename {
  expected: string;
  title: string;
}

export function isNexAgentCodexTitle(id: string, name: unknown, prompt?: CodexPrompt): boolean {
  return name === LEGACY_NAME || name === emptyCodexTitle(id) || (!!prompt?.legacyMemoryName && name === prompt.legacyMemoryName);
}

function shortTitle(raw: string): string | undefined {
  const text = privateCliImageLinks(stripLocalCliMediaHints(raw)).replace(/!\[([^\]\n]*)\]\(\/api\/cli-agents\/images\/[\w-]+\)/g, (_, filename: string) => filename || "图片");
  return Array.from(text.replace(/\s+/g, " ").trim()).slice(0, 60).join("") || undefined;
}

export function codexPrompt(raw?: string): CodexPrompt | undefined {
  if (!raw) return undefined;
  const original = revisedUserText(raw);
  // Strip the complete envelope before clipping, while the user's words are still available.
  const body = stripLeadingMemoryContext(original);
  if (!body || INJECTED.test(body)) return undefined;
  const title = shortTitle(body);
  if (!title) return undefined;
  const legacyMemoryName = body !== original && original.trimStart().startsWith("<nexbot-memory-context>") ? shortTitle(original) : undefined;
  return legacyMemoryName ? { title, legacyMemoryName } : { title };
}
