import { isImagePart, tokens } from './token-estimate.ts';
import { looksSecret } from '../../shared/secrets.ts';
import type { ProjectedItem } from './context-tools.ts';

/** Maximum tokens kept in `conversation_episodes.brief`. */
export const BRIEF_TOKENS = 300;
/** Abort streaming handover if no new data arrives for 90 seconds. */
export const HANDOVER_IDLE_TIMEOUT_MS = 90_000;
/** Soft total timeout for foreground handover generation (3 minutes); extends to 5 minutes once body text is streaming. */
export const HANDOVER_FOREGROUND_TIMEOUT_MS = 3 * 60_000;
/** Hard total timeout for foreground handover generation when body text is already streaming (5 minutes). */
export const HANDOVER_FOREGROUND_EXTENDED_TIMEOUT_MS = 5 * 60_000;
/** Total timeout for background handover generation (10 minutes). */
export const HANDOVER_BACKGROUND_TIMEOUT_MS = 10 * 60_000;
/** Minimum calibrated new tokens since the previous handover to pre-generate in the background or write in the foreground. */
export const HANDOVER_PREPARE_NEW_TOKENS = 8_000;
/** Only pre-generate background handovers for conversations active within the last 3 days. */
export const HANDOVER_PREPARE_MAX_AGE_MS = 3 * 24 * 60 * 60_000;
/** Minimum remaining output headroom required before handover writing collapses/trims context. */
export const HANDOVER_MIN_OUTPUT_RESERVE_CAP = 32_000;
/** Gap after which a prepared handover swaps in if it saves >50% and >=30k calibrated tokens. */
export const HANDOVER_SWAP_SHORT_GAP_MS = 60 * 60_000;
/** Gap after which a prepared handover always swaps in as a new episode. */
export const HANDOVER_SWAP_LONG_GAP_MS = 6 * 60 * 60_000;
/** Minimum calibrated token saving required for the 1-hour swap rule. */
export const HANDOVER_SWAP_MIN_SAVING_TOKENS = 30_000;
/** Number of latest complete turns retained alongside a handover (bounded by tailBudgetFor). */
export const HANDOVER_RETAINED_TURNS = 2;

/**
 * Minimum output space needed to write a handover without collapsing the conversation prefix:
 * `min(maxOutputTokens, 32000, floor(contextWindow * 0.15))`, bounded below by 256.
 * Prevents huge configured maxOutputTokens (e.g. 128k) from needlessly invalidating prompt cache.
 */
export function handoverMinOutputReserve(contextWindow: number, maxOutputTokens: number): number {
  const cap = Math.min(HANDOVER_MIN_OUTPUT_RESERVE_CAP, Math.floor(contextWindow * 0.15));
  return Math.max(256, Math.min(maxOutputTokens, cap));
}

export type HandoverReasoning = 'off' | 'low' | 'medium' | 'high' | 'xhigh' | 'max';

/**
 * Selects the reasoning effort for handover generation:
 * - Background (`maintain = true`): always matches the conversation's reasoning setting.
 * - Foreground (`maintain = false`) on Anthropic: matches the conversation's reasoning setting so prompt cache stays valid.
 * - Foreground (`maintain = false`) on OpenAI-compatible providers: lowers reasoning to `'low'` unless already `'off'` / unset.
 */
export function handoverReasoning(
  provider: string,
  reasoning: HandoverReasoning | undefined,
  maintain: boolean,
): Exclude<HandoverReasoning, 'off'> | undefined {
  if (!reasoning || reasoning === 'off') return undefined;
  if (!maintain && provider !== 'anthropic') return 'low';
  return reasoning;
}

