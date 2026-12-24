import { once } from 'node:events';
import { createServer } from 'node:http';
import { tokens } from '../token-estimate.ts';

const fixtureFetch = globalThis.fetch;

/** What the stricter extraction (RETAIN_INSTRUCTION) leaves out: the assistant's narration and one-off process details. */
export const NOISE = /^(我已|我正在|正在|已为你|好的，我)|进程号|\bPID\b|\bpid[ =:]*\d+|\/tmp\/|临时文件|截图/i;
/**
 * Whether a model following the instruction records this text: always after 记住, never narration, and from the assistant
 * only a stated solution or agreement. A closed episode archive is already a digest of decisions and outcomes.
 */
export const worthKeeping = (role: string, value: string) => role === 'episode' || value.includes('记住') || (!NOISE.test(value) && (role !== 'assistant' || /解决方法|约定|结论/.test(value)));

function messageText(content: unknown): string {
  if (typeof content === 'string') return content;
  if (Array.isArray(content)) {
    return content
      .map((part) => (part && typeof part === 'object' && typeof (part as { text?: unknown }).text === 'string' ? (part as { text: string }).text : ''))
      .join('\n');
  }
  return '';
}

/** True when a streamed chat-model request is a handover-note compaction request. */
export function isHandoverRequest(body: Record<string, unknown>): boolean {
  if (!body.stream) return false;
  const messages = Array.isArray(body.messages) ? (body.messages as Array<{ role?: string; content?: unknown }>) : [];
  const last = messages.at(-1);
  return last?.role === 'user' && messageText(last.content).includes('写成交接说明');
}

/** Builds a streaming SSE Response for OpenAI-compatible tests (supports custom finish_reason, heartbeats, and chunk delays). */
export function sseHandoverResponse(
  text: string,
  options?: {
    finishReason?: string;
    chunks?: string[];
    delayMs?: number;
    hangAfterFirstChunkMs?: number;
    heartbeats?: { count: number; intervalMs: number; frame?: string };
    promptTokens?: number;
    completionTokens?: number;
    cachedTokens?: number;
  },
): Response {
  const finishReason = options?.finishReason ?? 'stop';
  const parts = options?.chunks ?? (text ? [text] : []);
  const encoder = new TextEncoder();
  const stream = new ReadableStream<Uint8Array>({
    async start(controller) {
      const push = (payload: unknown) => {
        controller.enqueue(encoder.encode(`data: ${JSON.stringify(payload)}\n\n`));
      };
      try {
        if (options?.heartbeats) {
          const rawFrame = options.heartbeats.frame ?? ': keep-alive\n\n';
          for (let h = 0; h < options.heartbeats.count; h++) {
            await new Promise((r) => setTimeout(r, options.heartbeats!.intervalMs));
            controller.enqueue(encoder.encode(rawFrame));
          }
        }
        for (let i = 0; i < parts.length; i++) {
          if (i > 0 && options?.delayMs) await new Promise((r) => setTimeout(r, options.delayMs));
          push({
            id: 'synthetic-handover',
            object: 'chat.completion.chunk',
            choices: [{ index: 0, delta: i === 0 ? { role: 'assistant', content: parts[i] } : { content: parts[i] }, finish_reason: null }],
          });
          if (i === 0 && options?.hangAfterFirstChunkMs) {
            await new Promise((r) => setTimeout(r, options.hangAfterFirstChunkMs));
          }
        }
        push({
          id: 'synthetic-handover',
          object: 'chat.completion.chunk',
          choices: [{ index: 0, delta: {}, finish_reason: finishReason }],
          usage: {
            prompt_tokens: options?.promptTokens ?? 400,
            completion_tokens: options?.completionTokens ?? 80,
            prompt_tokens_details: { cached_tokens: options?.cachedTokens ?? 100 },
          },
        });
        controller.enqueue(encoder.encode('data: [DONE]\n\n'));
        controller.close();
      } catch {
        try { controller.close(); } catch { /* stream already aborted */ }
      }
    },
  });
  return new Response(stream, { status: 200, headers: { 'Content-Type': 'text/event-stream' } });
}

