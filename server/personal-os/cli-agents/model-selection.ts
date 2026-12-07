import type { CoreStore } from "../store.ts";

export interface ModelSelection { connectionId: string; model: string }

export function selectedConnection(store: CoreStore, { connectionId, model }: ModelSelection) {
  const connection = store.connection(connectionId);
  if (!connection?.enabled || connection.status !== "active" || connection.workspace_id !== store.workspace || connection.owner_user_id !== store.owner ||
      !connection.credential_ref || !store.get("SELECT id FROM secrets WHERE id=?", connection.credential_ref)) return;
  const enabled = store.modelVisibility(connectionId).models;
  if (enabled && !enabled.includes(model)) return;
  return connection;
}
