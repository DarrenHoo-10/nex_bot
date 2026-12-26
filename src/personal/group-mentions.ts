// @ mentions typed in the group composer. The text stays plain; Core only ever receives member IDs.
export interface GroupMember {
  id: string;
  name: string;
}

const WORD = /[\p{L}\p{N}_]/u;
const LATIN = /[A-Za-z0-9_]/;

/** `a@b.com` is an address, `请@研究伙伴` is a mention: only a Latin character before the @ rules it out. */
function opens(text: string, at: number): boolean {
  return at === 0 || !/[A-Za-z0-9_.+-]/.test(text[at - 1]);
}

/** Longest member name written at `at`. A Latin name must end there; Chinese runs straight on. */
function namesAt(text: string, at: number, members: readonly GroupMember[]): GroupMember[] {
  const rest = text.slice(at + 1).toLocaleLowerCase();
  let length = 0;
  let found: GroupMember[] = [];
  for (const member of members) {
    const name = member.name.trim().toLocaleLowerCase();
    if (!name || name.length < length || !rest.startsWith(name)) continue;
    if (LATIN.test(name.at(-1)!) && LATIN.test(rest[name.length] ?? "")) continue;
    if (name.length > length) { length = name.length; found = []; }
    found.push(member);
  }
  return found;
}

/** The members a message is for, in reading order. `picked` settles namesakes chosen from the menu. */
export function mentionedMembers(text: string, members: readonly GroupMember[], picked: readonly string[] = []): string[] {
  const ids: string[] = [];
  const left = [...picked];
  for (let at = text.indexOf("@"); at >= 0; at = text.indexOf("@", at + 1)) {
    if (!opens(text, at)) continue;
    const found = namesAt(text, at, members);
    if (!found.length) continue;
    const choice = left.findIndex((id) => found.some((member) => member.id === id));
    const id = choice >= 0 ? left.splice(choice, 1)[0] : found.length === 1 ? found[0].id : undefined;
    if (id && !ids.includes(id)) ids.push(id);
  }
  return ids;
}

export interface MentionQuery {
  start: number;
  text: string;
}

/** The unfinished @ before the caret, if any. A name already complete is no longer a query. */
export function mentionQuery(text: string, caret: number, members: readonly GroupMember[]): MentionQuery | undefined {
  const before = text.slice(0, caret);
  const start = before.lastIndexOf("@");
  if (start < 0 || !opens(before, start)) return;
  const query = before.slice(start + 1);
  if (query.includes("\n") || query.length > 40) return;
  if (!query) return { start, text: "" };
  const lower = query.toLocaleLowerCase();
  if (members.some((member) => lower.startsWith(member.name.trim().toLocaleLowerCase()))
    && !members.some((member) => member.name.toLocaleLowerCase().startsWith(lower) && member.name.length > query.length)) return;
  return members.some((member) => member.name.toLocaleLowerCase().includes(lower)) ? { start, text: query } : undefined;
}

export function applyMention(text: string, caret: number, start: number, name: string): { text: string; caret: number } {
  const after = text.slice(caret);
  const inserted = `@${name}${WORD.test(after[0] ?? "") || !after ? " " : ""}`;
  return { text: text.slice(0, start) + inserted + after, caret: start + inserted.length };
}
