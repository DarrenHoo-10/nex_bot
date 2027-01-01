import { userErrorText } from "../lib/http-errors";
import { useEffect, useRef, useState } from 'react';
import { api, type State } from './api';

type MemoryModelSource = "custom" | "platform";
type MemoryChange =
  | { enabled: boolean }
  | { allowPlatformMuse: boolean }
  | { memoryModelSource: MemoryModelSource; organizerBotId?: null }
  | { organizerBotId: string }
  | { model: string; modelConnectionId: string | null }
  | { fallbackModel: string; fallbackConnectionId: string | null };
type Summary = {
  memoryModelSource?: MemoryModelSource;
  platformMemory?: { available: boolean; label?: string; model?: string; muse?: boolean };
  allowPlatformMuse?: boolean;
  knowledgeQueue?: { pending: number; running: number; received: number; unknown: number; lastFinished?: number | null };
  enabled: number; model: string; modelConnectionId?: string | null;
  fallbackModel?: string; fallbackConnectionId?: string | null;
  /** The external bot that does the background work, and those that could. */
  organizerBotId?: string | null; organizers?: Array<{ id: string; name: string }>;
  version: number; totalTokens: number; incomplete: boolean;
};
// All collection controls share a single versioned record and save lock.
export function useMemorySettings(state: State, active: boolean) {
  const [summary, setSummary] = useState<Summary>();
  const [busy, setBusy] = useState(false), [error, setError] = useState('');
  const generation = useRef(0), saving = useRef(false);
  useEffect(() => {
    const current = ++generation.current;
    setSummary(undefined); setError('');
    if (!active) return;
    const load = async () => {
      if (saving.current) return;
      try {
        const value = await api<Summary>('memory/summary', {});
        if (generation.current === current && !saving.current) {
          setSummary(previous => !previous || value.version >= previous.version ? value : previous);
          setError('');
        }
      } catch (failure) {
        if (generation.current === current) setError(userErrorText(failure, '读取失败'));
      }
    };
    void load(); const timer = setInterval(() => void load(), 5000);
    return () => { generation.current++; clearInterval(timer); };
  }, [active, state.sync.coreId]);
  async function save(change: MemoryChange) {
    if (!summary || saving.current) return;
    const current = generation.current;
    saving.current = true; setBusy(true); setError('');
    try {
      const value = await api<Summary>('memory/settings', { enabled: !!summary.enabled, ...change, version: summary.version });
      if (generation.current === current) setSummary(value);
    } catch (failure) {
      if (generation.current === current) {
        setError(userErrorText(failure, '保存失败'));
        try {
          const value = await api<Summary>('memory/summary', {});
          if (generation.current === current) setSummary(value);
        } catch { /* Keep the last confirmed value until the next poll. */ }
      }
    } finally { saving.current = false; setBusy(false); }
  }
  return { summary, busy, error, save };
}