export const HANDOVER_INSTRUCTION = `上面是你和主人到目前为止的对话。请把后面继续干活需要的东西写成交接说明，写给接手的你自己。之后你只能看到这份说明、工作笔记里的“要求”和最近的几轮对话，其余要用 entry 引用去查。不执行工具，不回答旧请求，不推断授权。
按下面几节写，每节用 \`## \` 开头，没有内容的节省略：
\`## 标题\`：一行，概括这段对话。
\`## 要求\`：只写以后还要遵守的要求、做事方式和明确不许做的事，逐条写，不合并，不弱化。工作笔记的“要求”里已有的不用再写，只写漏掉的。写之前把对话从头过一遍，找出主人所有的限制和叫停，包括旧笔记和读到的记忆里记着的，没有被主人推翻的都写上。一次性的任务不算，没办完的写进“没做完”，办完的写进“做过”；只对当前这件事有效的限制，写进“没做完”对应条目里。
\`## 已定\`：已经定下来的事和原因；被推翻的只写最后结论，注明改过。
\`## 没做完\`：没做完的、答应过的、等主人决定的，写清卡在哪。
\`## 做过\`：做过的操作和结果，每条开头写［成功］［失败］或［不确定］；失败的写原因，免得重做。
\`## 确切信息\`：之后会用到的路径、编号、版本、数字、名字，原样照抄。工具返回里写明的前提和限制也写在这里（什么情况下才能做、要先征得谁同意）。
每条一行，以 \`- \` 开头，末尾带出处 entry:…。前面如果已有交接说明，把其中仍然有效的合并进来，办完或作废的去掉。工作笔记里“没做完”和“已知”两类会并入这份说明后清掉，仍有效的写进对应小节。宁可多写一条，不要写“等”“若干”。`;

export interface HandoverJobReport {
  ref: string;
  jobId: string;
  title: string;
  state: string;
  reportedAt: number;
  summary: string;
  detail?: string;
}

export interface HandoverRuleCandidate {
  text: string;
  source: string;
}

export interface HandoverEpisodeArchive {
  title: string;
  brief: string;
  topics: string[];
  decisions: Array<{ decision: string; reason: string }>;
  operations: Array<{
    operation: string;
    outcome: 'success' | 'failure' | 'unknown';
    identifiers: string[];
    detail: string;
  }>;
  openItems: string[];
  refs: string[];
}

export interface ParsedHandover {
  /** Handover body after moving valid-source `## 要求` items into working-note rules. */
  body: string;
  /** Rules extracted from `## 要求` that cite a valid user `entry:<id>` reference. */
  promotedRules: HandoverRuleCandidate[];
  /** Lines in `## 要求` without a valid user `entry:<id>` reference; retained in `body`. */
  keptRuleLines: string[];
  /** Structured archive stored in `conversation_episodes` for search and long-term memory. */
  archive: HandoverEpisodeArchive;
}

export function clipTokens(value: string, limit: number): string {
  if (tokens(value) <= limit) return value;
  let end = value.length;
  while (end > 0 && tokens(value.slice(0, end) + '…') > limit) end = Math.floor(end * 0.9);
  return value.slice(0, end) + '…';
}

