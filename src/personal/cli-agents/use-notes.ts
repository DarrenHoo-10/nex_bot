// Pending annotations of one conversation. Kept strictly local to this client
// (never synced to Core) until they are sent inside a user message.
import { useCallback, useEffect, useRef, useState } from "react";
import type { CliSessionKey } from "../../../shared/cli-agents";
import { readNotes, storeNotes, type Note } from "./WorkbenchReview";

export function useNotes(key: CliSessionKey) {
  const [notes, setNotes] = useState<Note[]>(() => readNotes(key));
  const mountedKey = useRef(key);
  useEffect(() => {
    if (mountedKey.current === key) return;
    mountedKey.current = key;
    setNotes(readNotes(key));
  }, [key]);

  const update = useCallback((next: Note[]) => {
    setNotes(next);
    storeNotes(key, next);
  }, [key]);

  return { notes, update };
}
