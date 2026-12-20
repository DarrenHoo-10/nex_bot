import { useState } from "react";
import { resolveModelStatus, str, type State } from "../api";
import type { SettingsCategory } from "../panels";
import "./onboarding.css";

const HIDDEN_KEY = "nexbot.onboarding.hidden";

interface Step { id: string; title: string; detail: string; action: string; done: boolean; optional?: boolean; run(): void }

function readHidden() {
  try { return localStorage.getItem(HIDDEN_KEY) === "1"; } catch { return false; }
}

/** First-run checklist under an empty Bot conversation. Hidden once every step is done or dismissed on this device. */
export function OnboardingChecklist({ state, botId, onSettings, onWrite }: {
  state: State;
  botId?: string;
  onSettings(category: SettingsCategory): void;
  onWrite(): void;
}) {
  const [hidden, setHidden] = useState(readHidden);
  const steps: Step[] = [
    { id: "model", title: "连接模型", detail: "选一个模型服务并填好密钥，助手才能回复。", action: "去连接",
      done: resolveModelStatus(state, botId).ready, run: () => onSettings("model") },
    { id: "first", title: "和它说第一句话", detail: "随便问一个问题，或者让它记住你的偏好。", action: "写一句",
      done: state.bots.some((bot) => Number(bot.last_message_at) > 0 || !!str(bot.last_message)), run: onWrite },
    { id: "computer", title: "接入电脑", optional: true, detail: "装上客户端，电脑上的 Claude Code、Codex 会话会出现在 Agent 页。", action: "去接入",
      done: state.devices.some((device) => device.kind === "computer"), run: () => onSettings("devices") },
    { id: "feishu", title: "连接飞书", optional: true, detail: "在飞书里也能找到你的助手。", action: "去连接",
      done: (state.feishu?.apps.length ?? 0) > 0, run: () => onSettings("connectors") },
  ];
  const remaining = steps.filter((step) => !step.done).length;
  if (hidden || !remaining) return null;
  const dismiss = () => {
    try { localStorage.setItem(HIDDEN_KEY, "1"); } catch { /* private mode: hide for this session */ }
    setHidden(true);
  };
  return <section className="onboarding" aria-labelledby="onboarding-title">
    <header>
      <h2 id="onboarding-title">开始使用</h2>
      <small>已完成 {steps.length - remaining}/{steps.length}</small>
      <button type="button" className="onboarding-dismiss" onClick={dismiss}>不再显示</button>
    </header>
    <ol>
      {/* Finished steps leave the list so the welcome stays within one screen. */}
      {steps.filter((step) => !step.done).map((step) => <li key={step.id}>
        <span className="onboarding-mark" aria-hidden="true"/>
        <span className="onboarding-copy">
          <strong>{step.title}{step.optional ? <em>可选</em> : null}</strong>
          <span>{step.detail}</span>
        </span>
        <button type="button" className="onboarding-action" onClick={step.run}>{step.action}</button>
      </li>)}
    </ol>
  </section>;
}
