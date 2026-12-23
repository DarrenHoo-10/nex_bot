import { userErrorText } from "../lib/http-errors";
import { useEffect, useRef, useState } from 'react';
import { ChevronRight } from 'lucide-react';
import { api, type State } from './api';
import { CoreMemoryEditor } from './CoreMemoryEditor';

type Summary = {
  enabled: number; model: string; modelConnectionId?: string | null;
  fallbackModel?: string; fallbackConnectionId?: string | null;
  /** The external bot that does the background work, and those that could. */
  organizerBotId?: string | null; organizers?: Array<{ id: string; name: string }>;
  version: number; totalTokens: number; incomplete: boolean;
};
// The two pages edit one versioned record. Share one poller and save lock across navigation.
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
  async function save(change: { enabled?: boolean } | { model: string; modelConnectionId: string | null } | { fallbackModel: string; fallbackConnectionId: string | null } | { organizerBotId: string | null }) {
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
export type MemorySettings = ReturnType<typeof useMemorySettings>;

export function MemoryDashboard({ state, active, memory, onConfigure }: {
  state: State; active: boolean; memory: MemorySettings; onConfigure: () => void;
}) {
  const { summary, busy, error, save } = memory;
  return <><section className="preferences-section memory-dashboard" data-memory-dashboard>
    <div className="memory-overview-card">
      <label className="preferences-toggle">
        <span className="preferences-toggle-copy"><strong>开启长期记忆</strong><small>开启后会增加 Token 消耗。</small></span>
        <input type="checkbox" role="switch" name="personalMemoryEnabled" checked={!!summary?.enabled} disabled={!summary || busy} onChange={event => void save({ enabled: event.target.checked })}/>
      </label>
      <div className="memory-overview-footer">
        <div><small>总 Token</small><strong data-memory-total>{summary ? `${summary.incomplete ? '≥ ' : ''}${summary.totalTokens.toLocaleString()}` : '—'}</strong></div>
        <button type="button" onClick={onConfigure}>配置记忆模型<ChevronRight size={15} aria-hidden="true"/></button>
      </div>
    </div>
    {error && <p role="alert" className="model-error">{error}</p>}
  </section><CoreMemoryEditor bots={state.bots} active={active}/></>;
}