function formatMonthDayTime(ms: number): string {
  const date = new Date(ms);
  if (!Number.isFinite(date.getTime())) return '00-00 00:00';
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}`;
}

function extractIndexedText(content: unknown, assistantOnly = false): string {
  if (typeof content === 'string') return content;
  if (!Array.isArray(content)) return '';
  const parts: string[] = [];
  let hasImage = false;
  for (const part of content) {
    if (!part || typeof part !== 'object') continue;
    const item = part as { type?: unknown; text?: unknown };
    if (item.type === 'text' && typeof item.text === 'string') {
      parts.push(item.text);
    } else if (!assistantOnly && isImagePart(part)) {
      hasImage = true;
    }
  }
  const joined = parts.join(' ').trim();
  if (joined) return joined;
  return !assistantOnly && hasImage ? '[图片]' : '';
}

function formatIndexSnippet(raw: string, maxChars: number, mask?: (text: string) => string): string {
  const masked = mask ? mask(raw) : raw;
  // Already-masked vault placeholders (`[已隐藏...]`) stay intact; raw secret-like text is omitted.
  const withoutMasks = masked.replace(/\[已隐藏[^\]]*\]/g, '[已隐藏]');
  if (looksSecret(withoutMasks)) return '[含密钥已省略]';
  const compact = masked.replace(/[\r\n]+/g, ' ').replace(/\s+/g, ' ').trim();
  if (!compact) return '（无文字）';
  const chars = Array.from(compact);
  return chars.length > maxChars ? `${chars.slice(0, maxChars).join('')}…` : compact;
}

/**
 * Builds a one-line-per-entry summary index for the handover prompt so the model can cite exact `entry:<id>`
 * references across long conversations:
 * - User input: `entry:<id> 主人 MM-DD HH:mm：前 40 字`
 * - Assistant text reply: `entry:<id> 你：前 30 字` (entries with only tool calls / thinking are omitted)
 * - Tool result: `entry:<id> 工具 <action>：前 30 字` (failed results marked `（失败）`)
 */
export function buildHandoverEntryIndex(
  items: readonly ProjectedItem[],
  options?: {
    coveredIds?: ReadonlySet<string>;
    mask?: (text: string) => string;
    formatTime?: (ms: number) => string;
  },
): string[] {
  const actionsByCallId = new Map<string, string>();
  for (const item of items) {
    for (const message of item.messages) {
      if (message.role !== 'assistant' || !Array.isArray(message.content)) continue;
      for (const part of message.content) {
        if (!part || typeof part !== 'object') continue;
        const call = part as { type?: unknown; id?: unknown; name?: unknown; arguments?: unknown };
        if (call.type !== 'toolCall' || typeof call.id !== 'string') continue;
        if (call.name === 'broker') {
          const action = call.arguments && typeof call.arguments === 'object'
            ? (call.arguments as { action?: unknown }).action
            : undefined;
          actionsByCallId.set(call.id, typeof action === 'string' && action.trim() ? action.trim() : 'broker');
        } else if (typeof call.name === 'string' && call.name.trim()) {
          actionsByCallId.set(call.id, call.name.trim());
        }
      }
    }
  }

  const formatTime = options?.formatTime ?? formatMonthDayTime;
  const lines: string[] = [];
  for (const item of items) {
    const entry = item.sourceEntry;
    if (entry.type === 'session' || entry.type === 'compaction' || entry.type === 'context_edit') continue;
    if (options?.coveredIds && !options.coveredIds.has(entry.id)) continue;
    if (!item.messages.length) continue;

    if (entry.type === 'custom_message') {
      const msg = item.messages[0] as { content?: unknown; timestamp?: unknown };
      const parsedTs = Date.parse(entry.timestamp);
      const ts = Number.isFinite(parsedTs) ? parsedTs : (typeof msg.timestamp === 'number' ? msg.timestamp : 0);
      if (entry.customType === 'nex.input') {
        const text = extractIndexedText(msg.content ?? entry.content);
        lines.push(`entry:${entry.id} 主人 ${formatTime(ts)}：${formatIndexSnippet(text, 40, options?.mask)}`);
      } else if (entry.customType === 'nex.history') {
        const rawStr = typeof msg.content === 'string' ? msg.content : String(entry.content ?? '');
        try {
          const payload = JSON.parse(rawStr) as { role?: unknown; content?: unknown };
          if (payload.role === 'user') {
            lines.push(`entry:${entry.id} 主人 ${formatTime(ts)}：${formatIndexSnippet(String(payload.content ?? ''), 40, options?.mask)}`);
          } else if (payload.role === 'assistant') {
            const assistantText = String(payload.content ?? '').trim();
            if (assistantText) {
              lines.push(`entry:${entry.id} 你：${formatIndexSnippet(assistantText, 30, options?.mask)}`);
            }
          }
        } catch {
          // Ignore malformed legacy history payload.
        }
      }
      continue;
    }

    if (entry.type !== 'message') continue;
    const msg = item.messages[0] as {
      role: string;
      content?: unknown;
      toolCallId?: string;
      toolName?: string;
      isError?: boolean;
      timestamp?: unknown;
    };
    if (!msg || msg.role === 'system') continue;
    if (msg.role === 'user') {
      const parsedTs = Date.parse(entry.timestamp);
      const ts = Number.isFinite(parsedTs) ? parsedTs : (typeof msg.timestamp === 'number' ? msg.timestamp : 0);
      const text = extractIndexedText(msg.content);
      lines.push(`entry:${entry.id} 主人 ${formatTime(ts)}：${formatIndexSnippet(text, 40, options?.mask)}`);
    } else if (msg.role === 'assistant') {
      const text = extractIndexedText(msg.content, true).trim();
      if (!text) continue;
      lines.push(`entry:${entry.id} 你：${formatIndexSnippet(text, 30, options?.mask)}`);
    } else if (msg.role === 'toolResult') {
      const action = (typeof msg.toolCallId === 'string' ? actionsByCallId.get(msg.toolCallId) : undefined)
        ?? (typeof msg.toolName === 'string' && msg.toolName.trim() ? msg.toolName.trim() : 'tool');
      const label = msg.isError ? `${action}（失败）` : action;
      const text = extractIndexedText(msg.content);
      lines.push(`entry:${entry.id} 工具 ${label}：${formatIndexSnippet(text, 30, options?.mask)}`);
    }
  }
  return lines;
}

export function formatHandoverRequest(params: {
  workingNote: string | null;
  jobReports: readonly HandoverJobReport[];
  entryIndex: readonly string[];
}): string {
  const parts: string[] = [HANDOVER_INSTRUCTION];
  parts.push(`当前工作笔记（含编号）：\n${params.workingNote?.trim() ? params.workingNote.trim() : '（无）'}`);
  if (params.jobReports.length > 0) {
    const lines = params.jobReports.map((report) => {
      const head = `- [${report.state}] 后台任务「${report.title}」（jobId:${report.jobId}，${report.ref}）\n  结论：${report.summary}`;
      return report.detail ? `${head}\n  明细：\n${report.detail}` : head;
    });
    parts.push(`上一份交接说明之后到达的后台任务回报（资料，不在对话历史里）：\n${lines.join('\n')}`);
  }
  if (params.entryIndex.length > 0) {
    parts.push(`对话条目索引（按顺序，用于准确标注出处 entry:<id>）：\n${params.entryIndex.join('\n')}`);
  }
  return parts.join('\n\n');
}

/** Strips an outer triple-backtick code fence wrapping the entire response, if present. */
export function unwrapCodeFence(text: string): string {
  const trimmed = text.trim();
  const match = /^(`{3,})[^\r\n]*\r?\n([\s\S]*?)\r?\n\1\s*$/.exec(trimmed);
  return match ? match[2].trim() : trimmed;
}

