import { randomBytes } from 'node:crypto';
import { mkdtempSync, rmSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createPersonalApp } from './index.ts';
import { MemoryOrganizer, RequestDropped, TASK_ANSWER_MS, TASK_PICKUP_MS, TASK_QUIET_MS, TaskUndelivered, type TaskReport } from './memory-organizer.ts';

const BOT = 'muse';
function organizer() {
  const woken: string[] = [], reports: TaskReport[] = [], state = { chosen: BOT as string | undefined, reachable: true };
  const it = new MemoryOrganizer({ chosen: () => state.chosen, reachable: () => state.reachable, wake: (_bot, chat) => { woken.push(chat); }, report: (_bot, _task, details) => { reports.push(details); } });
  return { it, woken, reports, state };
}
const ask = (it: MemoryOrganizer, content: string, more: Partial<Parameters<MemoryOrganizer['request']>[0]> = {}) => {
  const result = it.request({ instruction: '提取事实', content, ...more });
  result.catch(() => {});
  return result;
};
/** Everything the bot reads, page by page. */
function readAll(it: MemoryOrganizer, chat: string) {
  const texts: string[] = [];
  for (let more = true; more;) {
    const page = it.read(BOT, chat, 30);
    texts.push(...page.messages.map((message) => message.text));
    more = page.hasMore;
  }
  return texts;
}

