// A card under a turn's final reply for each HTML page the agent wrote or changed in that
// turn: the page's name and one line of description. A click opens it in the right panel.
import { useEffect, useState } from "react";
import { CodeXml } from "lucide-react";
import type { CliSessionKey } from "../../../shared/cli-agents";
import { fileName, parseFileRef } from "../../../shared/cli-files";
import { useSessionFileOpener } from "./file-open";
import { loadPageMeta, type PageMeta } from "./page-meta";
import "./file-tab.css";

/** At most this many cards under one reply. */
export const PAGE_CARDS_MAX = 3;

export function PageCards({ sessionKey, paths }: { sessionKey: CliSessionKey; paths: readonly string[] }) {
  const open = useSessionFileOpener();
  if (!open || !paths.length) return null;
  return <div className="na-page-cards">
    {paths.slice(0, PAGE_CARDS_MAX).map((path) => <PageCard key={path} sessionKey={sessionKey} path={path} onOpen={(external) => {
      const ref = parseFileRef(path, { loose: true });
      if (ref) open(ref, external);
    }}/>)}
  </div>;
}

function PageCard({ sessionKey, path, onOpen }: { sessionKey: CliSessionKey; path: string; onOpen(external: boolean): void }) {
  const [meta, setMeta] = useState<PageMeta>();
  useEffect(() => {
    let live = true;
    void loadPageMeta(sessionKey, path).then((value) => { if (live) setMeta(value); });
    return () => { live = false; };
  }, [sessionKey, path]);
  const name = fileName(path);
  return <button type="button" className="na-page-card" title={path} onClick={(event) => onOpen(event.ctrlKey || event.metaKey)}>
    <span className="na-page-icon" aria-hidden="true"><CodeXml size={16}/></span>
    <span className="na-page-text">
      <strong>{meta?.title || name}</strong>
      <small>{meta?.description || (meta?.title ? name : "HTML 页面")}</small>
    </span>
  </button>;
}
