// The read-only bridge to the coding agents' memory (docs/plans/memory-v2.md section 8, the user's decision 4). Claude Code,
// Codex and the other coding agents keep what they learn about a repository in Hindsight, one bank per repository. In a private
// chat an assistant may ask what they know about one project: memory.search with the query `project:<仓库名> <问题>`. A prefix
// rather than another broker field, so the declaration every model call carries does not grow. Nothing is written to Hindsight,
// and nothing it returns becomes the assistant's own memory. A group chat cannot ask (runtime.ts).
// Configured by NEX_HINDSIGHT_URL (the server's root, e.g. http://127.0.0.1:28731) and NEX_HINDSIGHT_API_KEY; without them the
// bridge is off and the tool says so.

export interface BridgeSettings { baseUrl: string; apiKey: string }
export interface ProjectMemoryItem { text: string; type: string; when?: string; ref?: string; title?: string; source?: string }
/** What one question to a project bank may take and return. */
export const BRIDGE_TIMEOUT_MS = 8000;
export const BRIDGE_ITEMS = 8;
export const BRIDGE_ITEM_CHARS = 600;
/** A project is named the way the coding agents name their banks: the repository's folder name. */
export const PROJECT_NAME = /^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/;

/**
 * The project and the question of a memory.search query `project:<仓库名> <问题>`; undefined for any other query.
 * Throws when the query starts with the prefix but names no valid repository or asks nothing.
 */
export function projectQuery(query: string): { project: string; question: string } | undefined {
  if (!query.startsWith('project:')) return;
  const match = /^project:(\S+)\s+(\S[\s\S]*)$/.exec(query.trim());
  if (!match || !PROJECT_NAME.test(match[1])) throw new Error('项目记忆查询须写成 project:<仓库名> <问题>，仓库名只含字母、数字、点、下划线或连字符');
  return { project: match[1], question: match[2].trim() };
}

export function bridgeFromEnvironment(env: NodeJS.ProcessEnv = process.env): BridgeSettings | undefined {
  const raw = env.NEX_HINDSIGHT_URL?.trim(), apiKey = env.NEX_HINDSIGHT_API_KEY?.trim();
  if (!raw || !apiKey) return;
  try {
    const url = new URL(raw);
    if (!['http:', 'https:'].includes(url.protocol) || url.username || url.password || url.search || url.hash) return;
    return { baseUrl: raw.replace(/\/+$/, ''), apiKey };
  } catch { return; }
}

/**
 * Whether a project's bank stopped taking memories: of its latest operations, those of the last day mostly failed and none of
 * them completed (on 2026-12-06 every write had failed for three weeks with a provider 401 while the hooks reported success).
 * Undefined when the project has no bank or the service cannot be asked.
 */
export async function bankFailing(settings: BridgeSettings, project: string, at = Date.now()): Promise<{ failing: boolean; error?: string } | undefined> {
  if (!PROJECT_NAME.test(project)) return;
  const response = await fetch(`${settings.baseUrl}/v1/default/banks/${encodeURIComponent(project)}/operations?limit=20`, {
    redirect: 'error', headers: { Authorization: `Bearer ${settings.apiKey}` }, signal: AbortSignal.timeout(BRIDGE_TIMEOUT_MS),
  });
  if (!response.ok) { await response.body?.cancel(); return; }
  const body = await response.json() as { operations?: Array<{ status?: unknown; created_at?: unknown; error_message?: unknown }> };
  const recent = (Array.isArray(body.operations) ? body.operations : []).filter((op) => typeof op.created_at === 'string' && Date.parse(op.created_at) >= at - 86_400_000);
  const failed = recent.filter((op) => op.status === 'failed'), completed = recent.some((op) => op.status === 'completed');
  if (recent.length < 4 || completed || failed.length / recent.length < 0.75) return { failing: false };
  return { failing: true, ...(typeof failed[0].error_message === 'string' ? { error: failed[0].error_message.slice(0, 200) } : {}) };
}

/** What the coding agents remember about `project` for `query`, best first; empty when the project has no bank. */
export async function projectKnowledge(settings: BridgeSettings, project: string, query: string, signal?: AbortSignal): Promise<ProjectMemoryItem[]> {
  if (!PROJECT_NAME.test(project)) throw new Error('project 须为仓库名（字母、数字、点、下划线或连字符）');
  const response = await fetch(`${settings.baseUrl}/v1/default/banks/${encodeURIComponent(project)}/memories/recall`, {
    method: 'POST', redirect: 'error',
    headers: { Authorization: `Bearer ${settings.apiKey}`, 'Content-Type': 'application/json' },
    body: JSON.stringify({ query: query.slice(0, 1000), budget: 'low', max_tokens: 1500, types: ['world', 'experience', 'observation'] }),
    signal: AbortSignal.any([AbortSignal.timeout(BRIDGE_TIMEOUT_MS), ...(signal ? [signal] : [])]),
  });
  if (response.status === 404) { await response.body?.cancel(); return []; }
  if (!response.ok) { await response.body?.cancel(); throw new Error(`项目记忆服务返回 ${response.status}`); }
  const body = await response.json() as { results?: Array<{ text?: unknown; type?: unknown; fact_type?: unknown; mentioned_at?: unknown; occurred_start?: unknown }> };
  if (!Array.isArray(body.results)) throw new Error('项目记忆服务响应无效');
  return body.results.slice(0, BRIDGE_ITEMS).flatMap((item) => {
    // The coding agents' plugin opens each fact with the conversation it came from ("REF-ID: conversation:<id>"): not for an assistant.
    const text = typeof item.text === 'string' ? item.text.replace(/\s+/g, ' ').trim().replace(/^REF-ID:\s*\S+\s*/, '') : '';
    if (!text) return [];
    const when = [item.occurred_start, item.mentioned_at].find((value): value is string => typeof value === 'string' && value.length >= 10);
    return [{ text: text.length > BRIDGE_ITEM_CHARS ? text.slice(0, BRIDGE_ITEM_CHARS) + '…' : text, type: String(item.type ?? item.fact_type ?? ''), ...(when ? { when: when.slice(0, 10) } : {}) }];
  });
}
