import { expect, it } from 'vitest';
import { SessionManager } from '@earendil-works/pi-coding-agent';
import { collapseToolResult, contextPressure, entryText, handoverKeepCut, imageMarkers, reductionLimits, tailCut } from './context-tools.ts';
import { isContextOverflow, localContext } from './context-relief.ts';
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

it('uses calibrated capacity when calibration is trusted and >= 0.4, keeping the 90% raw net otherwise', () => {
  const config = { contextWindow: 256000, maxOutputTokens: 32000 };
  const trusted = reductionLimits({ ...config, calibration: 0.687, calibrationTrusted: true });
  expect(trusted.calibrationTrusted).toBe(true);
  // Raw 242,000 exceeds 90% (230,400), but calibrated 166,254 is ~64.9% -> tidy.
  expect(contextPressure(242000, config.contextWindow, trusted)).toBe('tidy');
  expect(contextPressure(290000, config.contextWindow, trusted)).toBe('fold');
  expect(contextPressure(320000, config.contextWindow, trusted)).toBe('urgent');
  expect(contextPressure(340000, config.contextWindow, trusted)).toBe('overflow');
  // Untrusted (<20 receipts) or ratio < 0.4 keeps the raw 90% safety net.
  const untrusted = reductionLimits({ ...config, calibration: 0.687, calibrationTrusted: false });
  expect(untrusted.calibrationTrusted).toBe(false);
  expect(contextPressure(230400, config.contextWindow, untrusted)).toBe('overflow');
  const tooLow = reductionLimits({ ...config, calibration: 0.39, calibrationTrusted: true });
  expect(tooLow.calibrationTrusted).toBe(false);
  expect(contextPressure(230400, config.contextWindow, tooLow)).toBe('overflow');
  expect(contextPressure(230400, config.contextWindow, { ...trusted, calibration: 0.39, calibrationTrusted: true })).toBe('overflow');
});

