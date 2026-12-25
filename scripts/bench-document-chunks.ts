/**
 * Synthetic 20,000-entry benchmark for document chunking, per-line vector storage size,
 * initial indexing time, and query latency.
 *
 * Usage (when user explicitly requests running benchmarks):
 *   node --experimental-transform-types scripts/bench-document-chunks.ts [--entries=20000] [--dims=1024]
 */
import { mkdtempSync, rmSync, statSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { performance } from 'node:perf_hooks';
import { randomBytes } from 'node:crypto';
import {
  chunkEmbedLines,
  chunkVectorCache,
  searchDocumentChunks,
  syncDocumentChunksTx,
} from '../server/personal-os/document-chunks.ts';
import { packVector } from '../server/personal-os/retrieval-index.ts';
import { CoreStore, hash, id, now } from '../server/personal-os/store.ts';

function parseIntArg(name: string, fallback: number): number {
  const prefix = `--${name}=`;
  const raw = process.argv.find((arg) => arg.startsWith(prefix))?.slice(prefix.length);
  const parsed = raw ? Number.parseInt(raw, 10) : fallback;
  return Number.isSafeInteger(parsed) && parsed > 0 ? parsed : fallback;
}

const TOTAL_ENTRIES = parseIntArg('entries', 20_000);
const DIMS = parseIntArg('dims', 1024);
const ENTRIES_PER_DOC = 1_200; // ~45,000 chars per synthetic document, matching continuation splits

function syntheticUnitVector(seed: number, dims: number): Float32Array {
  const vec = new Float32Array(dims);
  let norm = 0;
  for (let i = 0; i < dims; i++) {
    const val = Math.sin((seed + 1) * 12.9898 + (i + 1) * 78.233);
    vec[i] = val;
    norm += val * val;
  }
  const inv = 1 / Math.sqrt(norm || 1);
  for (let i = 0; i < dims; i++) vec[i] *= inv;
  return vec;
}

function buildSyntheticCorpus(total: number): Array<{ id: string; title: string; content: string }> {
  const themes = ['排期', '午饭', '通勤', '复盘', '天气', '周末', '咖啡', '版本', '会议', '调试'];
  const docs: Array<{ id: string; title: string; content: string }> = [];
  let created = 0;
  let part = 1;
  while (created < total) {
    const count = Math.min(ENTRIES_PER_DOC, total - created);
    const lines = [`# 虚构长文档 第 ${part} 篇`, ''];
    for (let i = 0; i < count; i++) {
      const idx = created + i + 1;
      const theme = themes[idx % themes.length]!;
      lines.push(`- 虚构回复条目编号${idx}：保持轻松心态处理${theme}问题｜有人提到第${idx}号${theme}场景时使用`);
    }
    docs.push({
      id: `bench-doc-${part}`,
      title: `虚构长文档 第 ${part} 篇`,
      content: lines.join('\n'),
    });
    created += count;
    part++;
  }
  return docs;
}

function main() {
  const dir = mkdtempSync(path.join(os.tmpdir(), 'nex-chunk-bench-'));
  const store = new CoreStore(dir, randomBytes(32), 'synthetic-bench');
  try {
    const docs = buildSyntheticCorpus(TOTAL_ENTRIES);
    const ts = now();

    // 1. Insert synthetic documents + build chunks & FTS5
    const tChunkStart = performance.now();
    store.transaction(() => {
      for (const doc of docs) {
        const digest = hash(doc.content);
        store.insert('memory_documents', {
          id: doc.id,
          ...store.scope(),
          scope: 'workspace',
          bot_id: null,
          title: doc.title,
          storage_key: `memory/${doc.id}`,
          content_hash: digest,
          source_json: JSON.stringify({ actor: 'bench', callId: null }),
          status: 'active',
          created_at: ts,
          updated_at: ts,
          version: 1,
        });
        store.run('INSERT INTO memory_content(document_id, content) VALUES(?, ?)', doc.id, doc.content);
        syncDocumentChunksTx(store, doc.id, doc.content, ts);
      }
    });
    const chunkMs = performance.now() - tChunkStart;

    // 2. Populate per-line synthetic vectors (measuring SQLite write throughput & DB size)
    const tVecStart = performance.now();
    let vectorCount = 0;
    let targetSeed = 0;
    const targetDocIndex = Math.floor(docs.length / 2);
    store.transaction(() => {
      for (let dIdx = 0; dIdx < docs.length; dIdx++) {
        const doc = docs[dIdx]!;
        const chunks = store.all(
          'SELECT chunk_index, content FROM document_chunks WHERE document_id=? ORDER BY chunk_index',
          doc.id,
        );
        for (const ch of chunks) {
          const lines = chunkEmbedLines(String(ch.content));
          for (const line of lines) {
            vectorCount++;
            if (dIdx === targetDocIndex && Number(ch.chunk_index) === Math.floor(chunks.length / 2)) {
              targetSeed = vectorCount;
            }
            const vec = syntheticUnitVector(vectorCount, DIMS);
            store.run(
              'INSERT INTO document_chunk_vectors(document_id,chunk_index,line_index,model,dims,vector,line_hash,updated_at) VALUES(?,?,?,?,?,?,?,?)',
              doc.id,
              Number(ch.chunk_index),
              line.lineIndex,
              'bench-embed',
              DIMS,
              packVector(vec),
              line.lineHash,
              ts,
            );
          }
        }
      }
    });
    const vecWriteMs = performance.now() - tVecStart;

    const dbPath = path.join(dir, 'core.db');
    const dbBytes = statSync(dbPath).size;
    const queryVec = syntheticUnitVector(targetSeed || 1, DIMS);
    const visibleDocs = docs.map((d) => ({ id: d.id, content: d.content }));

    // 3. Cold query (loads vectors from SQLite into ChunkVectorCache)
    chunkVectorCache(store).invalidate();
    const tCold = performance.now();
    const coldHits = searchDocumentChunks(store, visibleDocs, '排期场景', {
      queryVector: queryVec,
      model: 'bench-embed',
      limit: 5,
    });
    const coldMs = performance.now() - tCold;

    // 4. Warm queries (in-memory packed Float32Array dot products)
    const warmSamples: number[] = [];
    for (let i = 0; i < 10; i++) {
      const t0 = performance.now();
      searchDocumentChunks(store, visibleDocs, `第${(i + 1) * 1000}号`, {
        queryVector: queryVec,
        model: 'bench-embed',
        limit: 5,
      });
      warmSamples.push(performance.now() - t0);
    }
    const warmAvgMs = warmSamples.reduce((a, b) => a + b, 0) / warmSamples.length;

    const report = {
      entries: TOTAL_ENTRIES,
      documents: docs.length,
      dims: DIMS,
      vectorsStored: vectorCount,
      sqliteFileMB: Number((dbBytes / (1024 * 1024)).toFixed(2)),
      chunkAndFtsIndexMs: Number(chunkMs.toFixed(1)),
      vectorDbWriteMs: Number(vecWriteMs.toFixed(1)),
      coldQueryMs: Number(coldMs.toFixed(1)),
      warmQueryAvgMs: Number(warmAvgMs.toFixed(1)),
      cacheMemoryMB: Number((chunkVectorCache(store).bytes / (1024 * 1024)).toFixed(2)),
      topHitLocation: coldHits[0]?.location ?? null,
      runId: id(),
    };
    console.log(JSON.stringify(report, null, 2));
  } finally {
    store.close();
    rmSync(dir, { recursive: true, force: true });
  }
}

main();
