import type { DocumentAccessLevel, LibraryShares } from '../../shared/memory-library.ts';
import {
  DOCUMENT_ACCESS_META,
  isAccessBroadening,
  parseDocumentAccessLevel,
} from './document-access.ts';
import { IdentityError } from './identity-provider.ts';
import { memoryId } from './memory-delete.ts';
import { restrictedWords } from './memory-scope.ts';
import { invalidateTaskRecalls } from './recall-schema.ts';
import { documentVisibleSql } from './retrieval-index.ts';
import { now, text, type CoreStore, type Row } from './store.ts';

// Document access tier management (L1 public, L2 internal/group, L3 owner-only).
// Replaces legacy per-group share lists: L1 & L2 documents are accessible to group chats directly;
// L3 documents are private to the owner. Broadening a document's access tier from a Bot always requires
// explicit owner confirmation, and broadening sensitive documents requires confirmation inside NexBot.

export const ACCESS_TOOL = 'memory.access';

/** Modifying document access via a Bot: always requires owner approval when broadening and is never auto-approved/remembered. */
export function opensDocument(args: Record<string, unknown>): boolean {
  return args.action === ACCESS_TOOL;
}

function documentOf(store: CoreStore, documentId: unknown): Row {
  const raw = memoryId(text(documentId, 100));
  const row = store.get(
    `SELECT d.id, d.title, d.access_level, c.content
     FROM memory_documents d JOIN memory_content c ON c.document_id=d.id
     WHERE d.id=? AND d.workspace_id=? AND d.owner_user_id=? AND d.status='active' AND ${documentVisibleSql('d')}`,
    raw,
    store.workspace,
    store.owner,
  );
  if (!row) throw new IdentityError(404, '文档不存在或已删除');
  return row;
}

const wordsOf = (doc: Row) => restrictedWords(`${String(doc.title)}\n${String(doc.content)}`);
const quoted = (words: string[]) => words.slice(0, 3).map((word) => `「${word}」`).join('');

function levelOf(doc: Row): DocumentAccessLevel {
  return parseDocumentAccessLevel(doc.access_level) ?? 'L3';
}

/** Reads a document's current access tier and detected sensitive keywords. */
export function documentShares(store: CoreStore, documentId: unknown): LibraryShares {
  const doc = documentOf(store, documentId);
  return {
    documentId: String(doc.id),
    title: String(doc.title),
    accessLevel: levelOf(doc),
    sensitiveWords: wordsOf(doc),
  };
}

function parseTargetLevel(raw: unknown): DocumentAccessLevel {
  const parsed = parseDocumentAccessLevel(raw);
  if (!parsed) throw new IdentityError(400, '权限级别无效，请使用 L1、L2 或 L3');
  return parsed;
}

function assertLevelChangeable(doc: Row, target: DocumentAccessLevel, via: 'app' | 'chat', confirmed?: boolean) {
  const current = levelOf(doc);
  if (!isAccessBroadening(current, target)) return;
  const words = wordsOf(doc);
  if (words.length && !(via === 'app' && confirmed === true)) {
    throw new IdentityError(
      409,
      `文档提到${quoted(words)}，${via === 'app' ? '请确认后再放宽权限' : '可能涉及敏感内容，请主人在 NexBot 知识库里打开这份文档调整权限级别'}`,
    );
  }
}

/**
 * Whether a Bot `memory.access` call requires the owner's explicit confirmation card:
 * - broadening visibility (L3 -> L2/L1, L2 -> L1): yes (refuses sensitive docs over chat first);
 * - keeping or tightening visibility (e.g. L1 -> L3): no confirmation needed.
 */
export function shareNeedsConfirmation(store: CoreStore, args: Record<string, unknown>): boolean {
  if (!opensDocument(args)) return false;
  const doc = documentOf(store, args.documentId ?? args.ref);
  const target = parseTargetLevel(args.accessLevel ?? args.level);
  assertLevelChangeable(doc, target, 'chat');
  return isAccessBroadening(levelOf(doc), target);
}

/** Updates a document's access tier (`L1` / `L2` / `L3`). Changes take effect immediately. */
export function setDocumentShare(
  store: CoreStore,
  data: Record<string, unknown>,
  via: 'app' | 'chat',
): LibraryShares {
  const target = parseTargetLevel(data.accessLevel ?? data.level);
  return store.transaction(() => {
    const doc = documentOf(store, data.documentId ?? data.ref);
    const documentId = String(doc.id);
    const current = levelOf(doc);
    const words = wordsOf(doc);
    const confirmed = via === 'app' && data.confirmed === true;
    assertLevelChangeable(doc, target, via, confirmed);
    if (current !== target) {
      store.run('UPDATE memory_documents SET access_level=?, updated_at=? WHERE id=?', target, now(), documentId);
      if (target === 'L3') invalidateTaskRecalls(store, [`memory:${documentId}`]);
      store.audit('memory.access', 'memory', documentId, {
        from: current,
        to: target,
        via,
        ...(confirmed && words.length ? { sensitiveWords: words } : {}),
      });
    }
    return {
      documentId,
      title: String(doc.title),
      accessLevel: target,
      sensitiveWords: words,
    };
  });
}

/** Human-readable approval card label for Bot `memory.access` broadening requests. */
export function shareLabel(store: CoreStore, args: Record<string, unknown>): string | undefined {
  if (!opensDocument(args)) return;
  const rawId = memoryId(String(args.documentId ?? args.ref ?? ''));
  const target = parseDocumentAccessLevel(args.accessLevel ?? args.level);
  if (!target) return;
  const title = store.get("SELECT title FROM memory_documents WHERE id=? AND status='active'", rawId)?.title;
  const meta = DOCUMENT_ACCESS_META[target];
  return `将《${String(title ?? rawId ?? '未知文档')}》权限调整为 ${meta.label}（${meta.description}）`;
}
