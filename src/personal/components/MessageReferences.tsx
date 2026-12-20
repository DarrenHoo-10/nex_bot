// 参考了 N 条资料 (docs/plans/2026-12-16-tone-ui-redesign.md §9.6): under a NexBot reply, the material its
// lookups returned, folded until asked for. Each card's chip opens where the piece lives: a memory in
// the knowledge library, an attachment in the file preview, a web page in the browser.
import { useState } from "react";
import { ChevronDown, LibraryBig } from "lucide-react";
import type { TaskReference, TaskReferences } from "../../../shared/task-references";
import { ContextCards, type ContextCardItem, type ContextTone } from "../ui/context-cards";

export interface ReferenceActions {
  /** a knowledge library item: `document:<id>` or `memory:<id>` */
  openLibrary?(itemId: string): void;
  openAttachment?(attachmentId: string, name: string): void;
}

const day = new Intl.DateTimeFormat("zh-CN", { month: "numeric", day: "numeric" });

const FILE_BADGES: [RegExp, string, ContextTone][] = [
  [/\.pdf$/i, "PDF", "red"],
  [/\.(csv|xlsx?|numbers)$/i, "表", "green"],
  [/\.(docx?|pages|rtf)$/i, "文", "blue"],
  [/\.(md|txt|log)$/i, "TXT", "gray"],
  [/\.(png|jpe?g|gif|webp|heic)$/i, "图", "violet"],
];

function badge(item: TaskReference): [string, ContextTone] {
  switch (item.kind) {
    case "document": return ["知", "ink"];
    case "memory": return ["忆", "amber"];
    case "message": return ["聊", "blue"];
    case "episode": return ["档", "gray"];
    case "web": return ["网", "teal"];
    case "attachment": {
      const match = FILE_BADGES.find(([pattern]) => pattern.test(item.source));
      return match ? [match[1], match[2]] : ["件", "gray"];
    }
  }
}

function card(item: TaskReference, index: number, actions: ReferenceActions): ContextCardItem {
  const [label, tone] = badge(item), target = item.target ?? "";
  const library = /^(document|memory):/.test(target) && actions.openLibrary;
  const attachment = target.startsWith("attachment:") && actions.openAttachment;
  return {
    key: `${index}:${item.kind}:${target || item.title}`,
    title: item.title,
    chars: item.chars,
    body: <p>{item.excerpt}</p>,
    badge: label,
    tone,
    source: item.source,
    meta: item.at ? day.format(item.at) : undefined,
    onOpen: library ? () => library(target) : attachment ? () => attachment(target.slice(11), item.source) : undefined,
    href: /^https?:\/\//.test(target) ? target : undefined,
  };
}

export function MessageReferences({ references, actions }: { references: TaskReferences; actions: ReferenceActions }) {
  const [open, setOpen] = useState(false);
  const { items, total } = references;
  return (
    <div className="message-references">
      <button type="button" className="message-references-toggle" aria-expanded={open} onClick={() => setOpen(value => !value)}>
        <LibraryBig size={14} aria-hidden="true"/>参考了 {total} 条资料<ChevronDown size={14} aria-hidden="true"/>
      </button>
      {open ? <ContextCards header="全部资料" total={total} items={items.map((item, index) => card(item, index, actions))}
        more={total > items.length ? `另有 ${total - items.length} 条，见「更多内容」` : undefined}/> : null}
    </div>
  );
}
