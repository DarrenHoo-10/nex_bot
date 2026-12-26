import { Fragment, useEffect, useRef, useState } from "react";
import type { BotCollaboration } from "../../shared/bot-collaboration";
import type { PersonalGroup } from "../../shared/personal-groups";
import { api, type RecordRow } from "./api";
import type { Appearance } from "./avatars/appearance";
import { AgentAvatar } from "./components/AgentAvatar";
import { ContactJobRows } from "./components/ContactSidebar";
import { UserAvatar } from "./components/UserAvatar";
import { cleanGroupPreview } from "./group-discuss";
import { PRIVACY_CHANGE } from "./workspace-sync";
import "./groups.css";

export type Input = Record<string, unknown>;
export async function groupApi<T>(op: string, input: Input = {}, signal?: AbortSignal): Promise<T> {
  const result = await api<unknown>("groups/" + op, input, signal);
  const fields = result as Record<string, unknown> | null;
  if (
    (op === "list" && !Array.isArray(fields?.groups)) ||
    (op === "search" && !Array.isArray(result)) ||
    (op === "defaults" && (!fields?.rules || typeof fields.version !== "number")) ||
    (op === "history" && (!fields?.group || !Array.isArray(fields.messages) || !Array.isArray(fields.deliveries)))
  ) {
    throw new Error("当前 Core 未返回有效的群组数据");
  }
  return result as T;
}
export function refreshGroups() {
  window.dispatchEvent(new Event("nex-group-change"));
}
export function useGroupData<T>(op: string, input: Input, options?: { keepPreviousData?: boolean; poll?: boolean; interval?: number }) {
  const key = JSON.stringify(input);
  const keepPrevious = options?.keepPreviousData === true;
  const poll = options?.poll !== false;
  const interval = options?.interval ?? 5000;
  const [result, setResult] = useState<{ key: string; sig: string; data: T }>();
  const [error, setError] = useState("");
  const lastSigRef = useRef<{ key: string; sig: string }>({ key: "", sig: "" });
  useEffect(() => {
    let closed = false;
    let current: AbortController | undefined;
    let queued: "poll" | "change" | undefined;
    const load = (explicit = false) => {
      if (!explicit && (!poll || document.hidden)) return;
      if (current) {
        queued = explicit || queued === "change" ? "change" : "poll";
        return;
      }
      const controller = new AbortController();
      current = controller;
      void groupApi<T>(op, JSON.parse(key), controller.signal)
        .then((data) => {
          if (!closed && !controller.signal.aborted) {
            const sig = JSON.stringify(data);
            if (lastSigRef.current.key !== key || lastSigRef.current.sig !== sig) {
              lastSigRef.current = { key, sig };
              setResult({ key, sig, data });
            }
            setError("");
          }
        })
        .catch((e) => {
          if (!closed && !controller.signal.aborted) {
            setError(String(e.message ?? e));
            if ([401, 403, 404].includes(e.status)) {
              lastSigRef.current = { key: "", sig: "" };
              setResult(undefined);
            }
          }
        })
        .finally(() => {
          current = undefined;
          if (!closed && queued) {
            const changed = queued === "change";
            queued = undefined;
            load(changed);
          }
        });
    };
    let timer: number | undefined;
    const visible = () => {
      window.clearInterval(timer);
      if (!poll || document.hidden) return;
      load();
      timer = window.setInterval(load, interval);
    };
    const changed = () => load(true);
    window.addEventListener("nex-group-change", changed);
    window.addEventListener(PRIVACY_CHANGE, changed);
    document.addEventListener("visibilitychange", visible);
    visible();
    return () => {
      closed = true;
      current?.abort();
      clearInterval(timer);
      window.removeEventListener("nex-group-change", changed);
      window.removeEventListener(PRIVACY_CHANGE, changed);
      document.removeEventListener("visibilitychange", visible);
    };
  }, [key, op, poll, interval]);
  const data = result && (result.key === key || keepPrevious) ? result.data : undefined;
  return { data, error };
}

type ContactAppearances = ReadonlyMap<RecordRow["id"], Appearance>;

