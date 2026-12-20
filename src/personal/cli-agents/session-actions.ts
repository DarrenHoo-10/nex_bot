// Quick actions on any session (peek, open on the right) that the Agent workspace provides to
// views deep in its tree, such as the collaboration panel inside a session pane.
import { createContext, useContext } from "react";
import type { CliSessionKey } from "../../../shared/cli-agents";

export interface CliSessionActions {
  /** Pins a session as a tab in the right workspace (undefined on viewports <1024px). */
  pin?: (key: CliSessionKey) => void;
  /** Toggles the read-only session peek anchored to `anchor`. */
  openPeek: (key: CliSessionKey, anchor?: HTMLElement | null) => void;
  closePeek: () => void;
}
export const CliSessionActionsContext = createContext<CliSessionActions | undefined>(undefined);
export const useCliSessionActions = () => useContext(CliSessionActionsContext);
