import type { DatabaseSync } from "node:sqlite";
import type { DocumentAccessLevel } from "../../shared/memory-library.ts";
import { looksSecret } from "../../shared/secrets.ts";
import { restrictedWords } from "./memory-scope.ts";

export type { DocumentAccessLevel };

export const DOCUMENT_ACCESS_LEVELS = ["L1", "L2", "L3"] as const;

export const DOCUMENT_ACCESS_META: Record<DocumentAccessLevel, { label: string; description: string; rank: number }> = {
  L1: { label: "L1 公开", description: "对所有人开放", rank: 2 },
  L2: { label: "L2 内部", description: "对内部与群聊开放", rank: 1 },
  L3: { label: "L3 仅自己", description: "仅对自己开放", rank: 0 },
};

/** Personal profile / private life titles that default to L3 even without triggering restricted keyword regexes. */
const PERSONAL_TITLE_RE = /(?:关于我|个人档案|个人资料|个人偏好|个人隐私|个人日记|私人笔记|家庭成员|家庭关系|亲属|体检|病历|健康档案|财务|资产|收入|银行|账单|账号|密码|证件|身份证|护照)/;

export function parseDocumentAccessLevel(raw: unknown): DocumentAccessLevel | undefined {
  if (typeof raw !== "string") return undefined;
  const upper = raw.trim().toUpperCase();
  if (upper === "L1" || upper === "L2" || upper === "L3") return upper;
  return undefined;
}

/** Whether a document at `level` is accessible in group chats (L1 public & L2 internal are open to groups; L3 is owner-only). */
export function canGroupAccessLevel(level: unknown): boolean {
  return level === "L1" || level === "L2";
}

/** Whether changing from `from` to `to` broadens visibility (requires explicit owner confirmation). */
export function isAccessBroadening(from: DocumentAccessLevel, to: DocumentAccessLevel): boolean {
  return DOCUMENT_ACCESS_META[to].rank > DOCUMENT_ACCESS_META[from].rank;
}

export interface DocumentAccessClassificationInput {
  id?: string | null;
  title?: string | null;
  content?: string | null;
  bookCover?: string | null;
  isMatter?: boolean;
  isDecisionDoc?: boolean;
  sourceJson?: string | null;
}

function isDecisionSource(id?: string | null, sourceJson?: string | null): boolean {
  if (typeof id === "string" && id.startsWith("nexagent-")) return true;
  if (!sourceJson) return false;
  try {
    const parsed = JSON.parse(sourceJson) as Record<string, unknown>;
    return parsed?.generatedBy === "nexagent-decisions" || parsed?.origin === "nexagent-decisions";
  } catch {
    return false;
  }
}

/**
 * Classifies a document's default access tier:
 * - L3 (owner-only): sensitive words, secret-like text, personal profile/book (`cover='me'` or personal title),
 *   or project matter/decision pages (`matter_pages` / `nexagent-decisions`).
 * - L1 (open): all other general documents.
 */
export function defaultAccessLevelForDocument(input: DocumentAccessClassificationInput): DocumentAccessLevel {
  const title = String(input.title ?? "");
  const content = String(input.content ?? "");
  if (input.isMatter || input.isDecisionDoc || isDecisionSource(input.id, input.sourceJson)) return "L3";
  if (input.bookCover === "me") return "L3";
  if (PERSONAL_TITLE_RE.test(title)) return "L3";
  if (restrictedWords(`${title}\n${content}`).length > 0) return "L3";
  if (looksSecret(title) || looksSecret(content)) return "L3";
  return "L1";
}

export const documentAccessMigrationSql = `
ALTER TABLE memory_documents ADD COLUMN access_level TEXT NOT NULL DEFAULT 'L3' CHECK (access_level IN ('L1', 'L2', 'L3'));
CREATE INDEX IF NOT EXISTS memory_documents_access ON memory_documents(workspace_id, owner_user_id, status, access_level);
DROP TRIGGER IF EXISTS memory_document_shares_removed;
DROP TABLE IF EXISTS memory_document_shares;
`;

/**
 * Migration 138: adds `memory_documents.access_level` (`L1`/`L2`/`L3`), backfills all existing documents
 * (personal/sensitive/project matter & decision docs -> L3, everything else -> L1), and drops the retired
 * per-group `memory_document_shares` table.
 */
export function applyDocumentAccessMigration(db: DatabaseSync): void {
  const cols = new Set(
    (db.prepare("PRAGMA table_info(memory_documents)").all() as Array<{ name: string }>).map((c) => c.name),
  );
  if (!cols.has("access_level")) {
    db.exec("ALTER TABLE memory_documents ADD COLUMN access_level TEXT NOT NULL DEFAULT 'L3' CHECK (access_level IN ('L1', 'L2', 'L3'));");
  }
  db.exec("CREATE INDEX IF NOT EXISTS memory_documents_access ON memory_documents(workspace_id, owner_user_id, status, access_level);");

  const hasBooks = Boolean(db.prepare("SELECT 1 AS ok FROM sqlite_master WHERE type='table' AND name='kb_books'").get());
  const hasMatters = Boolean(db.prepare("SELECT 1 AS ok FROM sqlite_master WHERE type='table' AND name='matter_pages'").get());
  const rows = db.prepare(
    `SELECT d.id, d.title, d.source_json, c.content,
            ${hasBooks ? "b.cover" : "NULL"} AS book_cover,
            ${hasMatters ? "(p.document_id IS NOT NULL)" : "0"} AS is_matter
     FROM memory_documents d
     LEFT JOIN memory_content c ON c.document_id = d.id
     ${hasBooks ? "LEFT JOIN kb_books b ON b.id = d.book_id" : ""}
     ${hasMatters ? "LEFT JOIN matter_pages p ON p.document_id = d.id" : ""}`,
  ).all() as Array<{
    id: string;
    title: string | null;
    source_json: string | null;
    content: string | null;
    book_cover: string | null;
    is_matter: number;
  }>;

  const update = db.prepare("UPDATE memory_documents SET access_level = ? WHERE id = ?");
  for (const row of rows) {
    const level = defaultAccessLevelForDocument({
      id: row.id,
      title: row.title,
      content: row.content,
      bookCover: row.book_cover,
      isMatter: Boolean(row.is_matter),
      sourceJson: row.source_json,
    });
    update.run(level, row.id);
  }

  db.exec("DROP TRIGGER IF EXISTS memory_document_shares_removed;");
  db.exec("DROP TABLE IF EXISTS memory_document_shares;");
}