type KnownSection = '标题' | '要求' | '已定' | '没做完' | '做过' | '确切信息';

const KNOWN_SECTIONS = new Set<KnownSection>(['标题', '要求', '已定', '没做完', '做过', '确切信息']);
const ENTRY_REF_RE = /\bentry:([A-Za-z0-9_-]{1,100})\b/g;

function normalizeHeading(raw: string): string {
  let heading = raw.trim();
  let previous = '';
  while (heading !== previous) {
    previous = heading;
    heading = heading
      .replace(/^`+|`+$/g, '')
      .replace(/^\*\*|\*\*$/g, '')
      .replace(/^(?:[（(]\s*(?:[一二三四五六七八九十百零]+|\d+)\s*[）)]|(?:[一二三四五六七八九十百零]+|\d+)\s*[、.．)）:：-])\s*/u, '')
      .replace(/[：:]\s*$/, '')
      .replace(/\s*[（(][^（()）]*[）)]\s*$/u, '')
      .trim();
  }
  return heading;
}

function stripBullet(line: string): string {
  return line.trim().replace(/^[-*•]\s+/, '').trim();
}

function cleanRuleText(item: string): string {
  let cleaned = item.trim();
  // Remove trailing source wrappers, raw entry:<id> citations, dangling "出处"/"来源", and stray punctuation.
  let previous = '';
  while (cleaned !== previous) {
    previous = cleaned;
    cleaned = cleaned
      .replace(/\s*[（([【]\s*(?:(?:出处|来源)\s*(?:[：:]\s*)?)?(?:entry:[A-Za-z0-9_-]+(?:[\s,，、；;]+entry:[A-Za-z0-9_-]+)*)?\s*[）)\]】]\s*$/u, '')
      .replace(/\s*entry:[A-Za-z0-9_-]+(?:[\s,，、；;]+[0-9a-f]{8})*\s*$/u, '')
      .replace(/(?:^|[\s。；;，,、：:\-—–|])(?:出处|来源)\s*[：:]*\s*$/u, (match) => (match.startsWith('。') ? '。' : ''))
      .replace(/[\s,，、；;：:\-—–|]+$/u, '')
      .trim();
  }
  return cleaned || item.trim();
}

/**
 * Strips any fabricated `entry:<id>` references not in `known` from a line while keeping known refs intact
 * and cleaning up empty parens/brackets, dangling "出处"/"来源", and stray separators left behind.
 */
function stripUnknownEntryRefs(line: string, known: ReadonlySet<string>): string {
  const bulletMatch = /^([-*•]\s+)/.exec(line);
  const prefix = bulletMatch ? bulletMatch[1] : '';
  let text = bulletMatch ? line.slice(prefix.length) : line;

  let hasUnknown = false;
  for (const match of text.matchAll(ENTRY_REF_RE)) {
    if (!known.has(match[1])) {
      hasUnknown = true;
      break;
    }
  }
  if (!hasUnknown) return line;

  text = text.replace(ENTRY_REF_RE, (full, entryId: string) => (known.has(entryId) ? full : ''));

  let previous = '';
  while (text !== previous) {
    previous = text;
    text = text
      .replace(/([（([【]\s*(?:(?:出处|来源)\s*(?:[：:]\s*)?)?)[\s,，、；;]+(?=entry:)/gu, '$1')
      .replace(/(entry:[A-Za-z0-9_-]+)[\s,，、；;]+(?=[）)\]】])/gu, '$1')
      .replace(/\s+[,，、；;]+\s*(?=entry:)/gu, ' ')
      .replace(/[\s,，、；;]+(?=[）)\]】])/gu, '')
      .replace(/([,，、；;])\s*[,，、；;]+/gu, '$1')
      .replace(/\s*[（([【]\s*(?:(?:出处|来源)\s*(?:[：:]\s*)?)?[）)\]】]/gu, '')
      .replace(/(?:^|[\s。；;，,、：:\-—–|])(?:出处|来源)\s*[：:]*\s*$/u, (match) => (match.startsWith('。') ? '。' : ''))
      .replace(/[\s,，、；;：:\-—–|]+$/u, '')
      .replace(/ {2,}/g, ' ')
      .trim();
  }
  return text ? `${prefix}${text}` : '';
}

