import { tokens } from './token-estimate.ts';

/** Maximum tokens kept in `conversation_episodes.brief`. */
export const BRIEF_TOKENS = 300;
/** Abort streaming handover if no new content arrives for 90 seconds. */
export const HANDOVER_IDLE_TIMEOUT_MS = 90_000;
/** Total timeout for foreground handover generation (3 minutes). */
export const HANDOVER_FOREGROUND_TIMEOUT_MS = 3 * 60_000;
/** Total timeout for background handover generation (10 minutes). */
export const HANDOVER_BACKGROUND_TIMEOUT_MS = 10 * 60_000;
/** Minimum calibrated new tokens since the previous handover to pre-generate in the background. */
export const HANDOVER_PREPARE_NEW_TOKENS = 8_000;
/** Gap after which a prepared handover swaps in if it saves >50% and >=30k calibrated tokens. */
export const HANDOVER_SWAP_SHORT_GAP_MS = 60 * 60_000;
/** Gap after which a prepared handover always swaps in as a new episode. */
export const HANDOVER_SWAP_LONG_GAP_MS = 6 * 60 * 60_000;
/** Minimum calibrated token saving required for the 1-hour swap rule. */
export const HANDOVER_SWAP_MIN_SAVING_TOKENS = 30_000;
/** Number of latest complete turns retained alongside a handover (bounded by tailBudgetFor). */
export const HANDOVER_RETAINED_TURNS = 2;

export const HANDOVER_INSTRUCTION = `上面是你和主人到目前为止的对话。请把后面继续干活需要的东西写成交接说明，写给接手的你自己。之后你只能看到这份说明、工作笔记里的“要求”和最近的几轮对话，其余要用 entry 引用去查。不执行工具，不回答旧请求，不推断授权。
按下面几节写，每节用 \`## \` 开头，没有内容的节省略：
\`## 标题\`：一行，概括这段对话。
\`## 要求\`：主人的要求和做事方式，包括明确不许做的事，逐条写，不合并，不弱化。工作笔记的“要求”里已有的不用再写，只写漏掉的。
\`## 已定\`：已经定下来的事和原因；被推翻的只写最后结论，注明改过。
\`## 没做完\`：没做完的、答应过的、等主人决定的，写清卡在哪。
\`## 做过\`：做过的操作和结果，每条开头写［成功］［失败］或［不确定］；失败的写原因，免得重做。
\`## 确切信息\`：之后会用到的路径、编号、版本、数字、名字，原样照抄。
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

export function formatHandoverRequest(params: {
  workingNote: string | null;
  jobReports: readonly HandoverJobReport[];
  entryRefs: readonly string[];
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
  if (params.entryRefs.length > 0) {
    parts.push(`对话条目引用（按顺序，仅用于标注出处 entry:<id>）：\n${params.entryRefs.join(' ')}`);
  }
  return parts.join('\n\n');
}

type KnownSection = '标题' | '要求' | '已定' | '没做完' | '做过' | '确切信息';

const KNOWN_SECTIONS = new Set<KnownSection>(['标题', '要求', '已定', '没做完', '做过', '确切信息']);
const ENTRY_REF_RE = /\bentry:([A-Za-z0-9_-]{1,100})\b/g;

function normalizeHeading(raw: string): string {
  return raw.trim().replace(/^`+|`+$/g, '').replace(/[：:]\s*$/, '').trim();
}

function stripBullet(line: string): string {
  return line.trim().replace(/^[-*•]\s+/, '').trim();
}

function cleanRuleText(item: string): string {
  let cleaned = item.trim();
  // Remove trailing explicit source wrappers or raw trailing entry:<id> citations so dedupe matches cleanly.
  let previous = '';
  while (cleaned !== previous) {
    previous = cleaned;
    cleaned = cleaned
      .replace(/\s*[（(]\s*(?:出处\s*[：:]\s*)?(?:entry:[A-Za-z0-9_-]+(?:[\s,，、；;]+entry:[A-Za-z0-9_-]+)*)\s*[）)]\s*$/u, '')
      .replace(/\s*\[\s*(?:entry:[A-Za-z0-9_-]+(?:[\s,，、；;]+entry:[A-Za-z0-9_-]+)*)\s*\]\s*$/u, '')
      .replace(/\s*(?:出处\s*[：:]\s*)?entry:[A-Za-z0-9_-]+\s*$/u, '')
      .replace(/[\s,，、；;]+$/u, '')
      .trim();
  }
  return cleaned || item.trim();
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
  const raw = output.trim();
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

  const titleLines = knownSections.get('标题') ?? [];
  const ruleLines = knownSections.get('要求') ?? [];
  const decisionLines = knownSections.get('已定') ?? [];
  const openLines = knownSections.get('没做完') ?? [];
  const operationLines = knownSections.get('做过') ?? [];
  const factLines = knownSections.get('确切信息') ?? [];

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
    ?? extraSections.find((sec) => sec.lines.length > 0)?.heading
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
  for (const extra of extraSections) {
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
