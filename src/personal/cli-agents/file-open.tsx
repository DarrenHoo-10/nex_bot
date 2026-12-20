import { createContext, useContext, useEffect, useState, type KeyboardEvent, type MouseEvent, type ReactNode } from "react";
import type { CliSessionKey } from "../../../shared/cli-agents";
import type { FileRef } from "../../../shared/cli-files";
import type { OpenFileHandler } from "../AgentDesktop";
import { desktop } from "../api";

/** Opens a file named in a session: a viewer tab, or (Ctrl/⌘ on the session's own computer) its default app. */
export type CliOpenFile = (key: CliSessionKey, ref: FileRef, external: boolean) => void;
export const CliFileOpenContext = createContext<CliOpenFile | undefined>(undefined);

/** The opener of the transcript being rendered, bound to its session. */
export const SessionFileContext = createContext<OpenFileHandler | undefined>(undefined);
export const useSessionFileOpener = () => useContext(SessionFileContext);

let localDevice: Promise<string | undefined> | undefined;
/** The device id of this desktop client, when it runs NexAgent sessions itself. */
export function useLocalDeviceId(): string | undefined {
  const [id, setId] = useState<string>();
  useEffect(() => {
    if (!desktop?.deviceState || !desktop.openPath) return;
    let live = true;
    localDevice ??= desktop.deviceState().then((state) => state.deviceId || undefined, () => undefined);
    void localDevice.then((value) => { if (live) setId(value); });
    return () => { live = false; };
  }, []);
  return id;
}

function hasActiveTextSelection(): boolean {
  const selection = window.getSelection();
  if (!selection || selection.isCollapsed || !selection.rangeCount) return false;
  return Boolean(selection.getRangeAt(0).toString().trim() || selection.toString().trim());
}

/** A file path inside a tool row: opens the file without toggling the row. */
export function FileRefInline({ fileRef, children, className }: { fileRef: FileRef; children: ReactNode; className?: string }) {
  const open = useSessionFileOpener();
  if (!open) return <>{children}</>;
  const label = fileRef.line ? `${fileRef.path}:${fileRef.line}` : fileRef.path;
  const activate = (event: MouseEvent | KeyboardEvent) => {
    if (event.type === "click" && hasActiveTextSelection()) return;
    event.preventDefault();
    event.stopPropagation();
    open(fileRef, event.ctrlKey || event.metaKey);
  };
  return <span role="link" tabIndex={0} className={className ? `file-ref ${className}` : "file-ref"} title={`打开 ${fileRef.path}`}
    onClick={activate}
    onContextMenu={(event) => {
      if (!desktop?.showLinkContextMenu || hasActiveTextSelection()) return;
      event.preventDefault();
      event.stopPropagation();
      void desktop.showLinkContextMenu(label);
    }}
    onKeyDown={(event) => { if (event.key === "Enter" || event.key === " ") activate(event); }}>{children}</span>;
}