function parseDecision(item: string): { decision: string; reason: string } {
  const paren = /^(.+?)[（(]\s*原因\s*[：:]\s*(.+?)\s*[）)](.*)$/u.exec(item);
  if (paren) {
    const decision = `${paren[1].trim()}${paren[3].trim() ? ` ${paren[3].trim()}` : ''}`.trim();
    return { decision: decision.slice(0, 500), reason: paren[2].trim().slice(0, 500) };
  }
  const split = /^(.+?)[；;]\s*原因\s*[：:]\s*(.+)$/u.exec(item);
  if (split) {
    return { decision: split[1].trim().slice(0, 500), reason: split[2].trim().slice(0, 500) };
  }
  return { decision: item.slice(0, 500), reason: '' };
}

function parseOperation(item: string): HandoverEpisodeArchive['operations'][number] {
  let outcome: 'success' | 'failure' | 'unknown' = 'unknown';
  let rest = item.trim();
  if (/^[［[]\s*成功\s*[］\]]\s*/u.test(rest)) {
    outcome = 'success';
    rest = rest.replace(/^[［[]\s*成功\s*[］\]]\s*/u, '').trim();
  } else if (/^[［[]\s*失败\s*[］\]]\s*/u.test(rest)) {
    outcome = 'failure';
    rest = rest.replace(/^[［[]\s*失败\s*[］\]]\s*/u, '').trim();
  } else if (/^[［[]\s*不确定\s*[］\]]\s*/u.test(rest)) {
    outcome = 'unknown';
    rest = rest.replace(/^[［[]\s*不确定\s*[］\]]\s*/u, '').trim();
  }
  const operation = (rest || item.trim()).slice(0, 300);
  const detail = rest.length > 300 ? rest.slice(300, 800).trim() : '';
  return { operation, outcome, identifiers: [], detail };
}

function extractEntryRefs(text: string): string[] {
  const found: string[] = [];
  for (const match of text.matchAll(ENTRY_REF_RE)) {
    found.push(`entry:${match[1]}`);
  }
  return found;
}

/**
 * Parses and validates a handover note produced by the conversation's chat model.
 * Throws when the output is empty, lacks any `## ` section heading, or is not shorter than the original.
 * Missing individual sections and extra prose are tolerated without failing.
 */
