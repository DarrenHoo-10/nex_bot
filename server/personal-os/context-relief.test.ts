import { expect, it } from 'vitest';
import { SessionManager } from '@earendil-works/pi-coding-agent';
import { canReusePrefix, contextPressure, reductionLimits, tailCut } from './context-tools.ts';
import { localContext, splitHistoryItems } from './context-relief.ts';
import { tokens } from './token-estimate.ts';

it('stages active work independently of the idle threshold, retaining both capacity guards', () => {
  const config = { contextWindow: 256000, maxOutputTokens: 32000, contextBudget: 8000 };
  const limits = reductionLimits(config);
  const stage = (n: number) => contextPressure(n, config.contextWindow, limits);
  expect([153599, 153600, 191999, 192000, 217599, 217600, 230399, 230400].map(stage))
    .toEqual(['none', 'tidy', 'tidy', 'fold', 'fold', 'urgent', 'urgent', 'overflow']);
  expect(contextPressure(230400, config.contextWindow, { ...limits, calibration: .3 })).toBe('overflow');
  expect(contextPressure(120000, config.contextWindow, { ...limits, hard: 120000 })).toBe('overflow');
  expect(contextPressure(160000, config.contextWindow, { ...limits, calibration: 1.25 })).toBe('fold');
});

it('does not assume an expired, future, missing or insignificant receipt is a reusable prefix', () => {
  const now = 1_000_000;
  expect(canReusePrefix(undefined, 20000, now)).toBe(false);
  expect(canReusePrefix({ at: now, tokens: 100 }, 20000, now)).toBe(false);
  expect(canReusePrefix({ at: now - 300000, tokens: 20000 }, 20000, now)).toBe(false);
  expect(canReusePrefix({ at: now + 1, tokens: 20000 }, 20000, now)).toBe(false);
  expect(canReusePrefix({ at: now - 1000, tokens: 18000 }, 20000, now)).toBe(true);
});

it('keeps the end of a single huge source and fits every escaped JSON chunk without tearing Unicode pairs', () => {
  const content = ('正文"\\\n😀').repeat(3000) + 'END-OF-SOURCE';
  const pieces = splitHistoryItems([{ ref: 'entry:a', role: 'user', content }], 1024);
  expect(pieces.length).toBeGreaterThan(2);
  expect(pieces.every(part => part.ref === 'entry:a' && tokens(part) <= 1024)).toBe(true);
  expect(pieces.every(part => !/[\uD800-\uDBFF]$/u.test(String(part.content)))).toBe(true);
  expect(pieces.map(part => part.content).join('')).toBe(content);
});

it('protects steering, retrieved sources and the whole latest tool group even in local-only recovery', () => {
  const manager = SessionManager.inMemory('/context-relief');
  const input = (id: string) => manager.appendCustomMessageEntry('nex.input', 'USER-' + id, false, { inputId: id });
  const calls = (...ids: string[]) => {
    manager.appendMessage({ role: 'assistant', stopReason: 'toolUse', timestamp: 1, content: ids.map(id => ({
      type: 'toolCall', name: 'broker', id, arguments: id === 'read'
        ? { action: 'memory.search', query: 'entry:original' } : { action: 'device.info' },
    })) } as never);
    for (const id of ids) manager.appendMessage({
      role: 'toolResult', toolCallId: id, toolName: 'broker', timestamp: 2, isError: id === 'old',
      content: [{ type: 'text', text: 'BODY-' + id + '数据'.repeat(2000) }],
    });
  };
  input('past');
  manager.appendMessage({ role: 'assistant', content: [{ type: 'text', text: 'EARLY-REPLY' + '历史'.repeat(4000) }], stopReason: 'stop', timestamp: 3 } as never);
  input('active');
  calls('old', 'read');
  input('steer');
  calls('latest-a', 'latest-b');
  const original = JSON.stringify(manager.getEntries());
  const items = manager.buildSessionProjection().entries;
  const starts = items.map(item => item.sourceEntry);
  const current = tailCut(starts, 0, undefined, new Set(['active', 'steer']));
  expect(starts[current]).toMatchObject({ content: 'USER-active' });
  const reduced = localContext(items, current, 100000);
  const text = JSON.stringify(reduced);
  for (const term of ['USER-past', 'USER-active', 'USER-steer', 'BODY-read', 'BODY-latest-a', 'BODY-latest-b', '失败', 'entry:']) {
    expect(text).toContain(term);
  }
  expect(text).not.toMatch(/BODY-old|EARLY-REPLY/);
  expect(reduced.filter(m => m.role === 'toolResult').map(m => m.toolCallId)).toEqual(['old', 'read', 'latest-a', 'latest-b']);
  expect(JSON.stringify(manager.getEntries())).toBe(original);
});

it('also protects entry: originals retrieved via memory.source(ref)', () => {
  const manager = SessionManager.inMemory('/context-relief-source');
  const input = (id: string) => manager.appendCustomMessageEntry('nex.input', 'USER-' + id, false, { inputId: id });
  const calls = (...ids: string[]) => {
    manager.appendMessage({ role: 'assistant', stopReason: 'toolUse', timestamp: 1, content: ids.map(id => ({
      type: 'toolCall', name: 'broker', id, arguments: id === 'read-source'
        ? { action: 'memory.source', ref: 'entry:original' } : { action: 'device.info' },
    })) } as never);
    for (const id of ids) manager.appendMessage({
      role: 'toolResult', toolCallId: id, toolName: 'broker', timestamp: 2, isError: false,
      content: [{ type: 'text', text: 'BODY-' + id + '数据'.repeat(2000) }],
    });
  };
  input('active');
  calls('old', 'read-source');
  input('steer');
  calls('latest');
  const items = manager.buildSessionProjection().entries;
  const starts = items.map(item => item.sourceEntry);
  const current = tailCut(starts, 0, undefined, new Set(['active', 'steer']));
  const reduced = localContext(items, current, 100000);
  const text = JSON.stringify(reduced);
  expect(text).toContain('BODY-read-source');
  expect(text).toContain('memory.source');
  expect(text).not.toContain('BODY-old');
});
