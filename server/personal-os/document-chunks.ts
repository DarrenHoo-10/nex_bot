import { looksSecret } from '../../shared/secrets.ts';
import { embedRequests, embedTexts, type EmbeddingSettings } from './embeddings.ts';
import { createPublicFetch } from './net-guard.ts';
import { documentVisibleSql, matchExpression, packVector, queryTerms, unpackVector } from './retrieval-index.ts';
import type { RetrievalConfig } from './retrieval-config.ts';
import type { Retrieval } from './retrieval.ts';
import { hash, now, type CoreStore, type Row } from './store.ts';
import { tokens } from './token-estimate.ts';

/** Chunks up to this length are kept intact; longer blocks split along lines or sentences. */
export const CHUNK_MAX_CHARS = 800;
/** Max characters embedded per line inside a chunk. */
export const EMBED_LINE_MAX_CHARS = 1000;
/** Default cosine similarity floor for vector-only chunk matches when no reranker scores them. */
export const CHUNK_VECTOR_MIN_SIMILARITY = 0.52;
/** Default character budget per slice when opening a document by chunk number. */
export const DEFAULT_OPEN_CHUNK_CHARS = 4000;
/** Dedicated cache budget for per-document line-vector matrices (kept separate from VectorCache). */
export const CHUNK_VECTOR_CACHE_BYTES = 256 * 1024 * 1024;
/** Default max matched chunks returned per document in `searchDocumentChunks` and `memory.find`. */
export const CHUNK_MAX_PER_DOC = 5;
const CHUNK_ROW_OVERHEAD = 96;
const CHUNK_RRF_K = 30;
const CHUNK_SCAN_LIMIT = 80;

export interface DocumentChunk {
  chunkIndex: number;
  headingPath: string;
  startLine: number;
  endLine: number;
  content: string;
  contentHash: string;
}

export interface ChunkEmbedLine {
  lineIndex: number;
  text: string;
  lineHash: string;
}

export interface DocumentSectionInfo {
  index: number;
  title: string;
  headingPath: string;
  startLine: number;
  endLine: number;
  chars: number;
}

export interface DocumentOutline {
  totalChars: number;
  totalLines: number;
  totalChunks: number;
  sections: DocumentSectionInfo[];
}

export interface DocumentOpenOptions {
  toc?: boolean;
  section?: string | number;
  chunk?: number;
  startLine?: number;
  endLine?: number;
}

export interface DocumentSliceResult {
  mode: 'full' | 'toc' | 'section' | 'chunk' | 'lines';
  content?: string;
  totalChars: number;
  totalLines: number;
  totalChunks: number;
  sections?: DocumentSectionInfo[];
  section?: DocumentSectionInfo;
  chunk?: number;
  startLine?: number;
  endLine?: number;
}

export interface ChunkSearchHit {
  documentId: string;
  chunkIndex: number;
  headingPath: string;
  startLine: number;
  endLine: number;
  content: string;
  location: string;
  score: number;
  vectorSimilarity?: number;
  bm25Score?: number;
  stages: string[];
}

export interface PendingChunkLineEmbedding {
  documentId: string;
  documentVersion: number;
  chunkIndex: number;
  lineIndex: number;
  input: string;
  lineHash: string;
}

