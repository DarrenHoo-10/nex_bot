import { mkdtempSync, rmSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { randomBytes } from 'node:crypto';
import { afterEach, describe, expect, it } from 'vitest';
import { createPersonalApp } from './index.ts';
import {
  CHUNK_MAX_CHARS,
  CHUNK_VECTOR_MIN_SIMILARITY,
  chunkDocument,
  chunkEmbedLines,
  embedPendingChunkLines,
  ensureDocumentsChunked,
  outlineDocument,
  pendingChunkLineEmbeddings,
  searchDocumentChunks,
  sliceDocument,
} from './document-chunks.ts';
import { findMemories, openForBot } from './memory-find.ts';
import { setDocumentShare } from './memory-shares.ts';
import { normalizeMemoryAction } from './policy.ts';
import { packVector } from './retrieval-index.ts';
import { hash, id, now } from './store.ts';
import { startFakePersonalMemory } from './testing/fake-personal-memory.ts';
import { startFakeRetrieval } from './testing/fake-retrieval.ts';

// All test fixtures use synthetic content only — no real chat transcripts or private data.

type App = Awaited<ReturnType<typeof createPersonalApp>>;
interface Fixture {
  root: string;
  app: App;
  chat: Awaited<ReturnType<typeof startFakePersonalMemory>>;
  fake: Awaited<ReturnType<typeof startFakeRetrieval>>;
  bot: string;
}

const fixtures: Fixture[] = [];
const APP = 'cli_chunk_fixture';
const GROUP_A = 'oc_chunk_group_a';
const GROUP_B = 'oc_chunk_group_b';

async function createFixture(): Promise<Fixture> {
  const root = mkdtempSync(path.join(os.tmpdir(), 'nex-chunks-'));
  const chat = await startFakePersonalMemory();
  const fake = await startFakeRetrieval();
  const app = await createPersonalApp({
    dir: root,
    key: randomBytes(32),
    token: 'synthetic-token',
    identity: false,
    memoryRuntime: false,
    hostDevice: false,
  });
  app.store.saveConfig({
    provider: 'openai',
    endpoint: chat.origin + '/v1',
    model: 'fixture-chat',
    apiKey: 'synthetic-only',
    contextWindow: 64000,
    maxOutputTokens: 4096,
  });
  clearInterval(app.runtime.memory.personal.timer);
  app.runtime.maintenanceIdle = 3_600_000;
  const bot = app.store.createBot('虚构测试助手');
  const connector = id();
  app.store.insert('personal_connectors', {
    id: connector,
    kind: 'feishu',
    ...app.store.scope(),
    name: '飞书',
    url: 'https://open.feishu.cn',
    transport: 'http',
    enabled: 1,
    version: 1,
    credential: null,
    tools_json: '[]',
    created_at: now(),
  });
  app.store.insert('personal_feishu_apps', {
    connector_id: connector,
    app_id: APP,
    brand: 'feishu',
    app_secret: 'synthetic',
    owner_open_id: 'ou_owner',
    bot_id: bot,
    created_at: now(),
  });
  for (const [chatId, name] of [[GROUP_A, '虚构甲群'], [GROUP_B, '虚构乙群']]) {
    app.store.insert('feishu_group_settings', { app_id: APP, chat_id: chatId, name, updated_at: now() });
  }
  const f = { root, app, chat, fake, bot };
  fixtures.push(f);
  return f;
}

afterEach(async () => {
  for (const { app, chat, fake, root } of fixtures.splice(0)) {
    await app.close();
    await chat.close();
    await fake.close();
    if (path.dirname(root) !== os.tmpdir() || !path.basename(root).startsWith('nex-chunks-')) {
      throw new Error('Unsafe cleanup');
    }
    rmSync(root, { recursive: true, force: true });
  }
});

describe('generic document chunking and section/chunk slicing', () => {
  it('splits headings, list items with nested content, table rows, and paragraphs while preserving blocks <= 800 chars', () => {
    const sample = [
      '# 虚构手册',
      '',
      '这是一段开头的普通说明，不超过八百字应当完整保留。',
      '',
      '## 常用回应',
      '- 虚构示例甲｜有人吐槽排期太紧时',
      '  - 补充说明：语气轻松即可',
      '- 虚构示例乙｜有人问午饭吃什么时',
      '',
      '## 对照表',
      '| 场景 | 建议动作 |',
      '| --- | --- |',
      '| 构建告警 | 先看日志再定位 |',
      '| 磁盘紧张 | 清理过期缓存 |',
      '',
      '## 超长自然段',
      '这是一句用来测试超过八百字自然段切分的虚构句子。'.repeat(50),
    ].join('\n');

    const chunks = chunkDocument(sample);
    expect(chunks.length).toBeGreaterThanOrEqual(6);
    expect(chunks.every((c) => c.content.length <= CHUNK_MAX_CHARS)).toBe(true);
    // List item with nested sub-bullet stays intact in one chunk
    const nested = chunks.find((c) => c.content.includes('虚构示例甲'));
    expect(nested?.content).toContain('补充说明：语气轻松即可');
    expect(nested?.headingPath).toBe('虚构手册 > 常用回应');
    // Table data rows split cleanly one row per chunk
    expect(chunks.some((c) => c.content.includes('构建告警') && !c.content.includes('磁盘紧张'))).toBe(true);
    expect(chunks.some((c) => c.content.includes('磁盘紧张') && !c.content.includes('构建告警'))).toBe(true);
    // Per-line embedding extraction strips list markers and keeps meaningful lines
    expect(chunkEmbedLines(nested!.content).map((l) => l.text)).toEqual([
      '虚构示例甲｜有人吐槽排期太紧时',
      '补充说明：语气轻松即可',
    ]);
  });

  it('supports TOC, section, chunk, and line-range slicing for long documents', () => {
    const doc = [
      '# 第一章 概览',
      '概览第一行',
      '概览第二行',
      '## 第二章 细节',
      ...Array.from({ length: 120 }, (_, i) => `- 虚构条目 ${i + 1}｜场景 ${i + 1}`),
      '## 第三章 结尾',
      '结尾说明行',
    ].join('\n');

    const outline = outlineDocument(doc, 500);
    expect(outline.sections.map((s) => s.title)).toEqual(['第一章 概览', '第二章 细节', '第三章 结尾']);
    expect(outline.totalChunks).toBeGreaterThan(1);

    const toc = sliceDocument(doc, { toc: true }, 500);
    expect(toc.mode).toBe('toc');
    expect(toc.content).toBeUndefined();
    expect(toc.sections).toHaveLength(3);

    const sec2 = sliceDocument(doc, { section: '第二章 细节' }, 500);
    expect(sec2.mode).toBe('section');
    expect(sec2.content).toContain('虚构条目 1｜场景 1');
    expect(sec2.content).not.toContain('结尾说明行');

    const chunk1 = sliceDocument(doc, { chunk: 1 }, 500);
    const chunk2 = sliceDocument(doc, { chunk: 2 }, 500);
    expect(chunk1.mode).toBe('chunk');
    expect(chunk2.mode).toBe('chunk');
    expect(chunk1.endLine!).toBeLessThan(chunk2.startLine!);

    const lines = sliceDocument(doc, { startLine: 2, endLine: 3 }, 500);
    expect(lines.content).toBe('概览第一行\n概览第二行');
  });
});

describe('long-document passage retrieval, permissions, incremental vectors, and backfill', () => {
  it('finds passages at the start, middle, and tail of a long document and returns exact excerpt and location', async () => {
    const { app, bot } = await createFixture();
    const lines = [
      '虚构说明开头，仅供测试语气。',
      '',
      '## 开头区',
      '- 虚构开头回应｜有人抱怨早起打卡',
      ...Array.from({ length: 80 }, (_, i) => `- 虚构填充条目甲${i}｜常规讨论场景甲${i}`),
      '',
      '## 中间区',
      '- 虚构中间回应｜有人吐槽周末临时加需求',
      ...Array.from({ length: 80 }, (_, i) => `- 虚构填充条目乙${i}｜常规讨论场景乙${i}`),
      '',
      '## 末尾区',
      '- 虚构末尾回应｜有人感叹夜宵太贵',
    ];
    const doc = app.runtime.memory.write(bot, { title: '虚构长列表文档', content: lines.join('\n'), scope: 'workspace' });
    const docId = String(doc.documentId);

    for (const [query, expectedLine, expectedHeading] of [
      ['有人抱怨早起打卡', '虚构开头回应｜有人抱怨早起打卡', '开头区'],
      ['有人吐槽周末临时加需求', '虚构中间回应｜有人吐槽周末临时加需求', '中间区'],
      ['有人感叹夜宵太贵', '虚构末尾回应｜有人感叹夜宵太贵', '末尾区'],
    ] as const) {
      const res = await findMemories(
        { store: app.store, retrieval: app.runtime.memory.retrieval, personal: app.runtime.memory.personal },
        { kind: 'bot', botId: bot, audience: 'private' },
        query,
      );
      expect(res.hits[0]?.id).toBe(docId);
      expect(res.botHits[0]?.excerpt).toContain(expectedLine);
      expect(res.botHits[0]?.location).toContain(expectedHeading);
      expect(res.botHits[0]?.conclusion).not.toContain('仅供测试语气');
    }

    // openForBot supports section / chunk / toc slicing as well as full reads
    const toc = openForBot(app.runtime.memory, app.runtime.episodes, { botId: bot, audience: 'private' }, `memory:${docId}`, { toc: true });
    expect(toc).toMatchObject({ mode: 'toc' });
    expect((toc.sections as Array<{ title: string }>).map((s) => s.title)).toContain('末尾区');

    const tailSection = openForBot(app.runtime.memory, app.runtime.episodes, { botId: bot, audience: 'private' }, `memory:${docId}`, { section: '末尾区' });
    expect(String(tailSection.content)).toContain('虚构末尾回应｜有人感叹夜宵太贵');
    expect(String(tailSection.content)).not.toContain('虚构开头回应');

    // normalizeMemoryAction forwards optional slicing params while preserving legacy behavior when omitted
    expect(normalizeMemoryAction({ action: 'memory.open', ref: `memory:${docId}`, section: '末尾区' })).toEqual({
      action: 'memory.read',
      documentId: `memory:${docId}`,
      section: '末尾区',
    });
  }, 60_000);

  it('returns up to 5 matched passages with exact locations when a long document has multiple hits', async () => {
    const { app, bot } = await createFixture();
    const lines = [
      '虚构条目集合说明。',
      '',
      '## 场景甲',
      '- 虚构回应甲一｜有人抱怨加班太晚',
      '- 虚构回应甲二｜有人抱怨加班没调休',
      ...Array.from({ length: 30 }, (_, i) => `- 虚构无关填充${i}｜常规天气闲聊${i}`),
      '',
      '## 场景乙',
      '- 虚构回应乙一｜有人抱怨加班改需求',
      '- 虚构回应乙二｜有人抱怨加班周末不休',
      '- 虚构回应乙三｜有人抱怨加班盒饭难吃',
      '- 虚构回应乙四｜有人抱怨加班打不到车',
      '- 虚构回应乙五｜有人抱怨加班没补贴',
    ];
    const doc = app.runtime.memory.write(bot, { title: '虚构多命中长文档', content: lines.join('\n'), scope: 'workspace' });
    const docId = String(doc.documentId);

    const res = await findMemories(
      { store: app.store, retrieval: app.runtime.memory.retrieval, personal: app.runtime.memory.personal },
      { kind: 'bot', botId: bot, audience: 'private' },
      '有人抱怨加班',
    );
    expect(res.hits[0]?.id).toBe(docId);
    expect(res.botHits[0]?.matches).toHaveLength(5);
    expect(res.hits[0]?.matches).toHaveLength(5);
    expect(res.botHits[0]?.excerpt).toBe(res.botHits[0]?.matches?.[0]?.excerpt);
    for (const match of res.botHits[0]?.matches ?? []) {
      expect(match.excerpt).toContain('有人抱怨加班');
      expect(match.location).toMatch(/第 \d+ 行/);
    }
    expect(res.agentText).toContain('有人抱怨加班');
    const matchedInText = (res.botHits[0]?.matches ?? []).filter((m) => res.agentText.includes(m.excerpt));
    expect(matchedInText).toHaveLength(5);
  }, 60_000);

  it('enforces L1/L2/L3 document access levels strictly in group chats and applies downgrades immediately', async () => {
    const { app, bot } = await createFixture();
    const doc = app.runtime.memory.write(bot, {
      title: '虚构群资料',
      content: '## 列表\n- 虚构测试金句｜有人问今天下不下雨',
      scope: 'workspace',
      accessLevel: 'L3',
    });
    const docId = String(doc.documentId);
    const groupA = { channel: 'feishu', appId: APP, chatId: GROUP_A };
    const groupB = { channel: 'feishu', appId: APP, chatId: GROUP_B };

    const findAsGroup = (group: typeof groupA, query: string) =>
      findMemories(
        { store: app.store, retrieval: app.runtime.memory.retrieval, personal: app.runtime.memory.personal },
        { kind: 'bot', botId: bot, audience: 'public', group },
        query,
      );

    // L3 (owner-only) -> no group can find it
    expect((await findAsGroup(groupA, '今天下不下雨')).hits).toEqual([]);
    expect((await findAsGroup(groupB, '今天下不下雨')).hits).toEqual([]);

    // L2 (internal / group) -> group chats can find it directly
    setDocumentShare(app.store, { documentId: docId, accessLevel: 'L2' }, 'app');
    const hitA = await findAsGroup(groupA, '今天下不下雨');
    expect(hitA.hits[0]?.id).toBe(docId);
    expect(hitA.botHits[0]?.excerpt).toContain('虚构测试金句');
    expect((await findAsGroup(groupB, '今天下不下雨')).hits[0]?.id).toBe(docId);

    // L1 (everyone) -> group chats can find it
    setDocumentShare(app.store, { documentId: docId, accessLevel: 'L1' }, 'app');
    expect((await findAsGroup(groupA, '今天下不下雨')).hits[0]?.id).toBe(docId);

    // Downgrade to L3 -> immediately invisible to groups
    setDocumentShare(app.store, { documentId: docId, accessLevel: 'L3' }, 'app');
    expect((await findAsGroup(groupA, '今天下不下雨')).hits).toEqual([]);
  }, 60_000);

  it('returns empty for unrelated serious queries instead of forcing low-similarity matches', async () => {
    const { app, bot, fake } = await createFixture();
    const doc = app.runtime.memory.write(bot, {
      title: '虚构轻松语录',
      content: '- 虚构轻松接话｜有人说周末想躺平\n- 虚构轻松接话二｜有人说咖啡喝完了',
      scope: 'workspace',
    });
    const docId = String(doc.documentId);
    const cfg = app.runtime.memory.retrieval.config;
    await cfg.save({ kind: 'embedding', baseUrl: fake.origin, model: 'fake-embed', enabled: true, version: cfg.view().embedding.version });

    // Seed orthogonal vectors: query -> [1, 0, 0, 0], chunks -> [0.1, 0.99, 0, 0] (dot = 0.1 < CHUNK_VECTOR_MIN_SIMILARITY)
    const chunks = app.store.all('SELECT chunk_index, content FROM document_chunks WHERE document_id=?', docId);
    const lowVec = Float32Array.of(0.1, Math.sqrt(1 - 0.01), 0, 0);
    for (const ch of chunks) {
      for (const line of chunkEmbedLines(String(ch.content))) {
        app.store.run(
          'INSERT OR REPLACE INTO document_chunk_vectors(document_id,chunk_index,line_index,model,dims,vector,line_hash,updated_at) VALUES(?,?,?,?,?,?,?,?)',
          docId,
          Number(ch.chunk_index),
          line.lineIndex,
          'fake-embed',
          4,
          packVector(lowVec),
          line.lineHash,
          now(),
        );
      }
    }

    const hits = searchDocumentChunks(app.store, [{ id: docId, content: String(app.runtime.memory.read(bot, docId).content) }], '请汇报季度财务报表合规审计进度', {
      queryVector: Float32Array.of(1, 0, 0, 0),
      model: 'fake-embed',
      minVectorSimilarity: CHUNK_VECTOR_MIN_SIMILARITY,
    });
    expect(hits).toEqual([]);

    // Also ensure incidental single 2-char bigram overlap on a long unrelated query does not fall back to the opening line.
    const multiDoc = app.runtime.memory.write(bot, {
      title: '虚构多段资料',
      content: '虚构说明第一句。\n\n## 第一节\n- 虚构条目甲｜电脑风扇起飞请系好安全带\n- 虚构条目乙｜明天的早睡永远在明天',
      scope: 'workspace',
    });
    const incidental = await findMemories(
      { store: app.store, retrieval: app.runtime.memory.retrieval, personal: app.runtime.memory.personal },
      { kind: 'bot', botId: bot, audience: 'private' },
      'SQLite WAL 模式下如何安全做在线备份',
    );
    expect(incidental.hits.map((h) => h.id)).not.toContain(String(multiDoc.documentId));
  }, 60_000);

  it('incrementally reuses unchanged line vectors on document edit and backfills legacy documents without chunks', async () => {
    const { app, bot, fake } = await createFixture();
    const cfg = app.runtime.memory.retrieval.config;
    await cfg.save({ kind: 'embedding', baseUrl: fake.origin, model: 'fake-embed', enabled: true, version: cfg.view().embedding.version });

    const doc = app.runtime.memory.write(bot, {
      title: '增量向量文档',
      content: '- 保留行甲｜场景甲\n- 保留行乙｜场景乙',
      scope: 'workspace',
    });
    const docId = String(doc.documentId);
    const embedCfg = cfg.embedding()!;
    const initialPending = pendingChunkLineEmbeddings(app.store, embedCfg.model, embedCfg.dimensions, 50, docId);
    expect(initialPending).toHaveLength(2);
    await embedPendingChunkLines(app.runtime.memory.retrieval, embedCfg, initialPending);
    expect(pendingChunkLineEmbeddings(app.store, embedCfg.model, embedCfg.dimensions, 50, docId)).toHaveLength(0);

    // Edit document adding one new line -> only the 1 new line should be pending; existing 2 lines reused by line_hash
    app.runtime.memory.write(bot, {
      documentId: docId,
      expectedVersion: 1,
      title: '增量向量文档',
      content: '- 保留行甲｜场景甲\n- 保留行乙｜场景乙\n- 新增行丙｜场景丙',
      scope: 'workspace',
    });
    const afterEditPending = pendingChunkLineEmbeddings(app.store, embedCfg.model, embedCfg.dimensions, 50, docId);
    expect(afterEditPending).toHaveLength(1);
    expect(afterEditPending[0]?.input).toContain('新增行丙');

    // Simulate a legacy document that existed before migration 137 (no rows in document_chunks)
    app.store.run('DELETE FROM document_chunk_vectors WHERE document_id=?', docId);
    app.store.run('DELETE FROM document_chunk_search WHERE document_id=?', docId);
    app.store.run('DELETE FROM document_chunks WHERE document_id=?', docId);
    const content = String(app.runtime.memory.read(bot, docId).content);
    expect(ensureDocumentsChunked(app.store, [{ id: docId, content }])).toBe(1);
    const found = searchDocumentChunks(app.store, [{ id: docId, content }], '新增行丙');
    expect(found[0]?.content).toContain('新增行丙｜场景丙');

    // Verify normal short documents and automatic memories do not regress
    const shortDoc = app.runtime.memory.write(bot, { title: '短备忘', content: '周四下午开项目同步会', scope: 'workspace' });
    const shortRes = await findMemories(
      { store: app.store, retrieval: app.runtime.memory.retrieval, personal: app.runtime.memory.personal },
      { kind: 'bot', botId: bot, audience: 'private' },
      '项目同步会',
    );
    expect(shortRes.hits[0]?.id).toBe(String(shortDoc.documentId));

    // Delete document -> trigger + explicit cleanup drop all chunk rows and vectors
    app.runtime.memory.remove(docId, 2);
    expect(Number(app.store.get('SELECT COUNT(*) n FROM document_chunks WHERE document_id=?', docId)!.n)).toBe(0);
    expect(Number(app.store.get('SELECT COUNT(*) n FROM document_chunk_vectors WHERE document_id=?', docId)!.n)).toBe(0);
    expect(hash('ok')).toHaveLength(64);
  }, 60_000);
});
