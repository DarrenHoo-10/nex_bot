// The read-only bridge to the coding agents' memory (docs/plans/memory-v2.md section 8, the user's decision 4). Claude Code,
// Codex and the other coding agents keep what they learn about a repository in Hindsight, one bank per repository. In a private
// chat an assistant may ask what they know about one project: memory.search with `project` set. Nothing is written to Hindsight,
// and nothing it returns becomes the assistant's own memory. A group chat cannot ask (runtime.ts).
// Configured by NEX_HINDSIGHT_URL (the server's root, e.g. http://127.0.0.1:28731) and NEX_HINDSIGHT_API_KEY; without them the
// bridge is off and the tool says so.

export interface BridgeSettings { baseUrl: string; apiKey: string }
export interface ProjectMemoryItem { text: string; type: string; when?: string }
/** What one question to a project bank may take and return. */
export const BRIDGE_TIMEOUT_MS = 8000;
export const BRIDGE_ITEMS = 8;
export const BRIDGE_ITEM_CHARS = 600;
/** A project is named the way the coding agents name their banks: the repository's folder name. */
export const PROJECT_NAME = /^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/;

export function bridgeFromEnvironment(env: NodeJS.ProcessEnv = process.env): BridgeSettings | undefined {
  const raw = env.NEX_HINDSIGHT_URL?.trim(), apiKey = env.NEX_HINDSIGHT_API_KEY?.trim();
  if (!raw || !apiKey) return;
  try {
    const url = new URL(raw);
    if (!['http:', 'https:'].includes(url.protocol) || url.username || url.password || url.search || url.hash) return;
    return { baseUrl: raw.replace(/\/+$/, ''), apiKey };
  } catch { return; }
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
