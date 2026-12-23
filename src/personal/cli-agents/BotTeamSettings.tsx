// Who a Bot puts on work that takes several Agents: one row per role, saved as it changes.
import { useState } from "react";
import { Plus, X } from "lucide-react";
import { BOT_TEAM_ROLE_NAMES, BOT_TEAM_ROLES_MAX, type BotTeamRole } from "../../../shared/bot-collaboration";
import { hasCliFeature, type CliEngine } from "../../../shared/cli-agents";
import { SUPPORTED_TEAM_ENGINES } from "../../../shared/cli-dispatch";
import { userErrorText } from "../../lib/http-errors";
import { Select } from "../ui";
import { saveBotTeam } from "./api";
import { CliModelMenu } from "./CliModelMenu";
import { broadcast, pickCatalogDevice, useDispatchDefaultsState } from "./DispatchDefaultsSettings";
import { ENGINE_LABEL } from "./session-model";
import { HarnessMark } from "./tokendance/HarnessMark";

const USUAL: Record<string, CliEngine> = { 把关: "claude", 实现: "agy", 审查: "codex" };
const LABEL = { ...ENGINE_LABEL, agy: "AGY" };
const usualTeam = (): BotTeamRole[] => BOT_TEAM_ROLE_NAMES.map((role) => ({ role, engine: USUAL[role], model: "", effort: "" }));

export function BotTeamSettings({ botId, active }: { botId: string; active: boolean }) {
  const { defaults, setDefaults, devices, loaded } = useDispatchDefaultsState(active);
  const [busy, setBusy] = useState(false), [error, setError] = useState("");
  const [adding, setAdding] = useState<string>();
  const own = defaults.bots[botId]?.team, team = own?.length ? own : defaults.global.team ?? [];

  const save = async (next: BotTeamRole[]) => {
    const previous = defaults;
    setDefaults({ ...defaults, bots: { ...defaults.bots, [botId]: { primary: defaults.bots[botId]?.primary ?? { deviceId: null, engine: null, model: "", effort: "" }, fallback: defaults.bots[botId]?.fallback ?? null, team: next } } });
    setBusy(true);
    setError("");
    try {
      const saved = await saveBotTeam(botId, next);
      setDefaults(saved);
      broadcast(saved);
    } catch (failure) {
      setDefaults(previous);
      setError(userErrorText(failure, "保存失败"));
    } finally { setBusy(false); }
  };
  const change = (index: number, patch: Partial<BotTeamRole>) => void save(team.map((member, at) => at === index ? { ...member, ...patch } : member));
  const add = () => {
    const role = adding?.trim() ?? "";
    setAdding(undefined);
    if (!role) return;
    if (team.some((member) => member.role === role)) { setError(`已经有「${role}」了`); return; }
    void save([...team, { role, engine: USUAL[role] ?? "claude", model: "", effort: "" }]);
  };

  if (!loaded) return null;
  const problem = error ? <p role="alert" className="model-error">{error}</p> : null;
  if (!team.length) return <div className="dd-team"><button type="button" className="text-button dd-team-start" disabled={busy} onClick={() => void save(usualTeam())}><Plus size={14}/>设置分工</button>{problem}</div>;
  return <div className="dd-team">
    {team.map((member, index) => {
      const device = pickCatalogDevice(devices, null, member.engine);
      return <div className="dd-team-row" key={member.role}>
        <HarnessMark agentId={member.engine} size="md"/>
        <div>
          <span>
            <strong>{member.role}</strong>
            <Select aria-label={`${member.role}用哪个 Agent`} value={member.engine} disabled={busy}
              options={SUPPORTED_TEAM_ENGINES.map((engine) => ({ value: engine, label: LABEL[engine] }))}
              onChange={(engine) => { if (engine !== member.engine) change(index, { engine: engine as CliEngine, model: "", effort: "" }); }}/>
          </span>
          <CliModelMenu deviceId={device?.id ?? ""} engine={member.engine} live={Boolean(device?.cliAgents && hasCliFeature(device.cliAgents, "models"))}
            choice={{ model: member.model, effort: member.effort }} disabled={busy} triggerClassName="model-picker-trigger"
            onChange={(choice) => change(index, choice)}/>
        </div>
        <button type="button" className="icon-button" aria-label={`移除${member.role}`} disabled={busy} onClick={() => void save(team.filter((_, at) => at !== index))}><X size={15}/></button>
      </div>;
    })}
    {adding !== undefined
      ? <input autoFocus value={adding} maxLength={12} aria-label="角色名称" placeholder="角色名称，如 测试" onChange={(event) => setAdding(event.target.value)} onBlur={add}
          onKeyDown={(event) => { if (event.nativeEvent.isComposing) return; if (event.key === "Enter") event.currentTarget.blur(); if (event.key === "Escape") { event.stopPropagation(); setAdding(undefined); } }}/>
      : team.length < BOT_TEAM_ROLES_MAX ? <button type="button" className="text-button" disabled={busy} onClick={() => setAdding("")}><Plus size={14}/>加一个角色</button> : null}
    {problem}
  </div>;
}
