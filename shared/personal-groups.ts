export const groupActions = [
  "group.create",
  "group.list",
  "group.get",
  "group.history",
  "group.update",
  "group.delete",
  "group.send",
  "group.file",
] as const;
export const groupHandoffLimit = 20;
export interface GroupRules {
  instructions: string;
  minimum: number;
  margin: number;
  history: number;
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
  senderId: string | null;
  author: string;
  content: string;
  mentions: string[];
  quoteId: string | null;
  route: string;
  note: string;
  createdAt: number;
  files: GroupFile[];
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
  /** Present only while the owner has a pending group dispatch decision. */
  dispatchConsent?: { botId: string; externalIds: string[] };
  group: PersonalGroup;
  messages: GroupMessage[];
  deliveries: GroupDelivery[];
  manualOnly: boolean;
  hasMore: boolean;
  /** The lead wants to put Agents to work here, and external Bots that read this group make it the owner's call. */
  dispatchConsent?: { botId: string; externalIds: string[] };
}