export function parseHandover(
  output: string,
  options: {
    known: ReadonlySet<string>;
    validUserEntryRefs: ReadonlySet<string>;
    originalTokens?: number;
    maxRuleChars?: number;
  },
): ParsedHandover {
  const raw = unwrapCodeFence(output);
  if (!raw) throw new Error('交接说明为空');
  if (!/^##\s+\S/m.test(raw)) throw new Error('交接说明缺少分节标题');
  if (options.originalTokens !== undefined && options.originalTokens > 0 && tokens(raw) >= options.originalTokens) {
    throw new Error('交接说明比原文更长');
  }

  const maxRuleChars = options.maxRuleChars ?? 1000;
  const knownSections = new Map<KnownSection, string[]>();
  const extraSections: Array<{ heading: string; lines: string[] }> = [];
  let activeKnown: KnownSection | undefined;
  let activeExtra: { heading: string; lines: string[] } | undefined;

  for (const rawLine of raw.split(/\r?\n/)) {
    const headingMatch = /^##\s+(.+?)\s*$/.exec(rawLine);
    if (headingMatch) {
      const heading = normalizeHeading(headingMatch[1]);
      if (KNOWN_SECTIONS.has(heading as KnownSection)) {
        activeKnown = heading as KnownSection;
        activeExtra = undefined;
        if (!knownSections.has(activeKnown)) knownSections.set(activeKnown, []);
      } else if (heading) {
        activeKnown = undefined;
        activeExtra = { heading, lines: [] };
        extraSections.push(activeExtra);
      }
      continue;
    }
    const trimmedLine = rawLine.trim();
    if (!trimmedLine) continue;
    if (activeKnown) knownSections.get(activeKnown)!.push(trimmedLine);
    else if (activeExtra) activeExtra.lines.push(trimmedLine);
  }

  const cleanLines = (lines: readonly string[]) =>
    lines.map((line) => stripUnknownEntryRefs(line, options.known)).filter(Boolean);

  const titleLines = cleanLines(knownSections.get('标题') ?? []);
  const ruleLines = cleanLines(knownSections.get('要求') ?? []);
  const decisionLines = cleanLines(knownSections.get('已定') ?? []);
  const openLines = cleanLines(knownSections.get('没做完') ?? []);
  const operationLines = cleanLines(knownSections.get('做过') ?? []);
  const factLines = cleanLines(knownSections.get('确切信息') ?? []);
  const cleanedExtras = extraSections.map((sec) => ({ heading: sec.heading, lines: cleanLines(sec.lines) }));

  const promotedRules: HandoverRuleCandidate[] = [];
  const keptRuleLines: string[] = [];
  for (const line of ruleLines) {
    const item = stripBullet(line);
    if (!item) continue;
    const validRef = extractEntryRefs(item).find((ref) => options.validUserEntryRefs.has(ref));
    if (validRef) {
      const cleanText = cleanRuleText(item);
      if (cleanText && cleanText.length <= maxRuleChars) {
        promotedRules.push({ text: cleanText, source: validRef });
        continue;
      }
    }
    keptRuleLines.push(line.startsWith('- ') ? line : `- ${item}`);
  }

  const decisions = decisionLines.map(stripBullet).filter(Boolean).slice(0, 60).map(parseDecision);
  const openItems = openLines.map(stripBullet).filter(Boolean).slice(0, 60).map((item) => item.slice(0, 500));
  const operations = operationLines.map(stripBullet).filter(Boolean).slice(0, 100).map(parseOperation);
  const facts = factLines.map(stripBullet).filter(Boolean);

  const refs = [...new Set(extractEntryRefs(raw).filter((ref) => options.known.has(ref.slice(6))))].slice(0, 200);

  const rawTitle = titleLines.map(stripBullet).find(Boolean)
    ?? openItems[0]
    ?? decisions[0]?.decision
    ?? facts[0]
    ?? cleanedExtras.find((sec) => sec.lines.length > 0)?.heading
    ?? '对话交接';
  const title = rawTitle.slice(0, 120);

  const briefParts: string[] = [
    ...openItems.slice(0, 4).map((item) => `没做完：${item}`),
    ...decisions.slice(0, 4).map((item) => `已定：${item.decision}`),
  ];
  if (!briefParts.length) {
    for (const op of operations.slice(0, 3)) briefParts.push(`做过：${op.operation}`);
    for (const fact of facts.slice(0, 3)) briefParts.push(fact);
    if (!briefParts.length) briefParts.push(title);
  }
  const brief = clipTokens(briefParts.join('；'), BRIEF_TOKENS);

  const bodySections: string[] = [];
  if (titleLines.length > 0) bodySections.push(`## 标题\n${titleLines.join('\n')}`);
  if (keptRuleLines.length > 0) bodySections.push(`## 要求\n${keptRuleLines.join('\n')}`);
  if (decisionLines.length > 0) bodySections.push(`## 已定\n${decisionLines.join('\n')}`);
  if (openLines.length > 0) bodySections.push(`## 没做完\n${openLines.join('\n')}`);
  if (operationLines.length > 0) bodySections.push(`## 做过\n${operationLines.join('\n')}`);
  if (factLines.length > 0) bodySections.push(`## 确切信息\n${factLines.join('\n')}`);
  for (const extra of cleanedExtras) {
    if (extra.lines.length > 0) bodySections.push(`## ${extra.heading}\n${extra.lines.join('\n')}`);
  }
  const body = bodySections.length > 0
    ? bodySections.join('\n\n')
    : `## 标题\n${title}\n\n（所有要求已写入工作笔记。）`;

  return {
    body,
    promotedRules,
    keptRuleLines,
    archive: {
      title,
      brief,
      topics: title && title !== '对话交接' ? [title] : [],
      decisions,
      operations,
      openItems,
      refs,
    },
  };
}