export function GroupAvatar({
  group,
  bots,
  appearances,
  initial,
  size = 38,
}: {
  group: Pick<PersonalGroup, "memberIds">;
  bots?: RecordRow[];
  appearances?: ContactAppearances;
  initial: string;
  size?: number;
}) {
  const members = [null, ...group.memberIds.slice(0, 8)];
  const columns = members.length < 2 ? 1 : members.length <= 4 ? 2 : 3;
  const cell = Math.floor((size - 4 - columns) / columns);
  const cells = members.map((member) => (
    <span
      key={member ?? "me"}
      className="group-avatar-cell"
      title={member ? undefined : initial}
      style={{ width: cell, height: cell, fontSize: cell * 0.6 }}
    >
      {member ? (
        <AgentAvatar appearance={appearances?.get(member)} bot={bots?.find((b) => b.id === member)} allBots={bots} size={cell} />
      ) : (
        <UserAvatar size={cell} animated={false}/>
      )}
    </span>
  ));
  return (
    <span className="group-avatar" style={{ width: size, height: size }} aria-hidden="true">
      {members.length === 3 ? (
        <>
          <span>{cells[0]}</span>
          <span>{cells.slice(1)}</span>
        </>
      ) : (
        Array.from({ length: Math.ceil(cells.length / columns) }, (_, i) => (
          <span key={i}>{cells.slice(i * columns, (i + 1) * columns)}</span>
        ))
      )}
    </span>
  );
}

interface SearchHit {
  groupId: string;
  name: string;
  seq: number;
  content: string;
}
function GroupSearch({
  query,
  visible,
  open,
  groups,
  appearances,
  initial,
}: {
  query: string;
  visible: boolean;
  open(id: string, seq?: number): void;
  groups: PersonalGroup[];
  appearances: ContactAppearances;
  initial: string;
}) {
  const { data, error } = useGroupData<SearchHit[]>("search", { query }, { poll: visible });
  return (
    <>
      {error && !data ? <GroupLoadError text={error} /> : null}
      {data?.map((hit) => (
        <button key={hit.seq} className="contact-item" onClick={() => open(hit.groupId, hit.seq)}>
          <GroupAvatar
            group={{ memberIds: groups.find((g) => g.id === hit.groupId)?.memberIds ?? [] }}
            appearances={appearances}
            initial={initial}
          />
          <span className="contact-item-copy">
            <strong>{hit.name}</strong>
            <small>{cleanGroupPreview(hit.content).slice(0, 90)}</small>
          </span>
        </button>
      ))}
    </>
  );
}

/** A list that never arrived is not an empty list. */
function GroupLoadError({ text }: { text: string }) {
  return <div className="sidebar-empty" role="alert">{text}<button type="button" onClick={refreshGroups}>重试</button></div>;
}

function GroupLine({ group, work }: { group: PersonalGroup; work?: { text: string; wait: boolean } }) {
  if (group.archived) return <span>已归档</span>;
  if (work?.wait) return <span className="is-waiting">等你定：{work.text}</span>;
  return <span>{cleanGroupPreview(group.preview ?? "")}</span>;
}

export function GroupContacts({
  appearances,
  visible,
  initial,
  selected,
  query,
  collapsed,
  open,
  work,
  jobsByOwner,
  onOpenCollaboration,
}: {
  appearances: ContactAppearances;
  visible: boolean;
  /** What the Agents working for a group are doing, by `group:<id>`. */
  work?: ReadonlyMap<string, { text: string; wait: boolean }>;
  jobsByOwner?: ReadonlyMap<string, BotCollaboration[]>;
  onOpenCollaboration?(item: BotCollaboration): void;
  initial: string;
  selected?: string;
  query: string;
  collapsed: boolean;
  open(id: string, seq?: number): void;
}) {
  const { data, error } = useGroupData<{ groups: PersonalGroup[] }>("list", {}, { poll: visible });
  const groups =
    data?.groups.filter((g) => !query || g.name.toLocaleLowerCase().includes(query.toLocaleLowerCase())) ?? [];
  return (
    <>
      {error && !data && !collapsed ? <GroupLoadError text={error} /> : null}
      {!!groups.length && (
        <section>
          {!collapsed && <div className="sidebar-section-title">群组</div>}
          {groups.map((g) => {
            const ownerJobs = !collapsed ? jobsByOwner?.get(`group:${g.id}`) : undefined;
            return (
              <Fragment key={g.id}>
                <button
                  className={`contact-item ${selected === g.id ? "is-selected" : ""}`}
                  title={g.name}
                  onClick={() => open(g.id)}
                >
                  <GroupAvatar group={g} appearances={appearances} initial={initial} />
                  {!collapsed && (
                    <span className="contact-item-copy">
                      <strong>{g.name}</strong>
                      <span className="contact-item-preview">
                        <GroupLine group={g} work={work?.get(`group:${g.id}`)} />
                        {g.unread > 0 && <b className="contact-unread">{g.unread}</b>}
                      </span>
                    </span>
                  )}
                </button>
                <ContactJobRows
                  ownerName={g.name}
                  jobs={ownerJobs}
                  onOpenJob={onOpenCollaboration}
                  onOpenOwner={() => open(g.id)}
                />
              </Fragment>
            );
          })}
        </section>
      )}
      {query.trim() && (
        <GroupSearch query={query.trim()} visible={visible} open={open} groups={data?.groups ?? []} appearances={appearances} initial={initial} />
      )}
    </>
  );
}
