import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { ArrowLeft, Check, Shield } from "lucide-react";
import type { BotCollaboration } from "../../shared/bot-collaboration";
import type { CliSessionKey } from "../../shared/cli-agents";
import type { PersonalGroup } from "../../shared/personal-groups";
import { desktop, str, type RecordRow, type State } from "./api";
import { answerCollaboration, CollaborationContext, decideCollaboration, isDecisionConflict, stopCollaboration, type CollaborationStore } from "./bot-collaborations";
import { AgentAvatar } from "./components/AgentAvatar";
import { BotCollaborationPanel } from "./components/BotCollaborationPanel";
import { WorkspaceFrame } from "./components/WorkspaceFrame";
import { GroupBoardPanel } from "./GroupBoardPanel";
import type { GroupBoardWork } from "./group-board";
import { boardText } from "./group-board-i18n";
import { GroupChat } from "./GroupChat";
import { GroupAvatar, groupApi, refreshGroups, type Input } from "./GroupContacts";

function GroupEditor({
  group,
  bots,
  exit,
  saved,
  initial,
}: {
  group?: PersonalGroup;
  bots: RecordRow[];
  exit(): void;
  saved(id?: string): void;
  initial: string;
}) {
  const [version] = useState(group?.version);
  const [name, setName] = useState(group?.name ?? ""),
    [members, setMembers] = useState(group?.memberIds ?? []);
  const [managers, setManagers] = useState(group?.managerIds ?? []);
  const [chosenLead, setLead] = useState(group?.leadId ?? null);
  // The Bot that answers when nobody is mentioned: the choice, or the first local member.
  const lead = chosenLead && members.includes(chosenLead) ? chosenLead
    : members.find((id) => !bots.find((bot) => bot.id === id)?.external_platform) ?? members[0] ?? null;
  const [busy, setBusy] = useState(false),
    [error, setError] = useState(""),
    [deleting, setDeleting] = useState(false);
  const opKey = useRef<{ digest: string; key: string } | null>(null);
  async function change(op: string, fields: Input, removed = false) {
    if (busy) return;
    const body = { ...(group ? { groupId: group.id, version } : {}), ...fields };
    const digest = JSON.stringify([op, body]);
    if (opKey.current?.digest !== digest) opKey.current = { digest, key: crypto.randomUUID() };
    setBusy(true);
    setError("");
    try {
      const result = await groupApi<{ id: string }>(op, { ...body, clientId: opKey.current.key });
      opKey.current = null;
      refreshGroups();
      saved(removed ? undefined : result.id);
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  }
  function toggleMember(id: string) {
    if (busy) return;
    setMembers((prev) => {
      if (prev.includes(id)) {
        setManagers((mgrs) => mgrs.filter((m) => m !== id));
        return prev.filter((item) => item !== id);
      }
      return [...prev, id];
    });
  }
  function toggleManager(id: string) {
    if (busy) return;
    setManagers((prev) => (prev.includes(id) ? prev.filter((m) => m !== id) : [...prev, id]));
  }
  return (
    <div className="group-editor">
      <header>
        <button type="button" className="icon-button" aria-label="返回" onClick={exit}>
          <ArrowLeft />
        </button>
        <GroupAvatar group={{ memberIds: members }} bots={bots} initial={initial} />
        <h2>{group ? "群资料" : "新建群组"}</h2>
      </header>
      <form
        onSubmit={(e) => {
          e.preventDefault();
          void change(group ? "update" : "create", {
            name: name.trim(),
            memberIds: members,
            managerIds: managers.filter((m) => members.includes(m)),
            ...(lead ? { leadId: lead } : {}),
            ...(group ? {} : { rules: null }),
          });
        }}
      >
        <label className="group-editor-field">
          <span className="group-editor-cap">群名称</span>
          <input value={name} required maxLength={100} placeholder="输入群组名称" onChange={(e) => setName(e.target.value)} />
        </label>
        <div className="group-editor-field">
          <span className="group-editor-cap">
            <span>群成员</span>
            <small>已选 {members.length}</small>
          </span>
          <div className="group-roster">
            {bots.map((bot) => {
              const id = str(bot.id);
              const selected = members.includes(id);
              const isManager = selected && managers.includes(id);
              return (
                <div
                  key={id}
                  className={`group-roster-row${selected ? " is-selected" : ""}`}
                  role="checkbox"
                  aria-checked={selected}
                  tabIndex={0}
                  onClick={() => toggleMember(id)}
                  onKeyDown={(event) => {
                    if (event.target !== event.currentTarget) return;
                    if (event.key === " " || event.key === "Enter") {
                      event.preventDefault();
                      toggleMember(id);
                    }
                  }}
                >
                  <span className="group-roster-check" aria-hidden="true">
                    {selected ? <Check size={12} strokeWidth={3} /> : null}
                  </span>
                  <AgentAvatar bot={bot} allBots={bots} size={34} />
                  <span className="group-roster-name">{str(bot.name)}</span>
                  {selected ? (
                    <button
                      type="button"
                      className={`group-mgr-chip${lead === id ? " is-on" : ""}`}
                      aria-pressed={lead === id}
                      disabled={busy}
                      onClick={(event) => {
                        event.stopPropagation();
                        setLead(id);
                      }}
                    >
                      负责
                    </button>
                  ) : null}
                  {selected ? (
                    <button
                      type="button"
                      className={`group-mgr-chip${isManager ? " is-on" : ""}`}
                      aria-pressed={isManager}
                      onClick={(event) => {
                        event.stopPropagation();
                        toggleManager(id);
                      }}
                    >
                      <Shield size={11} />
                      <span>{isManager ? "管理员" : "管理"}</span>
                    </button>
                  ) : null}
                </div>
              );
            })}
          </div>
        </div>
        <button disabled={busy || !name.trim()} className="group-primary">
          {group ? "保存" : "创建群组"}
        </button>
      </form>
      {group && (
        <div className="group-actions">
          <button disabled={busy} onClick={() => void change("update", { archived: !group.archived })}>
            {group.archived ? "恢复群" : "归档群"}
          </button>
          <button disabled={busy} onClick={() => (deleting ? void change("delete", {}, true) : setDeleting(true))}>
            {deleting ? "确认解散并删除群记录" : "解散群"}
          </button>
          {deleting && <button onClick={() => setDeleting(false)}>取消</button>}
        </div>
      )}
      {error && <p role="alert">{error}</p>}
    </div>
  );
}

export function GroupWorkspace({ id, focus, jumpCollab, onConsumedJumpCollab, state, initial, sidebar, overlay, menu, open, leave, dark, collapsed, wide, collaborations, openSession }: {
  collaborations: { list: BotCollaboration[]; byId: ReadonlyMap<string, BotCollaboration>; reload(): void };
  openSession(key: CliSessionKey): void;
  id?: string;
  focus?: number;
  jumpCollab?: { id: string; groupId: string; member: string; nonce: number } | null;
  onConsumedJumpCollab?(): void;
  state: State;
  initial: string;
  sidebar: ReactNode;
  overlay: ReactNode;
  menu(): void;
  open(id: string): void;
  leave(): void;
  dark: boolean;
  collapsed: boolean;
  wide: boolean;
}) {
  const [editing, setEditing] = useState<PersonalGroup>();
  const [watching, setWatching] = useState<{ id: string; member: string; opener?: HTMLElement | null }>();
  const [boardOpen, setBoardOpen] = useState(false);
  const [boardOpener, setBoardOpener] = useState<HTMLElement | null>(null);
  const [groupInfo, setGroupInfo] = useState<{ id: string; name: string; archived: boolean; revision: string; active: boolean }>();
  useEffect(() => {
    setWatching(undefined);
    setBoardOpen(false);
    setBoardOpener(null);
    setGroupInfo(undefined);
  }, [id]);
  const { byId, reload, list } = collaborations;
  const work = useMemo(() => list.filter((item) => item.group?.id === id), [list, id]);
  const watched = watching && !editing ? byId.get(watching.id) : undefined;
  const showingBoard = Boolean(id && boardOpen && !editing && !watched);
  const rightOpen = Boolean(watched || showingBoard);
  const reply = useRef<(item: BotCollaboration) => void>(() => {});
  const jumpMessage = useRef<(messageId: string) => void>(() => {});
  const continueWork = useRef<(item: GroupBoardWork) => void>(() => {});
  const handleGroupState = useCallback((info: { id: string; name: string; archived: boolean; revision: string; active: boolean }) => {
    setGroupInfo((current) =>
      current &&
      current.id === info.id &&
      current.name === info.name &&
      current.archived === info.archived &&
      current.revision === info.revision &&
      current.active === info.active
        ? current
        : info,
    );
  }, []);
  const toggleBoard = useCallback((opener?: HTMLElement | null) => {
    setWatching(undefined);
    setBoardOpener(opener ?? null);
    setBoardOpen((open) => !open);
  }, []);
  const closeBoard = useCallback(() => setBoardOpen(false), []);
  const store = useMemo<CollaborationStore>(() => ({
    byId, placed: new Set(),
    open: (item, member, opener) => {
      setBoardOpen(false);
      setWatching({ id: item, member, opener });
    },
    answer: async (request, decision, answers) => { await answerCollaboration(request, decision, answers); reload(); },
    decide: async (decision) => {
      try {
        await decideCollaboration(decision);
        reload();
      } catch (failure) {
        if (isDecisionConflict(failure)) reload();
        throw failure;
      }
    },
    reload,
    stop: async (item) => { await stopCollaboration(item); reload(); },
    reply: (item) => reply.current(item),
    openSession: (key) => openSession(key as CliSessionKey),
  }), [byId, reload, openSession]);
  const currentGroupInfo = groupInfo?.id === id ? groupInfo : undefined;
  const workSignature = useMemo(
    () => work.map((item) => `${item.id}:${item.status}:${item.endedAt ?? ""}`).join("|"),
    [work],
  );
  const boardRevision = `${state.sync.revision ?? 0}|${currentGroupInfo?.revision ?? ""}|${workSignature}`;
  const boardActive = Boolean(currentGroupInfo?.active || work.some((item) => item.endedAt === null));
  const boardAria = currentGroupInfo?.name
    ? boardText("groupBoard.panelAria", { name: currentGroupInfo.name })
    : boardText("groupBoard.groupScope");
  const panelNode = watched ? (
    <CollaborationContext.Provider value={store}>
      <BotCollaborationPanel
        item={watched}
        member={watching!.member}
        opener={watching!.opener}
        select={(member) => setWatching((current) => current ? { ...current, member } : { id: watched.id, member })}
        openSession={openSession}
        close={() => setWatching(undefined)}
      />
    </CollaborationContext.Provider>
  ) : null;
  const boardNode = showingBoard && id ? (
    <GroupBoardPanel
      key={JSON.stringify([id, state.sync.bootId, state.sync.privacyEpoch])}
      groupId={id}
      groupName={currentGroupInfo?.name}
      archived={currentGroupInfo?.archived ?? false}
      bots={state.bots}
      initial={initial}
      revision={boardRevision}
      conversationRevision={currentGroupInfo?.revision}
      active={boardActive}
      opener={boardOpener}
      onJumpMessage={(messageId) => jumpMessage.current(messageId)}
      onContinueWork={(item) => continueWork.current(item)}
      close={closeBoard}
    />
  ) : null;
  return (
    <div className="workspace-stage" data-shell={desktop?.mode === "client" ? "1" : "0"} data-dark={dark ? "1" : "0"}>
      <WorkspaceFrame className="group-workspace" sidebar={sidebar} collapsed={collapsed} resizable={wide}
        data-page="groups" data-theme="studio" data-right={rightOpen && wide ? "open" : "closed"} data-dark={dark ? "1" : "0"}>
        <main>
          {id && editing?.id !== id ? (
            <CollaborationContext.Provider value={store}>
              <GroupChat
                key={id}
                work={work}
                reply={reply}
                jumpCollab={jumpCollab?.groupId === id ? jumpCollab : null}
                onConsumedJumpCollab={onConsumedJumpCollab}
                id={id}
                focus={focus}
                initial={initial}
                bots={state.bots}
                menu={menu}
                edit={setEditing}
                boardOpen={showingBoard}
                onToggleBoard={toggleBoard}
                jumpMessage={jumpMessage}
                continueWork={continueWork}
                onGroupState={handleGroupState}
              />
            </CollaborationContext.Provider>
          ) : (
            <GroupEditor key={editing?.id ?? "new"} group={id ? editing : undefined} bots={state.bots} initial={initial}
              exit={() => id ? setEditing(undefined) : leave()}
              saved={(saved) => { setEditing(undefined); if (!saved) leave(); else if (saved !== id) open(saved); }}/>
          )}
        </main>
        {watched
          ? (wide ? <aside className="inspector ds-drawer glass collab-panel" aria-label={`协作：${watched.title}`}>{panelNode}</aside> : panelNode)
          : showingBoard
            ? (wide ? <aside id="group-board-panel" className="inspector ds-drawer glass group-board-panel" aria-label={boardAria}>{boardNode}</aside> : boardNode)
            : null}
        {overlay}
      </WorkspaceFrame>
    </div>
  );
}
