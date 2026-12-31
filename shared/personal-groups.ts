export const groupActions = [
  "group.create",
  "group.list",
  "group.get",
  "group.history",
  "group.update",
  "group.delete",
  "group.send",
  "group.file",
  "group.board.read",
  "group.board.write",
  "group.work.search",
  "group.work.create",
  "group.work.attach",
  "group.work.update",
] as const;
export const groupHandoffLimit = 20;
export interface GroupRules {
  instructions: string;
  minimum: number;
  margin: number;
  history: number;
}

/** `discuss` on `POST /api/groups/send`, owner only. Every member but the lead says one thing on its own, or only the
 * mentioned ones, then the lead sums up. `respond` asks the same members to answer each other and quotes the summary. */
export type GroupDiscuss = "opinion" | "respond";

export const groupWorkStatuses = ["active", "waiting", "completed", "archived"] as const;
export type GroupWorkUpdateStatus = typeof groupWorkStatuses[number];
/** Inactivity is computed by Core and cannot be requested as an update. */
export type GroupWorkStatus = GroupWorkUpdateStatus | "idle";

/** A group board snapshot lists work across turns. Each turn keeps its own rootId. */
export interface GroupWork {
  id: string;
  title: string;
  goal: string;
  status: GroupWorkStatus;
  updatedAt: number;
}

export interface GroupWorkUpdate {
  groupId: string;
  action: "update";
  workId: string;
  status: GroupWorkUpdateStatus;
  clientId: string;
}

export interface GroupWorkUpdated {
  ok: true;
  workId: string;
}

export interface GroupSendRequest {
  groupId: string;
  clientId: string;
  content?: string;
  mentions?: string[];
  quoteId?: string;
  fileIds?: string[];
  assign?: boolean;
  summaryBotId?: string;
  discuss?: GroupDiscuss;
  workId?: string;
}

export interface GroupSendResult {
  id: string;
  rootId: string;
  workId?: string;
}

export const defaultGroupRules: GroupRules = { instructions: "", minimum: 0.7, margin: 0.1, history: 8 };

export interface PersonalGroup {
  id: string;
  name: string;
  memberIds: string[];
  managerIds: string[];
  /** The Bot that answers when nobody is mentioned and takes work back from the others. */
  leadId: string | null;
  rules: GroupRules;
  inheritsRules: boolean;
  version: number;
  archived: boolean;
  readSeq: number;
  unread: number;
  preview: string;
}

export interface GroupFile {
  id: string;
  name: string;
  size: number;
}

export interface GroupMessage {
  id: string;
  seq: number;
  rootId: string;
  workId?: string;
  senderId: string | null;
  author: string;
  content: string;
  mentions: string[];
  quoteId: string | null;
  route: string;
  note: string;
  createdAt: number;
  files: GroupFile[];
  /** On the owner's message: it opened a round. */
  discuss?: GroupDiscuss;
  /** On a Bot's message: what it was in that round. */
  part?: GroupDiscuss | "summary";
}

export interface GroupDelivery {
  id: string;
  rootId: string;
  messageId: string;
  botId: string;
  stage: string;
  status: string;
  detail: string;
}

export interface GroupHistory {
  group: PersonalGroup;
  messages: GroupMessage[];
  deliveries: GroupDelivery[];
  manualOnly: boolean;
  hasMore: boolean;
  /** `discuss` works here right now: the lead can sum up and at least one other member can speak. Absent from an older Core. */
  canDiscuss?: boolean;
  /** The lead wants to put Agents to work here, and external Bots that read this group make it the owner's call. */
  dispatchConsent?: { botId: string; externalIds: string[] };
}