const HEADING_RE = /^\s{0,3}(#{1,6})\s+(.+?)\s*#*\s*$/;
const FENCE_RE = /^\s*(`{3,}|~{3,})/;
const LIST_ITEM_RE = /^(\s*)(?:[-*+]|\d+[.)])\s+/;
const TABLE_SEP_RE = /^\s*\|?\s*:?-{3,}:?\s*(?:\|\s*:?-{3,}:?\s*)+\|?\s*$/;
const HR_RE = /^\s*(?:[-*_]\s*){3,}$/;

function isTableRow(line: string): boolean {
  const trimmed = line.trim();
  return trimmed.includes('|') && !HEADING_RE.test(line);
}

function splitLongLine(text: string, maxChars: number): string[] {
  if (text.length <= maxChars) return [text];
  const parts: string[] = [];
  let rest = text;
  while (rest.length > maxChars) {
    const window = rest.slice(0, maxChars);
    let cut = -1;
    for (let i = window.length - 1; i >= Math.floor(maxChars * 0.5); i--) {
      const ch = window[i]!;
      if (ch === '。' || ch === '！' || ch === '？' || ch === '；' || ch === '.' || ch === '!' || ch === '?' || ch === ';' || ch === ' ') {
        cut = i + 1;
        break;
      }
    }
    if (cut <= 0) cut = maxChars;
    const head = rest.slice(0, cut).trimEnd();
    if (head) parts.push(head);
    rest = rest.slice(cut).trimStart();
  }
  if (rest) parts.push(rest);
  return parts;
}

interface RawBlock {
  headingPath: string;
  startLine: number;
  endLine: number;
  lines: string[];
}

/**
 * Splits a Markdown or plain-text document into structural chunks:
 * headings, list items (with indented sub-items), table rows, fenced code blocks, and paragraphs.
 * Any block <= CHUNK_MAX_CHARS (800) stays intact; longer blocks split along line/sentence boundaries.
 */
export function chunkDocument(rawContent: string, maxChars = CHUNK_MAX_CHARS): DocumentChunk[] {
  const normalized = rawContent.replace(/\r\n?/g, '\n');
  if (!normalized.trim()) return [];
  const allLines = normalized.split('\n');
  const blocks: RawBlock[] = [];
  const headingStack: Array<{ level: number; text: string }> = [];

  const currentHeadingPath = () => headingStack.map((h) => h.text).join(' > ');
  const pushBlock = (headingPath: string, startLine: number, endLine: number, lines: string[]) => {
    const text = lines.join('\n').trim();
    if (!text) return;
    blocks.push({ headingPath, startLine, endLine, lines });
  };

  let i = 0;
  while (i < allLines.length) {
    const line = allLines[i]!;
    const trimmed = line.trim();
    if (!trimmed || HR_RE.test(line)) {
      i++;
      continue;
    }

    // 1. Fenced code block
    const fenceMatch = FENCE_RE.exec(line);
    if (fenceMatch) {
      const mark = fenceMatch[1]!;
      const start = i;
      i++;
      while (i < allLines.length) {
        const closeMatch = FENCE_RE.exec(allLines[i]!);
        i++;
        if (closeMatch && closeMatch[1]![0] === mark[0] && closeMatch[1]!.length >= mark.length) break;
      }
      pushBlock(currentHeadingPath(), start + 1, i, allLines.slice(start, i));
      continue;
    }

    // 2. Markdown heading
    const headingMatch = HEADING_RE.exec(line);
    if (headingMatch) {
      const level = headingMatch[1]!.length;
      const title = headingMatch[2]!.trim();
      while (headingStack.length && headingStack.at(-1)!.level >= level) headingStack.pop();
      headingStack.push({ level, text: title });
      // Keep a heading as its own block only when no body follows before the next heading/EOF.
      let look = i + 1;
      while (look < allLines.length && (!allLines[look]!.trim() || HR_RE.test(allLines[look]!))) look++;
      if (look >= allLines.length || HEADING_RE.test(allLines[look]!)) {
        pushBlock(currentHeadingPath(), i + 1, i + 1, [line.trimEnd()]);
      }
      i++;
      continue;
    }

    // 3. Markdown table (header + separator + data rows -> one chunk per data row)
    if (i + 1 < allLines.length && isTableRow(line) && TABLE_SEP_RE.test(allLines[i + 1]!)) {
      const header = line.trim();
      const hp = currentHeadingPath();
      const headerLineNo = i + 1;
      i += 2;
      let hadDataRow = false;
      while (i < allLines.length && allLines[i]!.trim() && isTableRow(allLines[i]!) && !FENCE_RE.test(allLines[i]!)) {
        const rowText = allLines[i]!.trim();
        hadDataRow = true;
        const combined = header.length + rowText.length + 1 <= maxChars ? `${header}\n${rowText}` : rowText;
        pushBlock(hp, i + 1, i + 1, combined.split('\n'));
        i++;
      }
      if (!hadDataRow) pushBlock(hp, headerLineNo, headerLineNo, [header]);
      continue;
    }

    // 4. List item (keeps indented sub-items / continuations together as one unit)
    const listMatch = LIST_ITEM_RE.exec(line);
    if (listMatch) {
      const baseIndent = listMatch[1]!.replace(/\t/g, '  ').length;
      const start = i;
      const hp = currentHeadingPath();
      i++;
      while (i < allLines.length) {
        const next = allLines[i]!;
        if (!next.trim()) {
          // Allow a blank line inside a multi-paragraph list item only if the following line is indented deeper.
          let peek = i + 1;
          while (peek < allLines.length && !allLines[peek]!.trim()) peek++;
          if (peek < allLines.length) {
            const peekIndent = (/^(\s*)/.exec(allLines[peek]!)?.[1] ?? '').replace(/\t/g, '  ').length;
            if (peekIndent > baseIndent && !HEADING_RE.test(allLines[peek]!)) {
              i++;
              continue;
            }
          }
          break;
        }
        if (HEADING_RE.test(next) || HR_RE.test(next)) break;
        const nextIndent = (/^(\s*)/.exec(next)?.[1] ?? '').replace(/\t/g, '  ').length;
        const nextList = LIST_ITEM_RE.exec(next);
        if (nextList && nextIndent <= baseIndent) break;
        if (FENCE_RE.test(next) && nextIndent <= baseIndent) break;
        if (nextIndent <= baseIndent && !nextList) break;
        i++;
      }
      let end = i;
      while (end > start + 1 && !allLines[end - 1]!.trim()) end--;
      pushBlock(hp, start + 1, end, allLines.slice(start, end));
      continue;
    }

    // 5. Regular paragraph (consecutive non-empty plain lines)
    const start = i;
    const hp = currentHeadingPath();
    i++;
    while (i < allLines.length) {
      const next = allLines[i]!;
      if (
        !next.trim() ||
        HR_RE.test(next) ||
        HEADING_RE.test(next) ||
        FENCE_RE.test(next) ||
        LIST_ITEM_RE.test(next) ||
        (i + 1 < allLines.length && isTableRow(next) && TABLE_SEP_RE.test(allLines[i + 1]!))
      ) {
        break;
      }
      i++;
    }
    pushBlock(hp, start + 1, i, allLines.slice(start, i));
  }

  // Enforce maxChars per chunk while keeping blocks <= maxChars intact.
  const chunks: DocumentChunk[] = [];
  for (const block of blocks) {
    const joined = block.lines.join('\n').trim();
    if (!joined) continue;
    if (joined.length <= maxChars) {
      chunks.push({
        chunkIndex: chunks.length,
        headingPath: block.headingPath,
        startLine: block.startLine,
        endLine: block.endLine,
        content: joined,
        contentHash: hash(`${block.headingPath}\0${joined}`),
      });
      continue;
    }

    let acc: string[] = [];
    let accLen = 0;
    let partStart = block.startLine;
    const flush = (endLine: number) => {
      const content = acc.join('\n').trim();
      if (content) {
        chunks.push({
          chunkIndex: chunks.length,
          headingPath: block.headingPath,
          startLine: partStart,
          endLine,
          content,
          contentHash: hash(`${block.headingPath}\0${content}`),
        });
      }
      acc = [];
      accLen = 0;
    };

    for (let idx = 0; idx < block.lines.length; idx++) {
      const rawLine = block.lines[idx]!;
      const lineNo = block.startLine + idx;
      if (rawLine.length > maxChars) {
        if (acc.length) flush(lineNo - 1);
        for (const piece of splitLongLine(rawLine, maxChars)) {
          chunks.push({
            chunkIndex: chunks.length,
            headingPath: block.headingPath,
            startLine: lineNo,
            endLine: lineNo,
            content: piece,
            contentHash: hash(`${block.headingPath}\0${piece}`),
          });
        }
        partStart = lineNo + 1;
        continue;
      }
      const nextLen = acc.length ? accLen + 1 + rawLine.length : rawLine.length;
      if (acc.length && nextLen > maxChars) {
        flush(lineNo - 1);
        partStart = lineNo;
      }
      if (!acc.length) partStart = lineNo;
      acc.push(rawLine);
      accLen = acc.length === 1 ? rawLine.length : accLen + 1 + rawLine.length;
    }
    if (acc.length) flush(block.endLine);
  }

  return chunks;
}

/** Extracts normalized, meaningful lines within one chunk for per-line embedding. */
export function chunkEmbedLines(content: string): ChunkEmbedLine[] {
  const seen = new Set<string>();
  const out: ChunkEmbedLine[] = [];
  for (const raw of content.replace(/\r\n?/g, '\n').split('\n')) {
    const trimmed = raw.trim();
    if (!trimmed || FENCE_RE.test(trimmed) || HR_RE.test(trimmed) || TABLE_SEP_RE.test(trimmed)) continue;
    const cleaned = trimmed
      .replace(/^\s{0,3}#{1,6}\s+/, '')
      .replace(/^\s*(?:>\s*)+/, '')
      .replace(/^\s*(?:[-*+]|\d+[.)])\s+/, '')
      .replace(/\s+/g, ' ')
      .trim()
      .slice(0, EMBED_LINE_MAX_CHARS);
    if (!cleaned || !/[\p{L}\p{N}]/u.test(cleaned)) continue;
    const lineHash = hash(cleaned);
    if (seen.has(lineHash)) continue;
    seen.add(lineHash);
    out.push({ lineIndex: out.length, text: cleaned, lineHash });
  }
  return out;
}

export function formatChunkLocation(headingPath: string, startLine: number, endLine: number): string {
  const lines = startLine === endLine ? `L${startLine}` : `L${startLine}-L${endLine}`;
  return headingPath ? `${headingPath} · ${lines}` : lines;
}

// ---- Section / chunk slicing for memory.open ----------------------------------------------------------------

interface LineChunkRange {
  chunk: number;
  startLine: number;
  endLine: number;
}

function lineChunkRanges(lines: string[], chunkChars = DEFAULT_OPEN_CHUNK_CHARS): LineChunkRange[] {
  if (!lines.length) return [];
  const ranges: LineChunkRange[] = [];
  let start = 0;
  let chars = 0;
  for (let i = 0; i < lines.length; i++) {
    const add = lines[i]!.length + (i > start ? 1 : 0);
    if (i > start && chars + add > chunkChars) {
      ranges.push({ chunk: ranges.length + 1, startLine: start + 1, endLine: i });
      start = i;
      chars = lines[i]!.length;
    } else {
      chars += add;
    }
  }
  ranges.push({ chunk: ranges.length + 1, startLine: start + 1, endLine: lines.length });
  return ranges;
}

/** Builds a heading-based section outline and chunk count for a document. */
export function outlineDocument(rawContent: string, chunkChars = DEFAULT_OPEN_CHUNK_CHARS): DocumentOutline {
  const normalized = rawContent.replace(/\r\n?/g, '\n');
  const lines = normalized ? normalized.split('\n') : [];
  const ranges = lineChunkRanges(lines, chunkChars);
  const headings: Array<{ lineIndex: number; level: number; title: string; headingPath: string }> = [];
  const stack: Array<{ level: number; text: string }> = [];
  let openFence = '';

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]!;
    const fm = FENCE_RE.exec(line);
    if (fm) {
      const mark = fm[1]!;
      if (!openFence) openFence = mark;
      else if (mark[0] === openFence[0] && mark.length >= openFence.length) openFence = '';
      continue;
    }
    if (openFence) continue;
    const hm = HEADING_RE.exec(line);
    if (!hm) continue;
    const level = hm[1]!.length;
    const title = hm[2]!.trim();
    while (stack.length && stack.at(-1)!.level >= level) stack.pop();
    stack.push({ level, text: title });
    headings.push({ lineIndex: i, level, title, headingPath: stack.map((h) => h.text).join(' > ') });
  }

  const sections: DocumentSectionInfo[] = [];
  if (headings.length) {
    if (headings[0]!.lineIndex > 0) {
      const lead = lines.slice(0, headings[0]!.lineIndex).join('\n');
      if (lead.trim()) {
        sections.push({
          index: 1,
          title: '开头',
          headingPath: '开头',
          startLine: 1,
          endLine: headings[0]!.lineIndex,
          chars: lead.length,
        });
      }
    }
    for (let h = 0; h < headings.length; h++) {
      const cur = headings[h]!;
      const nextLineIndex = h + 1 < headings.length ? headings[h + 1]!.lineIndex : lines.length;
      const body = lines.slice(cur.lineIndex, nextLineIndex).join('\n');
      sections.push({
        index: sections.length + 1,
        title: cur.title,
        headingPath: cur.headingPath,
        startLine: cur.lineIndex + 1,
        endLine: nextLineIndex,
        chars: body.length,
      });
    }
  }

  return {
    totalChars: normalized.length,
    totalLines: lines.length,
    totalChunks: ranges.length,
    sections,
  };
}

/** Slices a document by TOC, section (1-based index or title/path), chunk (1-based), or 1-based line range. */
export function sliceDocument(rawContent: string, options: DocumentOpenOptions = {}, chunkChars = DEFAULT_OPEN_CHUNK_CHARS): DocumentSliceResult {
  const normalized = rawContent.replace(/\r\n?/g, '\n');
  const lines = normalized ? normalized.split('\n') : [];
  const outline = outlineDocument(normalized, chunkChars);
  const ranges = lineChunkRanges(lines, chunkChars);

  if (options.toc) {
    return {
      mode: 'toc',
      totalChars: outline.totalChars,
      totalLines: outline.totalLines,
      totalChunks: outline.totalChunks,
      sections: outline.sections,
    };
  }

  if (options.section !== undefined && options.section !== '') {
    if (!outline.sections.length) {
      throw new Error(`该文档没有章节标题（共 ${outline.totalLines} 行、${outline.totalChunks} 块），请改用 chunk（1-${Math.max(1, outline.totalChunks)}）或 startLine/endLine 拉取`);
    }
    let matched: DocumentSectionInfo | undefined;
    if (typeof options.section === 'number' || /^\d+$/.test(String(options.section).trim())) {
      const idx = Number(options.section);
      matched = outline.sections.find((s) => s.index === idx);
    } else {
      const needle = String(options.section).trim().toLowerCase();
      matched =
        outline.sections.find((s) => s.title.toLowerCase() === needle || s.headingPath.toLowerCase() === needle) ??
        outline.sections.find((s) => s.title.toLowerCase().includes(needle) || s.headingPath.toLowerCase().includes(needle));
    }
    if (!matched) {
      const available = outline.sections.slice(0, 12).map((s) => `${s.index}.${s.title}`).join('、');
      throw new Error(`未找到章节「${options.section}」（可用章节：${available}${outline.sections.length > 12 ? ` 等共 ${outline.sections.length} 节` : ''}）`);
    }
    return {
      mode: 'section',
      content: lines.slice(matched.startLine - 1, matched.endLine).join('\n'),
      totalChars: outline.totalChars,
      totalLines: outline.totalLines,
      totalChunks: outline.totalChunks,
      section: matched,
      startLine: matched.startLine,
      endLine: matched.endLine,
    };
  }

  if (options.chunk !== undefined) {
    const idx = Math.trunc(options.chunk);
    if (!Number.isSafeInteger(idx) || idx < 1 || idx > Math.max(1, ranges.length)) {
      throw new Error(`chunk 超出范围（有效范围：1-${Math.max(1, ranges.length)}）`);
    }
    const range = ranges[idx - 1];
    return {
      mode: 'chunk',
      content: range ? lines.slice(range.startLine - 1, range.endLine).join('\n') : '',
      totalChars: outline.totalChars,
      totalLines: outline.totalLines,
      totalChunks: outline.totalChunks,
      chunk: idx,
      startLine: range?.startLine ?? 1,
      endLine: range?.endLine ?? 0,
    };
  }

  if (options.startLine !== undefined || options.endLine !== undefined) {
    const total = lines.length;
    const start = Math.max(1, Math.trunc(options.startLine ?? 1));
    const end = Math.min(total, Math.trunc(options.endLine ?? total));
    if (total > 0 && (start > total || end < start)) {
      throw new Error(`行号范围无效（文档共 ${total} 行）`);
    }
    return {
      mode: 'lines',
      content: total ? lines.slice(start - 1, end).join('\n') : '',
      totalChars: outline.totalChars,
      totalLines: outline.totalLines,
      totalChunks: outline.totalChunks,
      startLine: total ? start : 1,
      endLine: total ? end : 0,
    };
  }

  return {
    mode: 'full',
    content: rawContent,
    totalChars: outline.totalChars,
    totalLines: outline.totalLines,
    totalChunks: outline.totalChunks,
    ...(outline.sections.length ? { sections: outline.sections } : {}),
  };
}

// ---- Per-document chunk line vector cache -------------------------------------------------------------------

interface DocVectorMatrix {
  chunkIndices: Int32Array;
  data: Float32Array;
  dims: number;
  bytes: number;
}

export class ChunkVectorCache {
  private readonly entries = new Map<string, DocVectorMatrix>();
  private totalBytes = 0;
  limit: number;

  constructor(limit = CHUNK_VECTOR_CACHE_BYTES) {
    this.limit = limit;
  }

  get bytes(): number {
    return this.totalBytes;
  }

  private key(documentId: string, model: string, dims: number): string {
    return `${documentId}\u0000${model}\u0000${dims}`;
  }

  invalidate(documentId?: string): void {
    if (!documentId) {
      this.entries.clear();
      this.totalBytes = 0;
      return;
    }
    const prefix = `${documentId}\u0000`;
    for (const [k, v] of this.entries) {
      if (k.startsWith(prefix)) {
        this.totalBytes -= v.bytes;
        this.entries.delete(k);
      }
    }
  }

  private get(store: CoreStore, documentId: string, model: string, dims: number): DocVectorMatrix {
    const k = this.key(documentId, model, dims);
    const hit = this.entries.get(k);
    if (hit) {
      this.entries.delete(k);
      this.entries.set(k, hit);
      return hit;
    }
    const rows = store.all(
      'SELECT chunk_index, vector FROM document_chunk_vectors WHERE document_id=? AND model=? AND dims=?',
      documentId,
      model,
      dims,
    );
    const valid: Array<{ chunkIndex: number; vec: Float32Array }> = [];
    for (const row of rows) {
      const vec = unpackVector(row.vector, dims);
      if (!vec) continue;
      valid.push({ chunkIndex: Number(row.chunk_index), vec });
    }
    const chunkIndices = new Int32Array(valid.length);
    const data = new Float32Array(valid.length * dims);
    for (let i = 0; i < valid.length; i++) {
      chunkIndices[i] = valid[i]!.chunkIndex;
      data.set(valid[i]!.vec, i * dims);
    }
    const bytes = data.byteLength + chunkIndices.byteLength + valid.length * CHUNK_ROW_OVERHEAD;
    const matrix: DocVectorMatrix = { chunkIndices, data, dims, bytes };
    if (bytes <= this.limit) {
      this.entries.set(k, matrix);
      this.totalBytes += bytes;
      while (this.totalBytes > this.limit && this.entries.size > 1) {
        const oldestKey = this.entries.keys().next().value!;
        const oldest = this.entries.get(oldestKey)!;
        this.totalBytes -= oldest.bytes;
        this.entries.delete(oldestKey);
      }
    }
    return matrix;
  }

  /**
   * Scores every stored line vector across `documentIds` and reduces per (documentId, chunkIndex) by max dot product.
   */
  scanDocuments(
    store: CoreStore,
    documentIds: readonly string[],
    model: string,
    query: Float32Array,
  ): Array<{ documentId: string; chunkIndex: number; similarity: number }> {
    const dims = query.length;
    const out: Array<{ documentId: string; chunkIndex: number; similarity: number }> = [];
    for (const documentId of documentIds) {
      const matrix = this.get(store, documentId, model, dims);
      if (!matrix.chunkIndices.length) continue;
      const bestByChunk = new Map<number, number>();
      const { chunkIndices, data } = matrix;
      for (let row = 0, offset = 0; row < chunkIndices.length; row++, offset += dims) {
        let dot = 0;
        for (let d = 0; d < dims; d++) dot += data[offset + d]! * query[d]!;
        const chunkIdx = chunkIndices[row]!;
        const prev = bestByChunk.get(chunkIdx);
        if (prev === undefined || dot > prev) bestByChunk.set(chunkIdx, dot);
      }
      for (const [chunkIndex, similarity] of bestByChunk) {
        out.push({ documentId, chunkIndex, similarity });
      }
    }
    out.sort((a, b) => b.similarity - a.similarity);
    return out;
  }
}

const chunkCaches = new WeakMap<CoreStore, ChunkVectorCache>();
export function chunkVectorCache(store: CoreStore): ChunkVectorCache {
  let cache = chunkCaches.get(store);
  if (!cache) chunkCaches.set(store, cache = new ChunkVectorCache());
  return cache;
}

// ---- Storage sync, backfill & incremental line vectorization -----------------------------------------------

function hasDocumentChunksTable(store: CoreStore): boolean {
  return Boolean(store.get("SELECT 1 AS ok FROM sqlite_master WHERE type='table' AND name='document_chunks'"));
}

/**
 * Syncs `document_chunks`, `document_chunk_search`, and incrementally preserves unchanged line vectors
 * by `(model, dims, line_hash)` inside the caller's transaction (or runs directly when called standalone).
 */
export function syncDocumentChunksTx(store: CoreStore, documentId: string, content: string, ts = now()): boolean {
  if (!hasDocumentChunksTable(store)) return false;
  const chunks = chunkDocument(content);
  const existing = store.all(
    'SELECT chunk_index, heading_path, start_line, end_line, content_hash FROM document_chunks WHERE document_id=? ORDER BY chunk_index',
    documentId,
  );
  if (
    existing.length === chunks.length &&
    existing.every(
      (row, idx) =>
        Number(row.chunk_index) === chunks[idx]!.chunkIndex &&
        String(row.heading_path) === chunks[idx]!.headingPath &&
        Number(row.start_line) === chunks[idx]!.startLine &&
        Number(row.end_line) === chunks[idx]!.endLine &&
        String(row.content_hash) === chunks[idx]!.contentHash,
    )
  ) {
    return false;
  }

  // Snapshot existing line vectors keyed by (model, dims, line_hash) so unchanged lines are reused without re-embedding.
  const reusable = new Map<string, { model: string; dims: number; vector: Uint8Array; updatedAt: number }[]>();
  const oldVectors = store.all(
    'SELECT model, dims, vector, line_hash, updated_at FROM document_chunk_vectors WHERE document_id=?',
    documentId,
  );
  const seenReuse = new Set<string>();
  for (const row of oldVectors) {
    const rawVector: unknown = row.vector;
    if (!(rawVector instanceof Uint8Array)) continue;
    const lh = String(row.line_hash);
    const model = String(row.model);
    const dims = Number(row.dims);
    const dedupeKey = `${model}\0${dims}\0${lh}`;
    if (seenReuse.has(dedupeKey)) continue;
    seenReuse.add(dedupeKey);
    const list = reusable.get(lh) ?? [];
    list.push({ model, dims, vector: rawVector, updatedAt: Number(row.updated_at ?? ts) });
    reusable.set(lh, list);
  }

  store.run('DELETE FROM document_chunk_vectors WHERE document_id=?', documentId);
  store.run('DELETE FROM document_chunk_search WHERE document_id=?', documentId);
  store.run('DELETE FROM document_chunks WHERE document_id=?', documentId);

  for (const chunk of chunks) {
    store.run(
      'INSERT INTO document_chunks(document_id,chunk_index,heading_path,start_line,end_line,content,content_hash,updated_at) VALUES(?,?,?,?,?,?,?,?)',
      documentId,
      chunk.chunkIndex,
      chunk.headingPath,
      chunk.startLine,
      chunk.endLine,
      chunk.content,
      chunk.contentHash,
      ts,
    );
    store.run(
      'INSERT INTO document_chunk_search(document_id,chunk_index,heading_path,content) VALUES(?,?,?,?)',
      documentId,
      chunk.chunkIndex,
      chunk.headingPath,
      chunk.content,
    );
    if (reusable.size) {
      for (const line of chunkEmbedLines(chunk.content)) {
        const matches = reusable.get(line.lineHash);
        if (!matches) continue;
        for (const saved of matches) {
          store.run(
            'INSERT OR IGNORE INTO document_chunk_vectors(document_id,chunk_index,line_index,model,dims,vector,line_hash,updated_at) VALUES(?,?,?,?,?,?,?,?)',
            documentId,
            chunk.chunkIndex,
            line.lineIndex,
            saved.model,
            saved.dims,
            saved.vector,
            line.lineHash,
            saved.updatedAt,
          );
        }
      }
    }
  }

  chunkVectorCache(store).invalidate(documentId);
  return true;
}

/** Explicitly removes all chunk rows, FTS entries, and line vectors for a deleted/forgotten document. */
export function dropDocumentChunksTx(store: CoreStore, documentId: string): void {
  if (!hasDocumentChunksTable(store)) return;
  store.run('DELETE FROM document_chunk_vectors WHERE document_id=?', documentId);
  store.run('DELETE FROM document_chunk_search WHERE document_id=?', documentId);
  store.run('DELETE FROM document_chunks WHERE document_id=?', documentId);
  chunkVectorCache(store).invalidate(documentId);
}

/** Ensures existing legacy documents have up-to-date chunks & FTS5 entries (fast local CPU backfill). */
export function ensureDocumentsChunked(store: CoreStore, docs: ReadonlyArray<{ id: string; content: string }>): number {
  if (!docs.length || !hasDocumentChunksTable(store)) return 0;
  const ids = docs.map((d) => d.id);
  const existingCounts = new Map<string, number>();
  for (const row of store.all(
    'SELECT document_id, COUNT(*) AS n FROM document_chunks WHERE document_id IN (SELECT value FROM json_each(?)) GROUP BY document_id',
    JSON.stringify(ids),
  )) {
    existingCounts.set(String(row.document_id), Number(row.n));
  }
  const missing = docs.filter((d) => d.content.trim() && !existingCounts.has(d.id));
  if (!missing.length) return 0;
  let updated = 0;
  store.transaction(() => {
    const ts = now();
    for (const doc of missing) {
      if (syncDocumentChunksTx(store, doc.id, doc.content, ts)) updated++;
    }
  });
  return updated;
}

/** Lists chunk lines across active visible documents that still need an embedding under `(model, dimensions)`. */
export function pendingChunkLineEmbeddings(
  store: CoreStore,
  model: string,
  dimensions: number | undefined,
  limit: number,
  onlyDocumentId?: string,
): PendingChunkLineEmbedding[] {
  if (!hasDocumentChunksTable(store) || limit <= 0) return [];
  const docRows = onlyDocumentId
    ? store.all(
        `SELECT d.id, d.version, c.content FROM memory_documents d
         JOIN memory_content c ON c.document_id=d.id
         WHERE d.id=? AND d.workspace_id=? AND d.owner_user_id=? AND d.status='active' AND ${documentVisibleSql('d')}`,
        onlyDocumentId,
        store.workspace,
        store.owner,
      )
    : store.all(
        `SELECT d.id, d.version, c.content FROM memory_documents d
         JOIN memory_content c ON c.document_id=d.id
         WHERE d.workspace_id=? AND d.owner_user_id=? AND d.status='active'
           AND d.id NOT LIKE 'nexagent-%'
           AND COALESCE(json_extract(d.source_json,'$.generatedBy'),'')!='nexagent-decisions'
           AND COALESCE(json_extract(d.source_json,'$.origin'),'')!='nexagent-decisions'
           AND ${documentVisibleSql('d')}
         ORDER BY d.updated_at DESC, d.id`,
        store.workspace,
        store.owner,
      );

  if (!docRows.length) return [];
  ensureDocumentsChunked(
    store,
    docRows.map((r) => ({ id: String(r.id), content: String(r.content ?? '') })),
  );

  const pending: PendingChunkLineEmbedding[] = [];
  for (const doc of docRows) {
    const docId = String(doc.id);
    const docVersion = Number(doc.version ?? 1);
    const chunks = store.all(
      'SELECT chunk_index, content FROM document_chunks WHERE document_id=? ORDER BY chunk_index',
      docId,
    );
    if (!chunks.length) continue;
    const saved = new Map<string, string>();
    for (const v of store.all(
      'SELECT chunk_index, line_index, dims, line_hash FROM document_chunk_vectors WHERE document_id=? AND model=?',
      docId,
      model,
    )) {
      if (dimensions && Number(v.dims) !== dimensions) continue;
      saved.set(`${Number(v.chunk_index)}:${Number(v.line_index)}`, String(v.line_hash));
    }
    for (const ch of chunks) {
      const chunkIndex = Number(ch.chunk_index);
      const lines = chunkEmbedLines(String(ch.content ?? ''));
      for (const line of lines) {
        if (looksSecret(line.text)) continue;
        if (saved.get(`${chunkIndex}:${line.lineIndex}`) === line.lineHash) continue;
        pending.push({
          documentId: docId,
          documentVersion: docVersion,
          chunkIndex,
          lineIndex: line.lineIndex,
          input: line.text,
          lineHash: line.lineHash,
        });
        if (pending.length >= limit) return pending;
      }
    }
  }
  return pending;
}

/**
 * Embeds pending chunk lines in batches of up to 32, verifying live document version and embedding config
 * before writing so stale or deleted documents never persist vectors.
 */
export async function embedPendingChunkLines(
  retrieval: Retrieval,
  settings: EmbeddingSettings & { source?: 'custom' | 'default' },
  items: PendingChunkLineEmbedding[],
  options: { botId?: string; signal?: AbortSignal; expectedFingerprint?: string; shouldContinue?: () => boolean } = {},
): Promise<number> {
  if (!items.length || !hasDocumentChunksTable(retrieval.store)) return 0;
  const { store, config } = retrieval;
  const fingerprint = options.expectedFingerprint ?? config.embeddingFingerprint();
  const fetcher = settings.source === 'custom' && config.restrictPrivateNetwork ? createPublicFetch({ allowHttp: false }) : fetch;
  const isLive = (item: PendingChunkLineEmbedding) =>
    Boolean(
      store.get(
        `SELECT 1 FROM memory_documents d WHERE d.id=? AND d.version=? AND d.status='active' AND ${documentVisibleSql('d')}`,
        item.documentId,
        item.documentVersion,
      ),
    );
  const stillValid = () =>
    !options.signal?.aborted &&
    options.shouldContinue?.() !== false &&
    config.embeddingFingerprint() === fingerprint;

  let stored = 0;
  for (const request of embedRequests(items)) {
    if (!stillValid()) break;
    const liveBatch = request.filter(isLive);
    if (!liveBatch.length) continue;
    const run = () => embedTexts(settings, liveBatch.map((item) => item.input), options.signal, fetcher);
    const { vectors } = options.botId
      ? await retrieval.recorded(
          { botId: options.botId, purpose: 'embed', model: settings.model, reserved: tokens(liveBatch.map((i) => i.input)) },
          run,
        )
      : await run();
    const touchedDocs = new Set<string>();
    store.transaction(() => {
      if (!stillValid()) return;
      const ts = now();
      liveBatch.forEach((item, index) => {
        const vec = vectors[index];
        if (!vec || !isLive(item)) return;
        if (settings.dimensions && vec.length !== settings.dimensions) return;
        store.run(
          `INSERT INTO document_chunk_vectors(document_id,chunk_index,line_index,model,dims,vector,line_hash,updated_at)
           VALUES(?,?,?,?,?,?,?,?)
           ON CONFLICT(document_id,chunk_index,line_index,model)
           DO UPDATE SET dims=excluded.dims,vector=excluded.vector,line_hash=excluded.line_hash,updated_at=excluded.updated_at`,
          item.documentId,
          item.chunkIndex,
          item.lineIndex,
          settings.model,
          vec.length,
          packVector(vec),
          item.lineHash,
          ts,
        );
        touchedDocs.add(item.documentId);
        stored++;
      });
    });
    const cache = chunkVectorCache(store);
    for (const docId of touchedDocs) cache.invalidate(docId);
  }
  return stored;
}

/** Incrementally embeds only the changed/missing chunk lines of one document (used after Wiki/KB writes). */
export async function embedSingleDocumentChunks(
  store: CoreStore,
  retrievalConfig: RetrievalConfig,
  docId: string,
  expectedVersion: number,
  signal?: AbortSignal,
  limit = 1024,
): Promise<number> {
  if (!hasDocumentChunksTable(store)) return 0;
  const cfg = retrievalConfig.embedding();
  if (!cfg) return 0;
  const startFingerprint = retrievalConfig.embeddingFingerprint(cfg);
  const pending = pendingChunkLineEmbeddings(store, cfg.model, cfg.dimensions, limit, docId).filter(
    (item) => item.documentVersion === expectedVersion,
  );
  if (!pending.length) return 0;
  const fetcher = cfg.source === 'custom' && retrievalConfig.restrictPrivateNetwork ? createPublicFetch({ allowHttp: false }) : fetch;
  const isLive = () =>
    Boolean(
      store.get(
        `SELECT 1 FROM memory_documents d WHERE d.id=? AND d.version=? AND d.status='active' AND ${documentVisibleSql('d')}`,
        docId,
        expectedVersion,
      ),
    );
  let stored = 0;
  for (const request of embedRequests(pending)) {
    if (signal?.aborted || retrievalConfig.embeddingFingerprint() !== startFingerprint || !isLive()) break;
    const { vectors } = await embedTexts(cfg, request.map((item) => item.input), signal, fetcher);
    store.transaction(() => {
      if (signal?.aborted || retrievalConfig.embeddingFingerprint() !== startFingerprint || !isLive()) return;
      const ts = now();
      request.forEach((item, index) => {
        const vec = vectors[index];
        if (!vec || (cfg.dimensions && vec.length !== cfg.dimensions)) return;
        store.run(
          `INSERT INTO document_chunk_vectors(document_id,chunk_index,line_index,model,dims,vector,line_hash,updated_at)
           VALUES(?,?,?,?,?,?,?,?)
           ON CONFLICT(document_id,chunk_index,line_index,model)
           DO UPDATE SET dims=excluded.dims,vector=excluded.vector,line_hash=excluded.line_hash,updated_at=excluded.updated_at`,
          item.documentId,
          item.chunkIndex,
          item.lineIndex,
          cfg.model,
          vec.length,
          packVector(vec),
          item.lineHash,
          ts,
        );
        stored++;
      });
    });
    chunkVectorCache(store).invalidate(docId);
  }
  return stored;
}

// ---- Hybrid chunk search strictly scoped to caller-verified visible documents ------------------------------

function bigramTerms(value: string): string[] {
  const words: string[] = [];
  for (const [s] of value.toLowerCase().matchAll(/[㐀-鿿]+|(?:(?![㐀-鿿])[\p{L}\p{N}_])+/gu)) {
    if (/^[㐀-鿿]/.test(s) && s.length > 1) {
      for (let i = 1; i < s.length; i++) words.push(s.slice(i - 1, i + 1));
    } else {
      words.push(s);
    }
  }
  return words;
}

function lexicalChunkHits(
  store: CoreStore,
  visibleDocIds: readonly string[],
  query: string,
  limit = CHUNK_SCAN_LIMIT,
): Array<{ documentId: string; chunkIndex: number; score: number }> {
  if (!visibleDocIds.length || !query.trim() || !hasDocumentChunksTable(store)) return [];
  const idsJson = JSON.stringify(visibleDocIds);
  const terms = queryTerms(query);
  const queryBigrams = [...new Set(bigramTerms(query))];
  const rows: Row[] = [];

  if (terms.long.length) {
    rows.push(
      ...store.all(
        `SELECT s.document_id, s.chunk_index, s.heading_path, s.content, bm25(document_chunk_search, 0.0, 0.0, 2.0, 1.0) AS rank_score
         FROM document_chunk_search s
         WHERE document_chunk_search MATCH ? AND s.document_id IN (SELECT value FROM json_each(?))
         ORDER BY rank_score LIMIT ?`,
        matchExpression(terms.long),
        idsJson,
        limit,
      ),
    );
  }
  if (!rows.length && terms.short.length) {
    const likes = terms.short.map((t) => `%${t.replace(/[\\%_]/g, '\\$&')}%`);
    const clause = likes.map(() => "(s.heading_path LIKE ? ESCAPE '\\' OR s.content LIKE ? ESCAPE '\\')").join(' OR ');
    rows.push(
      ...store.all(
        `SELECT s.document_id, s.chunk_index, s.heading_path, s.content, 0 AS rank_score
         FROM document_chunk_search s
         WHERE (${clause}) AND s.document_id IN (SELECT value FROM json_each(?))
         LIMIT ?`,
        ...likes.flatMap((l) => [l, l]),
        idsJson,
        limit,
      ),
    );
  }
  if (!rows.length && queryBigrams.length) {
    // Fallback for CJK queries whose 3-grams don't align with short 2-char keywords in chunks.
    const topBigrams = queryBigrams.slice(0, 12);
    const likes = topBigrams.map((t) => `%${t.replace(/[\\%_]/g, '\\$&')}%`);
    const clause = likes.map(() => "(c.heading_path LIKE ? ESCAPE '\\' OR c.content LIKE ? ESCAPE '\\')").join(' OR ');
    rows.push(
      ...store.all(
        `SELECT c.document_id, c.chunk_index, c.heading_path, c.content, 0 AS rank_score
         FROM document_chunks c
         WHERE (${clause}) AND c.document_id IN (SELECT value FROM json_each(?))
         LIMIT ?`,
        ...likes.flatMap((l) => [l, l]),
        idsJson,
        limit,
      ),
    );
  }

  const scored = rows
    .map((row) => {
      const haystack = `${String(row.heading_path ?? '')}\n${String(row.content ?? '')}`.toLowerCase();
      const bm25 = -Number(row.rank_score ?? 0);
      let overlap = 0;
      for (const bg of queryBigrams) if (haystack.includes(bg)) overlap++;
      const coverage = queryBigrams.length ? overlap / queryBigrams.length : 0;
      return {
        documentId: String(row.document_id),
        chunkIndex: Number(row.chunk_index),
        bm25,
        overlap,
        coverage,
        score: (bm25 > 0 ? bm25 : 0) + coverage * 10 + overlap * 0.5,
      };
    })
    .filter((item) => {
      // Avoid single incidental 2-char bigram collisions (e.g. "安全"/"明天"/"有人") on long natural-language queries.
      if (queryBigrams.length >= 4 && item.bm25 <= 0) {
        return item.overlap >= 2 && item.coverage >= 0.25;
      }
      return item.bm25 > 0 || item.overlap >= 1;
    })
    .map(({ documentId, chunkIndex, score }) => ({ documentId, chunkIndex, score }));
  scored.sort((a, b) => b.score - a.score);
  return scored.slice(0, limit);
}

/**
 * Searches chunks across `visibleDocs` (already permission-filtered via `memory-scope.ts`) using FTS5 lexical
 * matching plus per-line vector max-similarity. Returns top matching chunks with exact locations.
 */
export function searchDocumentChunks(
  store: CoreStore,
  visibleDocs: ReadonlyArray<{ id: string; content: string }>,
  query: string,
  options: {
    queryVector?: Float32Array;
    model?: string;
    limit?: number;
    minVectorSimilarity?: number;
    maxPerDoc?: number;
  } = {},
): ChunkSearchHit[] {
  const cleanQuery = query.trim();
  if (!cleanQuery || !visibleDocs.length || !hasDocumentChunksTable(store)) return [];

  ensureDocumentsChunked(store, visibleDocs);
  const visibleIds = visibleDocs.map((d) => d.id);
  const minSim = options.minVectorSimilarity ?? CHUNK_VECTOR_MIN_SIMILARITY;
  const limit = Math.max(1, options.limit ?? 50);
  const maxPerDoc = Math.max(1, options.maxPerDoc ?? CHUNK_MAX_PER_DOC);

  const lexical = lexicalChunkHits(store, visibleIds, cleanQuery, CHUNK_SCAN_LIMIT);
  const vectorHits =
    options.queryVector && options.model
      ? chunkVectorCache(store)
          .scanDocuments(store, visibleIds, options.model, options.queryVector)
          .slice(0, CHUNK_SCAN_LIMIT)
      : [];

  const fused = new Map<
    string,
    {
      documentId: string;
      chunkIndex: number;
      rrf: number;
      bm25Score?: number;
      vectorSimilarity?: number;
      stages: string[];
    }
  >();

  lexical.forEach((hit, idx) => {
    const key = `${hit.documentId}:${hit.chunkIndex}`;
    const entry = fused.get(key) ?? { documentId: hit.documentId, chunkIndex: hit.chunkIndex, rrf: 0, stages: [] };
    entry.rrf += 1 / (CHUNK_RRF_K + idx + 1);
    entry.bm25Score = hit.score;
    entry.stages.push('chunk_bm25');
    fused.set(key, entry);
  });

  vectorHits.forEach((hit, idx) => {
    const key = `${hit.documentId}:${hit.chunkIndex}`;
    const entry = fused.get(key) ?? { documentId: hit.documentId, chunkIndex: hit.chunkIndex, rrf: 0, stages: [] };
    entry.rrf += 1 / (CHUNK_RRF_K + idx + 1);
    entry.vectorSimilarity = hit.similarity;
    entry.stages.push('chunk_vector');
    fused.set(key, entry);
  });

  // Drop vector-only candidates below similarity floor so unrelated queries do not force irrelevant chunks.
  const qualified = [...fused.values()]
    .filter((entry) => entry.bm25Score !== undefined || (entry.vectorSimilarity ?? -Infinity) >= minSim)
    .sort((a, b) => {
      if (b.rrf !== a.rrf) return b.rrf - a.rrf;
      return (b.vectorSimilarity ?? -Infinity) - (a.vectorSimilarity ?? -Infinity);
    });

  if (!qualified.length) return [];

  const perDocCount = new Map<string, number>();
  const picked: typeof qualified = [];
  for (const entry of qualified) {
    const count = perDocCount.get(entry.documentId) ?? 0;
    if (count >= maxPerDoc) continue;
    perDocCount.set(entry.documentId, count + 1);
    picked.push(entry);
    if (picked.length >= limit) break;
  }

  const docIdsNeeded = [...new Set(picked.map((p) => p.documentId))];
  const chunkRows = store.all(
    `SELECT document_id, chunk_index, heading_path, start_line, end_line, content
     FROM document_chunks
     WHERE document_id IN (SELECT value FROM json_each(?))`,
    JSON.stringify(docIdsNeeded),
  );
  const byKey = new Map(chunkRows.map((r) => [`${String(r.document_id)}:${Number(r.chunk_index)}`, r]));

  const hits: ChunkSearchHit[] = [];
  for (const entry of picked) {
    const row = byKey.get(`${entry.documentId}:${entry.chunkIndex}`);
    if (!row) continue;
    const headingPath = String(row.heading_path ?? '');
    const startLine = Number(row.start_line);
    const endLine = Number(row.end_line);
    hits.push({
      documentId: entry.documentId,
      chunkIndex: entry.chunkIndex,
      headingPath,
      startLine,
      endLine,
      content: String(row.content ?? ''),
      location: formatChunkLocation(headingPath, startLine, endLine),
      score: entry.rrf,
      ...(entry.vectorSimilarity !== undefined ? { vectorSimilarity: entry.vectorSimilarity } : {}),
      ...(entry.bm25Score !== undefined ? { bm25Score: entry.bm25Score } : {}),
      stages: entry.stages,
    });
  }
  return hits;
}
