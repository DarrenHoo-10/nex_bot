export const PASTE_CARD_THRESHOLD = 200;

export interface PastedTextCard {
  id: string;
  content: string;
  preview: string;
  charCount: number;
}

/** Count Unicode code points so Chinese text and emoji match user expectations. */
export function countPasteChars(text: string): number {
  return Array.from(text).length;
}

/** Strictly more than 200 characters triggers a text card; <= 200 pastes normally. */
export function isLongTextPaste(text: string): boolean {
  return countPasteChars(text) > PASTE_CARD_THRESHOLD;
}

/** First non-empty line for the single-line card preview. */
export function pasteCardPreview(content: string): string {
  const lines = content.split(/\r?\n/);
  const firstNonEmpty = lines.find((line) => line.trim().length > 0)?.trim() ?? "";
  return firstNonEmpty || "粘贴文本";
}

export function createPastedTextCard(content: string): PastedTextCard {
  return {
    id: crypto.randomUUID(),
    content,
    preview: pasteCardPreview(content),
    charCount: countPasteChars(content),
  };
}

/** Combine composer text with pasted cards without trimming newlines or indentation inside cards. */
export function combineTextAndPasteCards(text: string, cards: readonly PastedTextCard[]): string {
  const parts: string[] = [];
  if (text.trim().length > 0) parts.push(text.trim());
  for (const card of cards) {
    if (card.content.length > 0) parts.push(card.content);
  }
  return parts.join("\n\n");
}

/** Insert a card's full original content back into the textarea at cursor (or append). */
export function insertPasteCardIntoText(
  current: string,
  content: string,
  selectionStart?: number | null,
  selectionEnd?: number | null,
): string {
  if (typeof selectionStart === "number" && typeof selectionEnd === "number") {
    return current.slice(0, selectionStart) + content + current.slice(selectionEnd);
  }
  if (!current.length) return content;
  return current.endsWith("\n") ? current + content : `${current}\n${content}`;
}
