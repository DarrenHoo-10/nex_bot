// Collaboration ("协作") preferences inside SettingsPage (design section 9.6).
import { Switch } from "../ui";
import { useEffect, useState } from "react";
import { Check, ChevronRight, Minus, Plus } from "lucide-react";
import type { PlushId } from "../../../shared/personal-appearance";
import { AgentAvatar } from "../components/AgentAvatar";
import type { CliEngine } from "../../../shared/cli-agents";
import { userErrorText } from "../../lib/http-errors";
import { fetchTeamSettings, saveTeamSettings } from "./api";
import { AGENT_LABEL } from "./session-model";
import { HarnessMark } from "./tokendance/HarnessMark";
import { CLI_NETWORK_PROXY_LABEL, CLI_NETWORK_PROXY_MODES, MAX_TEAM_SCRIPT_CHARS, MAX_TEAM_WORKERS, type CliNetworkProxyMode } from "../../../shared/cli-team";
import { SegmentedControl } from "../ui/motion";
import {
  DEFAULT_TEAM_SETTINGS,
  TEAM_DISPATCH_MODE_LABEL,
  type CliTeamDispatchMode,
  type CliTeamSettings,
} from "./team";
import { WorkerHistoryDialog } from "./WorkerHistoryDialog";
import { workerHistoryText } from "./worker-history-i18n";

const DISPATCH_OPTIONS: Array<{ mode: CliTeamDispatchMode; hint: string; crew: PlushId[]; asleep?: boolean }> = [
  { mode: "prompt", hint: "你在对话中提出协作后，由主会话自行拆解和派活", crew: ["blue"] },
  { mode: "auto", hint: "主会话认为需要时，可主动开启协作并派活", crew: ["blue", "green", "apricot"] },
  { mode: "off", hint: "禁止所有会话派活", crew: ["blue"], asleep: true },
];

const NETWORK_PROXY_OPTIONS = CLI_NETWORK_PROXY_MODES.map((mode) => ({ value: mode, label: CLI_NETWORK_PROXY_LABEL[mode] }));

const SUPPORTED_TEAM_ENGINES: readonly CliEngine[] = ["claude", "codex", "agy", "pi"];

const SCRIPT_PLACEHOLDER = [
  "用自然语言描述协作规则，主会话开启协作时注入提示词，例如：",
  "- 主会话只负责规划、派发与审查闭环，不直接改业务代码",
  "- 实现用 Claude，独立审查用 Codex（high 推理强度）",
  "- 前后端改动分别在独立 worktree 并行",
].join("\n");

