export type TodoStatus = "todo" | "running" | "review" | "done";
export interface TodoSummary {
  date: string;
  /** Absent on Cores that use the workspace cursor for todo refreshes. */
  rev?: number;
  overdue: number;
  dueToday: number;
  review: number;
  total: number;
  attention: boolean;
  dailyPanel: boolean;
  dailyPanelEnabled: boolean;
}
export interface TodoStep {
  text: string;
  done: boolean;
}
export interface TodoAttachment {
  id: string;
  name: string;
  mime: string;
  size: number;
  url: string;
  previewUrl: string;
}
export interface TodoSaveInput {
  id: string;
  version: number;
  title: string;
  description?: string;
  owner: string;
  date?: string | null;
  priority: string;
  steps: TodoStep[];
  attachmentIds?: string[];
}
export interface TodoItem {
  id: string;
  title: string;
  description: string;
  owner: string;
  date: string;
  priority: string;
  status: TodoStatus;
  version: number;
  steps: TodoStep[];
  attachments?: TodoAttachment[];
  taskId: string | null;
  taskStatus: string | null;
  result: string;
  log: string[];
  createdAt: number;
  updatedAt: number;
}