export function defaultHandoverMarkdown(inputText: string): string {
  const refs = [...new Set(inputText.match(/entry:[A-Za-z0-9_-]+/g) ?? [])];
  const r0 = refs[0] ? ` ${refs[0]}` : '';
  const r1 = refs[1] ? ` ${refs[1]}` : r0;
  return [
    '## 标题',
    '合成段落档案',
    '',
    '## 已定',
    `- 只讨论，不部署（原因：用户要求保持只读）${r0}`,
    '',
    '## 没做完',
    `- 验证长期记忆${r1}`,
    '',
    '## 做过',
    `- ［成功］memory.read 读取合成资料 DOC-SYNTH-1${r0}`,
    `- ［失败］device.exec 保存文件 /tmp/synthetic.txt 设备离线${r1}`,
    '',
    '## 确切信息',
    `- DOC-SYNTH-1${r0}`,
  ].join('\n');
}

// Synthetic responses exercise the complete provider boundary, not model quality.
export async function startFakePersonalMemory(probeFetch: typeof fetch = fixtureFetch) {
  const requests: Array<Record<string, unknown>> = [];
  const scripts: Array<{ action: string; args: Record<string, unknown> } | string> = [];
  const handoverScripts: Array<string | { text: string; finishReason?: string }> = [];
  // Streamed answers report the input a provider would count: the offline estimate of the request times this scale.
  let usageScale = 1;
  let override: ((body: Record<string, unknown>) => Promise<unknown> | unknown) | undefined;
  const server = createServer(async (req, res) => {
    if (req.url === '/v1/models') { res.setHeader('Content-Type', 'application/json'); res.end(JSON.stringify({ data: [{ id: 'fixture-chat' }, { id: 'fixture-memory' }] })); return; }
    const chunks: Buffer[] = []; for await (const chunk of req) chunks.push(Buffer.from(chunk));
    const body = JSON.parse(Buffer.concat(chunks).toString()); requests.push(body);
    if (override) {
      const result = await override(body);
      if (result instanceof Response) {
        res.statusCode = result.status;
        for (const [k, v] of result.headers) res.setHeader(k, v);
        if (result.body) {
          const reader = result.body.getReader();
          req.on('close', () => { void reader.cancel().catch(() => {}); });
          try {
            for (;;) {
              const { done, value } = await reader.read();
              if (done) break;
              if (value && !res.writableEnded) res.write(value);
            }
          } catch { /* aborted */ }
        }
        if (!res.writableEnded) res.end();
        return;
      }
      if (result !== undefined) { res.setHeader('Content-Type', 'application/json'); res.end(JSON.stringify(result)); return; }
    }
    const messages = body.messages as Array<{ role: string; content: unknown }>;
    const instruction = messageText(messages.find((message) => message.role === 'system')?.content);
    const input = messageText(messages.at(-1)?.content);
    let answer = '已收到，继续沿用已有约束。';
    if (!body.stream) {
      if (instruction.includes('从新增原文提取')) {
        // Follows RETAIN_INSTRUCTION: narration and one-off process details are not recorded, an explicit 记住 always is.
        const rows = JSON.parse(input) as Array<{ id: string; role: string; text: string }>;
        answer = JSON.stringify({ items: rows.filter((row) => worthKeeping(row.role, row.text)).map((row) => ({ kind: row.role === 'assistant' ? 'experience' : 'fact', title: '合成偏好与决定', content: row.text, sources: [row.id] })) });
      } else if (instruction.includes('整理主题条目')) {
        // Merges the new facts into the topic's body, one line per fact; over the limit the oldest lines go (the instruction's "drop superseded content").
        const data = JSON.parse(input) as { topic: { id: string; title: string; body: string } | null; facts: Array<{ id: string; content: string }> };
        const lines = [...(data.topic?.body.split('\n') ?? []), ...data.facts.map((fact) => fact.content)].filter((line, index, all) => all.indexOf(line) === index);
        while (lines.length > 1 && tokens(lines.join('\n')) > 380) lines.shift();
        answer = JSON.stringify({ topics: [{ ...(data.topic ? { id: data.topic.id } : {}), title: data.topic?.title ?? data.facts[0].content.slice(0, 12), summary: data.facts.at(-1)!.content.slice(0, 40), body: lines.join('\n'), facts: data.facts.map((fact) => fact.id) }] });
      } else if (instruction.includes('重新判断已有记忆的归类')) {
        const data = JSON.parse(input) as { items: Array<{ id: string; title: string; content: string; roles: string[] }> };
        answer = JSON.stringify({ items: data.items.map((item) => ({ id: item.id, speaker: item.roles.includes('user') ? 'user' : 'assistant', about: /教训|做法/.test(item.title + item.content) ? 'assistant' : 'world', category: /过敏|健康/.test(item.content) ? 'health' : 'rule' })) });
      } else if (instruction.includes('判断两个主题是否是同一件事')) {
        const data = JSON.parse(input) as { topic: { id: string; title: string; body: string }; other: { title: string; body: string }; facts: Array<{ id: string }> };
        answer = JSON.stringify(data.other.body.includes('另一回事') ? { same: false } : { same: true, topics: [{ id: data.topic.id, title: data.topic.title, summary: data.topic.title, body: [data.topic.body, data.other.body].join('\n'), facts: data.facts.map((fact) => fact.id) }] });
      } else if (instruction.includes('筛选旧记忆')) {
        const data = JSON.parse(input) as { items: Array<{ id: string; content: string }> };
        answer = JSON.stringify({ retire: data.items.filter((item) => !worthKeeping('user', item.content)).map((item) => ({ id: item.id, reason: '助手自述或一次性过程细节' })) });
      }
      res.setHeader('Content-Type', 'application/json'); res.end(JSON.stringify({ choices: [{ message: { content: answer }, finish_reason: 'stop' }], usage: { prompt_tokens: 400, completion_tokens: 80, prompt_tokens_details: { cached_tokens: 100 } } })); return;
    }
    res.setHeader('Content-Type', 'text/event-stream');
    if (isHandoverRequest(body)) {
      const next = handoverScripts.shift();
      const text = typeof next === 'string' ? next : (next ? next.text : defaultHandoverMarkdown(input));
      const finishReason = typeof next === 'object' && next?.finishReason ? next.finishReason : 'stop';
      for (const frame of [
        ...(text ? [{ choices: [{ index: 0, delta: { role: 'assistant', content: text }, finish_reason: null }] }] : []),
        { choices: [{ index: 0, delta: {}, finish_reason: finishReason }], usage: { prompt_tokens: Math.max(400, Math.ceil(tokens(body) * usageScale)), completion_tokens: Math.max(20, tokens(text)), prompt_tokens_details: { cached_tokens: 100 } } },
      ]) res.write(`data: ${JSON.stringify({ id: 'synthetic-handover', object: 'chat.completion.chunk', ...frame })}\n\n`);
      res.end('data: [DONE]\n\n');
      return;
    }
    const script = scripts.shift();
    const delta = script && typeof script !== 'string' ? { role: 'assistant', tool_calls: [{ index: 0, id: 'call-' + requests.length, type: 'function', function: { name: 'broker', arguments: JSON.stringify({ action: script.action, ...script.args }) } }] } : { role: 'assistant', content: typeof script === 'string' ? script : answer };
    for (const frame of [{ choices: [{ index: 0, delta, finish_reason: null }] }, { choices: [{ index: 0, delta: {}, finish_reason: script && typeof script !== 'string' ? 'tool_calls' : 'stop' }], usage: { prompt_tokens: Math.max(400, Math.ceil(tokens(body) * usageScale)), completion_tokens: 20, prompt_tokens_details: { cached_tokens: 100 } } }]) res.write(`data: ${JSON.stringify({ id: 'synthetic', object: 'chat.completion.chunk', ...frame })}\n\n`);
    res.end('data: [DONE]\n\n');
  });
  const close = () => new Promise<void>((resolve) => {
    server.close(() => resolve());
    server.closeAllConnections();
  });
  for (let attempt = 1; ; attempt++) {
    await once(server.listen(0, '127.0.0.1'), 'listening');
    try {
      const address = server.address();
      if (!address || typeof address === 'string') throw new Error('Missing memory fixture address');
      const origin = `http://127.0.0.1:${address.port}`;
      // Windows can assign a port Fetch blocks. Probe the static model list before any chat request.
      const response = await probeFetch(origin + '/v1/models', { signal: AbortSignal.timeout(5000) });
      await response.arrayBuffer();
      if (!response.ok) throw new Error(`Memory fixture probe returned HTTP ${response.status}`);
      return {
        origin, requests, scripts, handoverScripts, close,
        setOverride(fn: typeof override) { override = fn; },
        setUsageScale(value: number) { usageScale = value; },
      };
    } catch (error) {
      await close();
      const badPort = error instanceof Error && error.cause instanceof Error && error.cause.message === 'bad port';
      if (!badPort || attempt >= 8) throw error;
    }
  }
}
