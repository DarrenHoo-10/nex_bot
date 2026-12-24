import { LockKeyhole } from "lucide-react";
import type { CSSProperties, ReactNode } from "react";
import type { MemoryEntry, MemoryFeed, MemoryProject } from "../../shared/memory-library";
import { AgentAvatar } from "./components/AgentAvatar";
import { FeltLibraryMark } from "./components/FeltLibraryMark";
import { libraryCovers } from "./library-covers";
import { fullDate, Highlight } from "./library-ui";
import type { MemoryActions } from "./MemoryActions";

const clock = new Intl.DateTimeFormat("zh-CN", { hour: "2-digit", minute: "2-digit", hourCycle: "h23" });
const weekday = new Intl.DateTimeFormat("zh-CN", { weekday: "short" });

function dayGroup(at: number, now: Date): "今天" | "昨天" | "更早" {
  const midnight = new Date(now.getFullYear(), now.getMonth(), now.getDate());
  if (at >= midnight.getTime()) return "今天";
  midnight.setDate(midnight.getDate() - 1);
  return at >= midnight.getTime() ? "昨天" : "更早";
}

export function memoryTime(at: number, now = new Date()) {
  const group = dayGroup(at, now);
  if (group === "今天") return clock.format(at);
  if (group === "昨天") return `昨天 ${clock.format(at)}`;
  const date = new Date(at);
  const monday = new Date(now.getFullYear(), now.getMonth(), now.getDate() - (now.getDay() + 6) % 7);
  const day = `${date.getMonth() + 1}/${date.getDate()}`;
  if (date.getFullYear() !== now.getFullYear()) return `${date.getFullYear()}/${day}`;
  return date >= monday ? weekday.format(at) : day;
}

export function Restricted() {
  return <LockKeyhole className="lib-lock" size={14} role="img" aria-label="受限"/>;
}

export function LibraryRow({ title, snippet, query, at, name, color, restricted, missing, more, open }: {
  title: string; snippet?: string; query?: string; at: number; name?: string; color?: string;
  restricted?: boolean; missing?: string; more?: ReactNode; open(): void;
}) {
  return <div className="lib-result">
    <button className="lib-result-open" type="button" onClick={open} translate="no">
      <span className={snippet ? "lib-row-title" : "lib-say"}><Highlight text={title} query={query}/>{restricted && <Restricted/>}</span>
      {snippet && <span className="lib-excerpt"><Highlight text={snippet} query={query}/></span>}
      {missing && <span className="lib-missing">还差：<Highlight text={missing} query={query}/></span>}
    </button>
    <div className="lib-meta">
      {color && <i style={{ background: color }}/>}
      {name && <span title={name} translate="no"><Highlight text={name} query={query}/></span>}
      <time title={fullDate.format(at)}>{memoryTime(at)}</time>
      {more}
    </div>
  </div>;
}

export function MemoryRow({ item, actions, project, open, query, snippet }: {
  item: MemoryEntry; project?: MemoryProject; actions: MemoryActions; open(id: string): void; query?: string; snippet?: string;
}) {
  return <LibraryRow title={item.title} snippet={snippet ?? item.conclusion} missing={item.open} at={item.updatedAt}
    name={project?.name} color={project && (libraryCovers[project.cover] ?? libraryCovers.nex).binding} restricted={item.scope === "restricted"}
    query={query} open={() => open(item.id)} more={actions.more({ item })}/>;
}

export function MemoryList({ feed, selected, select, actions, open }: {
  feed: MemoryFeed; selected?: MemoryProject; select(key?: string): void; actions: MemoryActions; open(id: string): void;
}) {
  const projects = new Map(feed.projects.map(p => [p.key, p]));
  const now = new Date();
  // One row of up to eight; more get smaller marks in even rows, so no project hangs alone and the memories stay in sight.
  const tiles = feed.projects.length + 1, many = tiles > 8;
  const columns = Math.max(Math.ceil(tiles / Math.ceil(tiles / 9)), 7);
  const groups: Record<ReturnType<typeof dayGroup>, MemoryEntry[]> = { 今天: [], 昨天: [], 更早: [] };
  const rows = selected ? feed.items.filter(item => item.project === selected.key) : feed.items;
  if (!selected) for (const item of rows) groups[dayGroup(item.updatedAt, now)].push(item);
  const row = (item: MemoryEntry) => <MemoryRow key={item.id} item={item} actions={actions} open={open}
    project={selected ? undefined : projects.get(item.project)}/>;
  return <>
    <div className="lib-projects" data-many={many || undefined} aria-label="项目" role="group" style={{ "--lib-columns": columns } as CSSProperties}>
      <button type="button" className="lib-tile" aria-pressed={!selected} onClick={() => select()}>
        <span className="lib-trio" aria-hidden="true">
          {(["green", "petal", "blue"] as const).map(id => <span key={id}>
            <AgentAvatar appearance={{ kind: "plush", id }} size={many ? (id === "blue" ? 29 : 27) : (id === "blue" ? 39 : 36)} showBadge={false}/>
          </span>)}
        </span>
        <strong>全部</strong><small>{feed.items.length}</small>
      </button>
      {feed.projects.map(p => <button key={p.key} className="lib-tile" type="button" title={p.name}
        aria-pressed={selected?.key === p.key} onClick={() => select(selected?.key === p.key ? undefined : p.key)}>
        <FeltLibraryMark cover={p.cover} size={many ? 46 : 62}/>
        <strong translate="no">{p.name}</strong><small>{p.count}</small>
      </button>)}
    </div>
    {(selected?.kind === "project" || (selected?.kind === "daily" && !!selected.merged?.length)) && <div className="lib-project-title"><h2 translate="no">{selected.name}</h2>
      {actions.more({ project: selected })}</div>}
    {!rows.length ? <EmptyLibrary text="还没有记忆"/> : selected ? rows.map(row) :
      Object.entries(groups).map(([title, items]) => items.length > 0 && <section key={title}>
        <h2>{title}</h2>{items.map(row)}
      </section>)}
  </>;
}

export function EmptyLibrary({ text, create }: { text: string; create?(): void }) {
  return <div className="lib-empty" role="status">
    <FeltLibraryMark cover={create ? "tech" : "notes"} size={create ? 112 : 96}/>
    <strong>{text}</strong>
    {create && <button type="button" onClick={create}>写第一篇</button>}
  </div>;
}