it('collapses tool results locally with status, head/tail, image markers, intact surrogate pairs and untouched originals', () => {
  const body = 'HEAD-BEGIN ' + '甲'.repeat(2000) + ' MIDDLE-SECRET ' + '乙'.repeat(2000) + ' TAIL-END';
  const ok = collapseToolResult('e1', { isError: false, content: [{ type: 'text', text: body }] });
  expect(ok).toBeDefined();
  const okText = ok![0].text;
  expect(okText).toContain('已返回');
  expect(okText).toContain(String(body.length));
  expect(okText).toContain('HEAD-BEGIN');
  expect(okText).toContain('TAIL-END');
  expect(okText).not.toContain('MIDDLE-SECRET');
  expect(okText).toContain('需要全文用 memory.source(ref="entry:e1") 分页读取，不要重新执行。');
  expect(tokens(ok)).toBeLessThan(tokens([{ type: 'text', text: body }]));

  const failed = collapseToolResult('e2', { isError: true, content: [{ type: 'text', text: body }] });
  expect(failed![0].text).toContain('失败');

  // Short results that do not shrink are not collapsed.
  expect(collapseToolResult('e-short', { isError: false, content: [{ type: 'text', text: '很短的结果' }] })).toBeUndefined();
  expect(collapseToolResult('e-small', { isError: false, content: [{ type: 'text', text: 'x'.repeat(1050) }] })).toBeUndefined();

  // Surrogate pairs straddling both the 500-char head cut and the 500-char tail cut stay well-formed.
  const pairText = 'a'.repeat(499) + '😀' + '中'.repeat(1500) + '😀' + 'b'.repeat(499);
  const collapsedPairs = collapseToolResult('e-pair', { isError: false, content: [{ type: 'text', text: pairText }] })!;
  expect(collapsedPairs).toBeDefined();
  expect(collapsedPairs[0].text).toContain('a'.repeat(499));
  expect(collapsedPairs[0].text).toContain('b'.repeat(499));
  expect(collapsedPairs[0].text).not.toMatch(/[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/);

  // Images keep imageMarkers and drop image bytes while preserving the original entry in SessionManager.
  const manager = SessionManager.inMemory('/collapse-original');
  manager.appendMessage({
    role: 'assistant', stopReason: 'toolUse', timestamp: 1,
    content: [{ type: 'toolCall', id: 'att-call', name: 'broker', arguments: { action: 'attachment.read', attachmentId: 'att-42' } }],
  } as never);
  const resultId = manager.appendMessage({
    role: 'toolResult', toolCallId: 'att-call', toolName: 'broker', timestamp: 2, isError: false,
    content: [{ type: 'text', text: body }, { type: 'image', data: 'iVBORw0KGgoAAAANSUhEUg==', mimeType: 'image/png' }],
  });
  const items = manager.buildSessionProjection().entries;
  const marker = imageMarkers(items);
  expect(marker('att-call')).toBe('[图片 attachment:att-42]');
  expect(marker('other-call')).toBe('[图片]');
  const resultMessage = items.find(item => item.sourceEntry.id === resultId)!.messages[0];
  if (resultMessage.role !== 'toolResult') throw new Error('expected toolResult');
  const withImage = collapseToolResult(resultId, resultMessage, marker('att-call'))!;
  expect(withImage).toBeDefined();
  expect(withImage[0].text).toContain('[图片 attachment:att-42]');
  expect(withImage.every(part => part.type === 'text')).toBe(true);
  manager.appendContextEdit(resultId, { content: withImage });
  expect(JSON.stringify(manager.buildSessionContext().messages)).not.toContain('MIDDLE-SECRET');
  expect(entryText(manager.getEntry(resultId)!)).toContain('MIDDLE-SECRET');
});

it('detects provider context overflow while rejecting rate limits, quota errors, ordinary 400s and completed replies', () => {
  expect(isContextOverflow({ stopReason: 'error', errorMessage: '400 prompt is too long: 213462 tokens > 200000 maximum' }, 200000, 400)).toBe(true);
  expect(isContextOverflow({ stopReason: 'error', errorMessage: "400 This model's maximum context length is 64000 tokens." }, 64000, 400)).toBe(true);
  expect(isContextOverflow({ stopReason: 'error', errorMessage: '413 {"error":{"type":"request_too_large"}}' }, 200000, 413)).toBe(true);
  expect(isContextOverflow({ stopReason: 'error', errorMessage: '400 Range of input length should be [1, 128000]' }, 128000, 400)).toBe(true);
  expect(isContextOverflow({ stopReason: 'length', usage: { input: 63800, cacheRead: 0, output: 0 } }, 64000)).toBe(true);

  expect(isContextOverflow({ stopReason: 'error', errorMessage: '429 Rate limit exceeded: too many tokens' }, 64000, 429)).toBe(false);
  expect(isContextOverflow({ stopReason: 'error', errorMessage: 'Rate limit exceeded: too many tokens' }, 64000)).toBe(false);
  expect(isContextOverflow({ stopReason: 'error', errorMessage: '400 insufficient_quota: token limit exceeded' }, 64000, 400)).toBe(false);
  expect(isContextOverflow({ stopReason: 'error', errorMessage: '402 credit balance is too low' }, 64000, 402)).toBe(false);
  expect(isContextOverflow({ stopReason: 'error', errorMessage: '400 invalid_request_error: temperature out of range' }, 64000, 400)).toBe(false);
  expect(isContextOverflow({ stopReason: 'stop', usage: { input: 70000, cacheRead: 0, output: 10 } }, 64000)).toBe(false);
  expect(isContextOverflow({ stopReason: 'aborted', errorMessage: 'prompt is too long' }, 64000)).toBe(false);
});

it('retains the larger of uncovered entries after lastEntry and the latest two complete turns without splitting tool pairs', () => {
  const manager = SessionManager.inMemory('/keep-cut');
  const addTurn = (label: string, withTool = false) => {
    const inp = manager.appendCustomMessageEntry('nex.input', `USER-${label}`, false, { inputId: label, hash: 'h', seq: 1 });
    if (withTool) {
      manager.appendMessage({ role: 'assistant', stopReason: 'toolUse', timestamp: 1, content: [{ type: 'toolCall', id: `call-${label}`, name: 'broker', arguments: { action: 'device.info' } }] } as never);
      manager.appendMessage({ role: 'toolResult', toolCallId: `call-${label}`, toolName: 'broker', timestamp: 2, isError: false, content: [{ type: 'text', text: `RESULT-${label}` }] });
    }
    const reply = manager.appendMessage({ role: 'assistant', content: [{ type: 'text', text: `REPLY-${label}` }], stopReason: 'stop', timestamp: 3 } as never);
    return { inp, reply };
  };
  const t1 = addTurn('t1');
  const t2 = addTurn('t2', true);
  const t3 = addTurn('t3');
  const t4 = addTurn('t4');
  manager.appendCustomMessageEntry('nex.input', 'USER-live', false, { inputId: 'live', hash: 'h', seq: 5 });
  const entries = manager.buildContextEntries();
  const proj = new Map(manager.buildSessionProjection().entries.map((item) => [item.sourceEntry.id, item.messages]));
  // Handover covered through t4: keeps latest 2 complete turns (t3, t4) plus live.
  const keepTwo = handoverKeepCut(entries, { lastEntryId: t4.reply, tailBudget: 50_000, projection: proj, protectedInputs: new Set(['live']) });
  expect(entries[keepTwo].id).toBe(t3.inp);
  // Handover covered through t1 only: uncovered t2..t4 is larger than 2 turns -> keeps from t2 start (never splits tool call/result).
  const keepUncovered = handoverKeepCut(entries, { lastEntryId: t1.reply, tailBudget: 50_000, projection: proj, protectedInputs: new Set(['live']) });
  expect(entries[keepUncovered].id).toBe(t2.inp);
  // Explicit new topic cuts right after covered range (live turn when up to date).
  const keepTopic = handoverKeepCut(entries, { lastEntryId: t4.reply, tailBudget: 50_000, projection: proj, protectedInputs: new Set(['live']), topicOnly: true });
  expect((entries[keepTopic] as { content?: string }).content).toBe('USER-live');
  // If covered mid-turn (e.g. toolCall inside t2), cut snaps back to t2's turn start, never between toolCall and toolResult.
  const t2Call = entries.find((entry) => entry.type === 'message' && entry.message.role === 'assistant' && entry.message.content.some((p) => p.type === 'toolCall'))!;
  const keepSnapped = handoverKeepCut(entries, { lastEntryId: t2Call.id, tailBudget: 50_000, projection: proj, protectedInputs: new Set(['live']) });
  expect(entries[keepSnapped].id).toBe(t2.inp);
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
