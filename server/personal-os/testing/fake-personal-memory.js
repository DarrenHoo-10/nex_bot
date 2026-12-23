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
export const worthKeeping = (role, value) => role === 'episode' || value.includes('记住') || (!NOISE.test(value) && (role !== 'assistant' || /解决方法|约定|结论/.test(value)));
// Synthetic responses exercise the complete provider boundary, not model quality.
export async function startFakePersonalMemory(probeFetch = fixtureFetch) {
    const requests = [];
    const scripts = [];
    // Streamed answers report the input a provider would count: the offline estimate of the request times this scale.
    let usageScale = 1;
    let override;
    const server = createServer(async (req, res) => {
        if (req.url === '/v1/models') {
            res.setHeader('Content-Type', 'application/json');
            res.end(JSON.stringify({ data: [{ id: 'fixture-chat' }, { id: 'fixture-memory' }] }));
            return;
        }
        const chunks = [];
        for await (const chunk of req)
            chunks.push(Buffer.from(chunk));
        const body = JSON.parse(Buffer.concat(chunks).toString());
        requests.push(body);
        if (override) {
            const result = await override(body);
            if (result instanceof Response) {
                res.statusCode = result.status;
                res.end(await result.text());
                return;
            }
            if (result !== undefined) {
                res.setHeader('Content-Type', 'application/json');
                res.end(JSON.stringify(result));
                return;
            }
        }
        const messages = body.messages;
        const instruction = messages.find(message => message.role === 'system')?.content ?? '';
        const input = messages.at(-1)?.content ?? '';
        let answer = '已收到，继续沿用已有约束。';
        if (!body.stream) {
            // Episode archive: structured JSON citing real entries of the input. History summary: {workingNote, history}.
            // A single tool result digest (no JSON in the instruction) stays plain text.
            if (instruction.includes('建立段落档案')) {
                const refs = [...new Set((input.match(/entry:[0-9a-f]+/g) ?? []))].slice(0, 2);
                answer = JSON.stringify({ title: '合成段落档案', brief: '上一段要点：已完成合成讨论，未部署。待办：验证长期记忆。', topics: ['合成主题'], decisions: [{ decision: '只讨论，不部署', reason: '用户要求保持只读' }], operations: [{ operation: 'memory.read 读取合成资料', outcome: 'success', identifiers: ['DOC-SYNTH-1'], detail: '读取成功' }, { operation: 'device.exec 保存文件', outcome: 'failure', identifiers: ['/tmp/synthetic.txt'], detail: '设备离线' }], openItems: ['验证长期记忆'], refs, workingNote: '段落笔记：只讨论，不部署；待验证长期记忆。' });
            }
            else if (instruction.includes('"workingNote"'))
                answer = JSON.stringify({ workingNote: 'Core 笔记：只讨论，不部署。压缩阈值80%。尚需验证长期记忆。', history: '历史：已经讨论上下文连续性及登录问题。原文见随附 entry 引用。' });
            else if (instruction.includes('只摘要这一个工具结果'))
                answer = '摘要：操作成功，关键数据与标识见原文引用。';
            else if (instruction.includes('你整理连续对话'))
                answer = '工作笔记：只讨论，不部署。压缩阈值80%。尚需验证长期记忆。历史：已经讨论上下文连续性及登录问题。原文见随附 entry 引用。';
            else if (instruction.includes('从新增原文提取')) {
                // Follows RETAIN_INSTRUCTION: narration and one-off process details are not recorded, an explicit 记住 always is.
                const rows = JSON.parse(input);
                answer = JSON.stringify({ items: rows.filter(row => worthKeeping(row.role, row.text)).map(row => ({ kind: row.role === 'assistant' ? 'experience' : 'fact', title: '合成偏好与决定', content: row.text, sources: [row.id] })) });
            }
            else if (instruction.includes('整理主题条目')) {
                // Merges the new facts into the topic's body, one line per fact; over the limit the oldest lines go (the instruction's "drop superseded content").
                const data = JSON.parse(input);
                const lines = [...(data.topic?.body.split('\n') ?? []), ...data.facts.map(fact => fact.content)].filter((line, index, all) => all.indexOf(line) === index);
                while (lines.length > 1 && tokens(lines.join('\n')) > 380)
                    lines.shift();
                answer = JSON.stringify({ topics: [{ ...(data.topic ? { id: data.topic.id } : {}), title: data.topic?.title ?? data.facts[0].content.slice(0, 12), summary: data.facts.at(-1).content.slice(0, 40), body: lines.join('\n'), facts: data.facts.map(fact => fact.id) }] });
            }
            else if (instruction.includes('重新判断已有记忆的归类')) {
                // Memory v2 cleanup (classes-v1): an item that cites the user is the user's word; a lesson or way of working is about the
                // assistant itself, everything else about the world; health words make it restricted.
                const data = JSON.parse(input);
                answer = JSON.stringify({ items: data.items.map(item => ({ id: item.id, speaker: item.roles.includes('user') ? 'user' : 'assistant', about: /教训|做法/.test(item.title + item.content) ? 'assistant' : 'world', category: /过敏|健康/.test(item.content) ? 'health' : 'rule' })) });
            }
            else if (instruction.includes('判断两个主题是否是同一件事')) {
                // Memory v2 cleanup (dedupe-v1): one subject unless the other says it is another matter; the bodies are joined.
                const data = JSON.parse(input);
                answer = JSON.stringify(data.other.body.includes('另一回事') ? { same: false } : { same: true, topics: [{ id: data.topic.id, title: data.topic.title, summary: data.topic.title, body: [data.topic.body, data.other.body].join('\n'), facts: data.facts.map(fact => fact.id) }] });
            }
            else if (instruction.includes('筛选旧记忆')) {
                const data = JSON.parse(input);
                answer = JSON.stringify({ retire: data.items.filter(item => !worthKeeping('user', item.content)).map(item => ({ id: item.id, reason: '助手自述或一次性过程细节' })) });
            }
            res.setHeader('Content-Type', 'application/json');
            res.end(JSON.stringify({ choices: [{ message: { content: answer }, finish_reason: 'stop' }], usage: { prompt_tokens: 400, completion_tokens: 80, prompt_tokens_details: { cached_tokens: 100 } } }));
            return;
        }
        res.setHeader('Content-Type', 'text/event-stream');
        const script = scripts.shift();
        const delta = script && typeof script !== 'string' ? { role: 'assistant', tool_calls: [{ index: 0, id: 'call-' + requests.length, type: 'function', function: { name: 'broker', arguments: JSON.stringify({ action: script.action, ...script.args }) } }] } : { role: 'assistant', content: typeof script === 'string' ? script : answer };
        for (const frame of [{ choices: [{ index: 0, delta, finish_reason: null }] }, { choices: [{ index: 0, delta: {}, finish_reason: script && typeof script !== 'string' ? 'tool_calls' : 'stop' }], usage: { prompt_tokens: Math.max(400, Math.ceil(tokens(body) * usageScale)), completion_tokens: 20, prompt_tokens_details: { cached_tokens: 100 } } }])
            res.write(`data: ${JSON.stringify({ id: 'synthetic', object: 'chat.completion.chunk', ...frame })}\n\n`);
        res.end('data: [DONE]\n\n');
    });
    const close = () => new Promise(resolve => {
        server.close(() => resolve());
        server.closeAllConnections();
    });
    for (let attempt = 1;; attempt++) {
        await once(server.listen(0, '127.0.0.1'), 'listening');
        try {
            const address = server.address();
            if (!address || typeof address === 'string')
                throw new Error('Missing memory fixture address');
            const origin = `http://127.0.0.1:${address.port}`;
            // Windows can assign a port Fetch blocks. Probe the static model list before any chat request.
            const response = await probeFetch(origin + '/v1/models', { signal: AbortSignal.timeout(5000) });
            await response.arrayBuffer();
            if (!response.ok)
                throw new Error(`Memory fixture probe returned HTTP ${response.status}`);
            return {
                origin, requests, scripts, close,
                setOverride(fn) { override = fn; },
                setUsageScale(value) { usageScale = value; },
            };
        }
        catch (error) {
            await close();
            const badPort = error instanceof Error && error.cause instanceof Error && error.cause.message === 'bad port';
            if (!badPort || attempt >= 8)
                throw error;
        }
    }
}