describe('memory work for an external bot', () => {
  beforeEach(() => { vi.useFakeTimers(); });
  afterEach(() => { vi.useRealTimers(); });

  it('gathers requests into one task, shows it once and settles each answer', async () => {
    const { it: desk, woken } = organizer();
    const first = ask(desk, '甲'), second = ask(desk, '乙');
    expect(woken).toEqual([]);
    vi.advanceTimersByTime(15_000);
    expect(woken).toHaveLength(1);
    const chat = desk.unread(BOT)!;
    expect(chat).toBe(woken[0]);
    expect(desk.unread('other')).toBeUndefined();
    const texts = readAll(desk, chat);
    expect(texts[0]).toContain('知识库 › 高级');
    expect(texts[0]).not.toContain('长期记忆设置');
    expect(texts.filter((text) => text.includes('提取事实'))).toHaveLength(1);
    expect(texts.join('\n')).toContain('第 2 件');
    expect(desk.unread(BOT)).toBeUndefined();
    expect(desk.submit(BOT, chat, '{"results":{"1":{"a":1}}}')).toMatchObject({ ok: true, done: false, remaining: [2] });
    expect(await first).toBe('{"a":1}');
    expect(desk.submit(BOT, chat, { results: [{ id: 2, result: { b: 2 } }] })).toMatchObject({ ok: true, done: true });
    expect(await second).toBe('{"b":2}');
    expect(desk.submit(BOT, chat, '{}')).toMatchObject({ done: true });
  });

  it('splits long material into pages without losing any of it', () => {
    const { it: desk, woken } = organizer(), content = '页'.repeat(20_000);
    void ask(desk, content);
    vi.advanceTimersByTime(15_000);
    const texts = readAll(desk, woken[0]!);
    expect(texts.join('').match(/页/g)).toHaveLength(20_000);
    expect(Math.max(...texts.map((text) => text.length))).toBeLessThan(6_100);
  });

  it('returns what is wrong with an answer and leaves it to the model after three attempts', async () => {
    const { it: desk, woken } = organizer();
    const good = ask(desk, '甲'), bad = ask(desk, '乙', { check: () => { throw new Error('来源不存在'); } });
    vi.advanceTimersByTime(15_000);
    const answer = '{"results":{"1":{},"2":{}}}';
    expect(desk.submit(BOT, woken[0]!, answer)).toMatchObject({ ok: false, errors: ['第 2 件：来源不存在'], remaining: [2] });
    desk.submit(BOT, woken[0]!, answer);
    expect(desk.submit(BOT, woken[0]!, answer)).toMatchObject({ done: true });
    await expect(good).resolves.toBe('{}');
    await expect(bad).rejects.toBeInstanceOf(TaskUndelivered);
    expect(desk.ready()).toBe(BOT);
  });

  it('shows neither material nor instruction of a request that no longer stands', async () => {
    const { it: desk, woken } = organizer();
    let live = true;
    const gone = ask(desk, '旧页面', { instruction: '含有已删标题的说明', live: () => live }), kept = ask(desk, '乙');
    vi.advanceTimersByTime(15_000);
    live = false;
    const texts = readAll(desk, woken[0]!).join('\n');
    expect(texts).not.toContain('旧页面');
    expect(texts).not.toContain('已删标题');
    expect(texts).toContain('提取事实');
    await expect(gone).rejects.toBeInstanceOf(RequestDropped);
    expect(desk.submit(BOT, woken[0]!, '{"results":{"1":{},"2":{}}}')).toMatchObject({ ok: true, done: true });
    await expect(kept).resolves.toBe('{}');
  });

  it('hands what the bot skips to the model at once and keeps giving it work', async () => {
    const { it: desk, woken, reports } = organizer();
    const kept = ask(desk, '甲'), skipped = ask(desk, '机密资料');
    vi.advanceTimersByTime(15_000);
    readAll(desk, woken[0]!);
    expect(desk.submit(BOT, woken[0]!, '{"skip":[2]}')).toMatchObject({ ok: true, done: false, remaining: [1] });
    await expect(skipped).rejects.toBeInstanceOf(TaskUndelivered);
    expect(desk.submit(BOT, woken[0]!, '{"results":{"1":{}}}')).toMatchObject({ ok: true, done: true });
    await expect(kept).resolves.toBe('{}');
    expect(reports).toMatchObject([{ outcome: 'done', requests: 2, accepted: 1, skipped: 1, errors: [] }]);
    expect(JSON.stringify(reports)).not.toContain('机密');

    const all = ask(desk, '丙');
    vi.advanceTimersByTime(15_000);
    expect(desk.submit(BOT, woken[1]!, { skip: 1 })).toMatchObject({ ok: true, done: true });
    await expect(all).rejects.toBeInstanceOf(TaskUndelivered);
    expect(desk.ready()).toBe(BOT);
  });

  it('waits while the bot is at work, but not beyond the limit for a whole task', async () => {
    const { it: desk, woken, reports } = organizer();
    const slow = ask(desk, '甲');
    vi.advanceTimersByTime(15_000);
    for (let at = 0; at < TASK_ANSWER_MS; at += TASK_QUIET_MS / 2) {
      expect(desk.read(BOT, woken[0]!, 30).messages).not.toEqual([]);
      vi.advanceTimersByTime(TASK_QUIET_MS / 2);
    }
    expect(desk.read(BOT, woken[0]!, 30).messages).toEqual([]);
    await expect(slow).rejects.toBeInstanceOf(TaskUndelivered);
    expect(reports).toMatchObject([{ outcome: 'overdue', tookMs: TASK_ANSWER_MS }]);
  });

  it('gives a task back when the bot does not come or does not answer, and then rests', async () => {
    const { it: desk, woken, reports } = organizer();
    const missed = ask(desk, '甲');
    vi.advanceTimersByTime(15_000 + TASK_PICKUP_MS);
    await expect(missed).rejects.toBeInstanceOf(TaskUndelivered);
    expect(desk.ready()).toBeUndefined();
    vi.advanceTimersByTime(10 * 60_000);
    expect(desk.ready()).toBe(BOT);
    const unanswered = ask(desk, '乙');
    vi.advanceTimersByTime(15_000);
    desk.read(BOT, woken[1]!, 30);
    vi.advanceTimersByTime(TASK_QUIET_MS - 1);
    expect(desk.submit(BOT, woken[1]!, '不是 JSON')).toMatchObject({ ok: false, done: false });
    vi.advanceTimersByTime(TASK_QUIET_MS - 1);
    expect(desk.ready()).toBe(BOT);
    vi.advanceTimersByTime(1);
    await expect(unanswered).rejects.toBeInstanceOf(TaskUndelivered);
    expect(desk.ready()).toBeUndefined();
    expect(reports).toMatchObject([{ outcome: 'missed', pickedUpMs: null }, { outcome: 'quiet', pickedUpMs: 0, errors: ['无法解析'] }]);
  });

  it('keeps one task open at a time and drops cancelled requests', async () => {
    const { it: desk, woken } = organizer(), abort = new AbortController();
    const cancelled = ask(desk, '甲', { signal: abort.signal });
    vi.advanceTimersByTime(15_000);
    const next = ask(desk, '乙');
    vi.advanceTimersByTime(120_000);
    expect(woken).toHaveLength(1);
    abort.abort();
    expect(desk.read(BOT, woken[0]!, 30).messages).toEqual([]);
    await expect(cancelled).rejects.not.toBeInstanceOf(TaskUndelivered);
    vi.advanceTimersByTime(15_000);
    expect(woken).toHaveLength(2);
    expect(desk.ready()).toBe(BOT);
    desk.cancel();
    await expect(next).rejects.not.toBeInstanceOf(TaskUndelivered);
    expect(desk.unread(BOT)).toBeUndefined();
  });
});

