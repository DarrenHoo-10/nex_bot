import { isTurnStart } from './context-tools.ts';
import { tokens } from './token-estimate.ts';
/** Split an oversized item, including JSON escaping in the budget. Every piece points at its original. */
export function splitHistoryItems(source, budget) {
    return source.flatMap(item => {
        if (tokens(item) <= budget)
            return [item];
        const text = typeof item.content === 'string' ? item.content : JSON.stringify(item.content);
        const pieces = [];
        for (let offset = 0; offset < text.length;) {
            const part = (end) => ({ ...item, content: text.slice(offset, end), offset, totalChars: text.length });
            let low = offset, high = Math.min(text.length, offset + budget * 3);
            while (low < high) {
                const middle = Math.ceil((low + high) / 2);
                if (tokens(part(middle)) <= budget)
                    low = middle;
                else
                    high = middle - 1;
            }
            if (low < text.length && /[\uD800-\uDBFF]/u.test(text[low - 1]))
                low--;
            if (low <= offset)
                throw new Error('待整理内容超出模型窗口');
            pieces.push(part(low));
            offset = low;
        }
        return pieces;
    });
}
/** Keep the newest parallel calls and any explicitly retrieved originals of this task verbatim. */
export function protectedResults(items, current) {
    const protectedIds = new Set();
    let latest = -1;
    for (let i = current; i < items.length; i++) {
        for (const msg of items[i].messages)
            if (msg.role === 'assistant') {
                for (const part of msg.content)
                    if (part.type === 'toolCall') {
                        latest = i;
                        if (part.arguments.action === 'memory.search' && String(part.arguments.query).startsWith('entry:'))
                            protectedIds.add(part.id);
                    }
            }
    }
    return (index, callId) => index >= current && (index >= latest || protectedIds.has(callId));
}
/**
 * Last resort for one request only. Never append these edits to the transcript or claim a summary succeeded.
 * The next worker and idle maintenance can still summarize the originals. Preserve all user inputs, the
 * working note (in the separate prompt), previous compaction and live proposals/results.
 */
export function localContext(items, current, toFree) {
    const keep = protectedResults(items, current);
    const rows = items.map(item => item.messages.slice());
    for (let index = 0; index < items.length && toFree > 0; index++) {
        const { sourceEntry } = items[index];
        const message = rows[index][0];
        if (message?.role !== 'toolResult' || keep(index, message.toolCallId))
            continue;
        const text = `工具结果已临时收起（${message.isError ? '失败' : '已返回'}）。用 memory.search 查询 entry:${sourceEntry.id} 分页读取原文，不要重新执行。`;
        const content = [{ type: 'text', text }];
        const saving = tokens(message.content) - tokens(content);
        if (saving <= 0)
            continue;
        rows[index][0] = { ...message, content };
        toFree -= saving;
    }
    // Remove responses only in complete old turns, never break an assistant/tool pair.
    const starts = items.flatMap(({ sourceEntry }, i) => i < current && isTurnStart(sourceEntry) ? [i] : []);
    for (const [n, start] of starts.entries()) {
        if (toFree <= 0)
            break;
        const end = starts[n + 1] ?? current;
        const removed = [];
        const refs = [];
        let before = 0;
        for (let i = start; i < end; i++) {
            const message = rows[i][0];
            if (message?.role !== 'assistant' && message?.role !== 'toolResult')
                continue;
            removed.push(i);
            before += tokens(rows[i]);
            const status = message.role === 'toolResult' ? (message.isError ? '工具失败' : '工具已返回') : '助手';
            refs.push(`${status} entry:${items[i].sourceEntry.id}`);
        }
        if (!removed.length)
            continue;
        const pointer = {
            role: 'custom', customType: 'nex.deferred', display: false, timestamp: 0,
            content: '以上为历史请求，回复已临时收起。先用 memory.search 查原文，不要重复执行。' + refs.join('，'),
        };
        const saving = before - tokens(pointer);
        if (saving <= 0)
            continue;
        for (const i of removed)
            rows[i] = [];
        rows[removed[0]] = [pointer];
        toFree -= saving;
    }
    return rows.flat();
}