export function TeamSettings({ active }: { active: boolean }) {
  const [settings, setSettings] = useState<CliTeamSettings>(DEFAULT_TEAM_SETTINGS);
  const [scriptDraft, setScriptDraft] = useState("");
  const [loaded, setLoaded] = useState(false);
  const [saving, setSaving] = useState(false);
  const [savingScript, setSavingScript] = useState(false);
  const [saved, setSaved] = useState(false);
  const [scriptSaved, setScriptSaved] = useState(false);
  const [error, setError] = useState("");
  const [scriptError, setScriptError] = useState("");
  const [workerHistoryOpen, setWorkerHistoryOpen] = useState(false);

  useEffect(() => {
    if (!active) return;
    let live = true;
    void fetchTeamSettings().then((next) => {
      if (!live) return;
      setSettings(next);
      setScriptDraft(next.script);
      setLoaded(true);
      setError("");
      setScriptError("");
    }).catch(() => {
      if (live) setLoaded(true);
    });
    return () => { live = false; };
  }, [active]);

  async function update(patch: Partial<CliTeamSettings>) {
    const isScript = patch.script !== undefined;
    const prev = settings;
    setSettings({ ...settings, ...patch });
    setSaving(true);
    if (isScript) {
      setSavingScript(true);
      setScriptSaved(false);
      setScriptError("");
    } else {
      setSaved(false);
      setError("");
    }
    try {
      const next = await saveTeamSettings(patch);
      setSettings(next);
      if (isScript) {
        setScriptDraft(next.script);
        setScriptSaved(true);
      } else {
        setSaved(true);
      }
    } catch (cause) {
      setSettings(prev);
      const message = userErrorText(cause, "保存失败");
      if (isScript) setScriptError(message);
      else setError(message);
    } finally {
      setSaving(false);
      if (isScript) setSavingScript(false);
    }
  }

  const normalizedDraft = scriptDraft.replace(/\r\n?/g, "\n").trim();
  const scriptDirty = normalizedDraft !== settings.script;

  return (
    <div className="team-settings">
      <div className="preferences-panel-heading">
        <h2>协作</h2>
      </div>

      <div className="pref-groups">
      <section className="pref-group" aria-label="派活方式">
        <div className="pref-group-head">
          <h3 className="pref-group-label">派活方式</h3>
          {saved ? <span className="preferences-saved"><Check size={13} />已保存</span> : null}
          {!loaded ? <span className="preferences-status">加载中…</span> : null}
        </div>
        <div className="pref-choices" role="radiogroup" aria-label="派活方式">
          {DISPATCH_OPTIONS.map(({ mode, hint, crew, asleep }) => (
            <button
              key={mode}
              type="button"
              role="radio"
              aria-checked={settings.dispatchMode === mode}
              className="pref-choice"
              disabled={saving}
              onClick={() => void update({ dispatchMode: mode })}
            >
              <span className="pref-choice-art" aria-hidden="true">
                {crew.map((id, index) => <AgentAvatar key={id} appearance={{ kind: "plush", id }} size={index ? 38 : 56}
                  state={asleep ? "offline" : "idle"} showBadge={false}/>)}
              </span>
              <strong>{TEAM_DISPATCH_MODE_LABEL[mode]}</strong>
              <small>{hint}</small>
            </button>
          ))}
        </div>
      </section>

      <section className="pref-group" aria-label="运行">
        <h3 className="pref-group-label">运行</h3>
        <div className="pref-card">
          <div className="pref-row">
            <div className="pref-copy"><strong>单个主会话工人上限</strong></div>
            <div className="pref-stepper" role="group" aria-label="单个主会话工人上限">
              <button type="button" aria-label="减少" disabled={saving || settings.maxWorkers <= 1}
                onClick={() => void update({ maxWorkers: settings.maxWorkers - 1 })}><Minus size={15}/></button>
              <output>{settings.maxWorkers}</output>
              <button type="button" aria-label="增加" disabled={saving || settings.maxWorkers >= MAX_TEAM_WORKERS}
                onClick={() => void update({ maxWorkers: settings.maxWorkers + 1 })}><Plus size={15}/></button>
            </div>
          </div>
          <div className="pref-row">
            <div className="pref-copy">
              <strong>询问模式下默认放行 nex 命令</strong>
              <small>仅放行单条 nex 命令，不含管道、重定向或拼接语句。</small>
            </div>
            <Switch
              aria-label="询问模式下默认放行 nex 命令"
              checked={settings.allowNexInAsk}
              disabled={saving}
              onChange={(event) => void update({ allowNexInAsk: event.target.checked })}
            />
          </div>
          <div className="pref-row pref-row-wrap">
            <div className="pref-copy"><strong>网络</strong></div>
            <SegmentedControl
              label="网络"
              options={NETWORK_PROXY_OPTIONS}
              value={settings.networkProxy}
              disabled={saving}
              onChange={(mode: CliNetworkProxyMode) => void update({ networkProxy: mode })}
            />
          </div>
          <button
            type="button"
            className="pref-row pref-row-link team-history-row"
            onClick={() => setWorkerHistoryOpen(true)}
          >
            <div className="pref-copy">
              <strong>{workerHistoryText("workerHistory.entry")}</strong>
            </div>
            <ChevronRight size={16} aria-hidden="true" />
          </button>
        </div>
      </section>

      <section className="pref-group" aria-label="协作脚本">
        <div className="pref-group-head">
          <h3 className="pref-group-label">协作脚本</h3>
          <div className="team-script-meta">
            {scriptSaved ? <span className="preferences-saved"><Check size={13} />已保存</span> : null}
            {scriptDraft.length > 0 ? <span className="preferences-status">{scriptDraft.length} / {MAX_TEAM_SCRIPT_CHARS}</span> : null}
          </div>
        </div>
        <label className="field team-script-field">
          <textarea
            className="team-script-input"
            aria-label="协作脚本"
            rows={6}
            maxLength={MAX_TEAM_SCRIPT_CHARS}
            spellCheck={false}
            placeholder={SCRIPT_PLACEHOLDER}
            value={scriptDraft}
            disabled={saving}
            onChange={(event) => {
              setScriptDraft(event.target.value);
              setScriptSaved(false);
            }}
          />
        </label>
        {scriptError ? <p className="preferences-notice" role="alert">{scriptError}</p> : null}
        <div className="preferences-actions">
          <button
            type="button"
            className="primary"
            disabled={saving || !scriptDirty}
            onClick={() => void update({ script: normalizedDraft })}
          >
            {savingScript ? "保存中…" : "保存脚本"}
          </button>
          {scriptDirty ? (
            <button
              type="button"
              disabled={saving}
              onClick={() => {
                setScriptDraft(settings.script);
                setScriptSaved(false);
                setScriptError("");
              }}
            >
              撤销修改
            </button>
          ) : null}
        </div>
      </section>

      <section className="pref-group" aria-label="可用 Agent">
        <h3 className="pref-group-label">可用 Agent</h3>
        <div className="pref-card">
          {SUPPORTED_TEAM_ENGINES.map((engine) => {
            const installed = settings.installedEngines.includes(engine);
            const enabled = settings.enabledEngines.includes(engine);
            return (
              <div key={engine} className="pref-row">
                <div className="team-engine-info">
                  <HarnessMark agentId={engine} size="sm" />
                  <strong>{AGENT_LABEL[engine]}</strong>
                  <span className="team-engine-installed">{installed ? "已安装" : "未检测到"}</span>
                </div>
                <Switch
                  aria-label={`允许派给 ${AGENT_LABEL[engine]}`}
                  checked={enabled}
                  disabled={saving || !installed}
                  onChange={(event) => {
                    const next = event.target.checked
                      ? [...new Set([...settings.enabledEngines, engine])]
                      : settings.enabledEngines.filter((entry) => entry !== engine);
                    void update({ enabledEngines: next });
                  }}
                />
              </div>
            );
          })}
        </div>
      </section>

      <section className="pref-group" aria-label="安全上限">
        <h3 className="pref-group-label">安全上限</h3>
        <dl className="pref-card">
          <div className="pref-row"><dt className="pref-copy"><strong>派活层级</strong></dt><dd className="pref-value">单层（工人不能再派活，可使用自身子代理）</dd></div>
          <div className="pref-row"><dt className="pref-copy"><strong>协作消息上限</strong></dt><dd className="pref-value">每小时 {settings.limits.mailPerHour} 条</dd></div>
          <div className="pref-row"><dt className="pref-copy"><strong>空闲自动暂停</strong></dt><dd className="pref-value">{settings.limits.idlePauseHours} 小时</dd></div>
          <div className="pref-row"><dt className="pref-copy"><strong>启动失败熔断</strong></dt><dd className="pref-value">同一任务连续失败 {settings.limits.circuitBreakerFailures} 次</dd></div>
        </dl>
        {error ? <p className="preferences-notice" role="alert">{error}</p> : null}
      </section>
      </div>
      <WorkerHistoryDialog
        open={workerHistoryOpen}
        onClose={() => setWorkerHistoryOpen(false)}
      />
    </div>
  );
}