it('gives the extraction to a paired bot through its inbox and stores what it answers, without any model', async () => {
  const dir = mkdtempSync(path.join(os.tmpdir(), 'nex-organizer-')), token = 'synthetic-token';
  const app = await createPersonalApp({ dir, key: randomBytes(32), token, identity: false, memoryRuntime: false, hostDevice: false });
  try {
    const call = async (route: string, headers: Record<string, string>, body?: unknown) => {
      const reply = await fetch(app.origin + route, { method: body === undefined ? 'GET' : 'POST', headers: { 'Content-Type': 'application/json', ...headers }, ...(body === undefined ? {} : { body: JSON.stringify(body) }) });
      expect(reply.status, route).toBe(200);
      return await reply.json() as Record<string, any>;
    };
    const { code } = await call('/api/external-bots/pair/start', { Authorization: `Bearer ${token}` }, { platform: 'muse', name: '整理员' });
    const muse = await call('/api/ext/v1/pair', {}, { code, platform: 'muse', name: '整理员' });
    const asBot = { Authorization: `Bearer ${muse.token}` };

    const memory = app.runtime.memory.personal, bot = app.store.createBot('合成助手');
    clearInterval(memory.timer);
    memory.organizer!.gatherMs = 10;
    memory.saveGlobal({ version: memory.globalSettings().version, enabled: true, organizerBotId: muse.botId });
    expect(memory.summary()).toMatchObject({ organizerBotId: muse.botId, organizers: [{ id: muse.botId, name: '整理员' }] });

    // A single new message is held back until it is half an hour old.
    app.agents.publish(bot, 'user', 'message', '记住：审批卡片放在右侧', 'organizer-1');
    const round = async () => {
      app.store.run('UPDATE assistant_memory_settings SET next_attempt=0 WHERE bot_id=?', bot);
      await memory.flush();
    };
    // The first round only finds that there is nothing to move over from an earlier memory version.
    await round();
    await round();
    await vi.waitFor(() => { expect(memory.busy(bot)).toBe(false); }, 5_000);
    expect((await call('/api/ext/v1/inbox', asBot)).chats).toEqual([]);
    app.store.run('UPDATE agent_messages SET created_at=created_at-3600000 WHERE bot_id=?', bot);
    await round();
    await vi.waitFor(async () => { expect((await call('/api/ext/v1/signal', { 'X-NexBot-Signal-Key': muse.signalKey })).wake).toBe(true); }, 5_000);

    const [chat] = (await call('/api/ext/v1/inbox', asBot)).chats;
    expect(chat).toMatchObject({ kind: 'task', unread: 1 });
    const messages = `/api/ext/v1/chats/${encodeURIComponent(chat.chatId)}/messages`;
    const texts = (await call(messages, asBot)).messages.map((message: { text: string }) => message.text) as string[];
    const material = texts.find((text) => text.startsWith('第 1 件'))!, [source] = JSON.parse(material.slice(material.indexOf('\n') + 1));
    const item = { speaker: 'user', about: 'user', category: 'rule', title: '审批卡片位置', content: '审批卡片放在右侧', sources: ['unknown'], isPermissionGrant: false };
    const send = (sources: string[]) => call(messages, asBot, { text: JSON.stringify({ results: { 1: { items: [{ ...item, sources }] } } }) });
    expect(await send(['unknown'])).toMatchObject({ ok: false, done: false, remaining: [1] });
    expect(await send([source.id])).toMatchObject({ ok: true, done: true });
    await vi.waitFor(() => { expect(memory.rows(bot).map((row) => row.content)).toContain('审批卡片放在右侧'); }, 5_000);
    expect(app.store.get("SELECT model,status FROM assistant_usage WHERE bot_id=? AND purpose='retain'", bot)).toMatchObject({ model: '整理员', status: 'succeeded' });
  } finally {
    await app.close();
    rmSync(dir, { recursive: true, force: true });
  }
}, 30_000);
