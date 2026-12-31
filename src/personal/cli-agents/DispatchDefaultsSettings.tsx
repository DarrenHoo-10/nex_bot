// Bot-initiated NexAgent (`cli.start`) default dispatch settings:
// - Compact entry row in Settings → Model → 常用模型 (global fallback)
// - Compact card in Bot inspector → 设置 (per-Bot override)
// - Shared detail modal with default device, Harness, model, effort and optional fallback.
import { useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Check, ChevronRight, Terminal, X } from "lucide-react";
import {
  CLI_EFFORTS,
  CLI_ENGINES,
  hasCliFeature,
  type CliDeviceView,
  type CliEngine,
} from "../../../shared/cli-agents";
import {
  emptyDispatchConfig,
  emptyDispatchDefaults,
  isDispatchConfigEmpty,
  isDispatchTargetEmpty,
  type CliDispatchConfig,
  type CliDispatchDefaults,
  type CliDispatchTarget,
} from "../../../shared/cli-dispatch";
import { userErrorText } from "../../lib/http-errors";
import { useManagedDevices } from "../managed-devices";
import { Select } from "../ui";
import { SegmentedControl } from "../ui/motion";
import {
  fetchDispatchDefaults,
  fetchSnapshot,
  saveBotDispatchDefaults,
  saveGlobalDispatchDefaults,
} from "./api";
import { CliModelMenu, EFFORT_LABEL, useModelCatalog, type LaunchChoice } from "./CliModelMenu";
import { mergeCliDevices } from "./device-directory";
import { ENGINE_LABEL } from "./session-model";
import { HarnessMark } from "./tokendance/HarnessMark";
import "./dispatch-defaults.css";

const SYNC_EVENT = "nex-dispatch-defaults";
const MODE_OPTIONS = [
  { value: "inherit", label: "跟随全局" },
  { value: "custom", label: "自定义" },
] as const;

type SaveState = "idle" | "saving" | "saved";

export function broadcast(next: CliDispatchDefaults) {
  window.dispatchEvent(new CustomEvent<CliDispatchDefaults>(SYNC_EVENT, { detail: next }));
}

export function useDispatchDefaultsState(active: boolean) {
  const [defaults, setDefaults] = useState<CliDispatchDefaults>(emptyDispatchDefaults);
  const [devices, setDevices] = useState<readonly CliDeviceView[]>([]);
  const [loaded, setLoaded] = useState(false);

  useEffect(() => {
    const onSync = (event: Event) => {
      const detail = (event as CustomEvent<CliDispatchDefaults>).detail;
      if (detail) { setDefaults(detail); setLoaded(true); }
    };
    window.addEventListener(SYNC_EVENT, onSync);
    return () => window.removeEventListener(SYNC_EVENT, onSync);
  }, []);

  useEffect(() => {
    if (!active) return;
    let alive = true;
    void fetchDispatchDefaults().then((next) => {
      if (!alive) return;
      setDefaults(next);
      setLoaded(true);
    }).catch(() => {
      if (alive) setLoaded(true);
    });
    const controller = new AbortController();
    void fetchSnapshot(controller.signal).then((snapshot) => {
      if (alive) setDevices(snapshot.devices);
    }).catch(() => { /* Managed computers remain selectable without a live CLI catalog. */ });
    return () => { alive = false; controller.abort(); };
  }, [active]);

  return { defaults, setDefaults, devices, loaded };
}

function useDispatchEditor(active: boolean, open: boolean) {
  const { devices: cli, ...settings } = useDispatchDefaultsState(active);
  const managed = useManagedDevices(active, open ? "editor" : "summary");
  const devices = useMemo(() => mergeCliDevices(cli, managed, "dispatch"), [cli, managed]);
  return { ...settings, devices };
}

function useSaveFlash() {
  const [saveState, setSaveState] = useState<SaveState>("idle");
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(() => () => { if (timer.current) clearTimeout(timer.current); }, []);
  const begin = () => { if (timer.current) clearTimeout(timer.current); setSaveState("saving"); };
  const done = () => {
    setSaveState("saved");
    if (timer.current) clearTimeout(timer.current);
    timer.current = setTimeout(() => setSaveState("idle"), 1600);
  };
  const fail = () => { if (timer.current) clearTimeout(timer.current); setSaveState("idle"); };
  return { saveState, begin, done, fail };
}

export function pickCatalogDevice(
  devices: readonly CliDeviceView[],
  deviceId: string | null,
  engine: CliEngine,
): CliDeviceView | undefined {
  if (deviceId) {
    const exact = devices.find((device) => device.id === deviceId);
    return exact && exact.online && exact.cliAgents?.engines?.includes(engine) ? exact : undefined;
  }
  return devices.find((device) => device.online && device.cliAgents?.engines?.includes(engine) && hasCliFeature(device.cliAgents, "models"))
    ?? devices.find((device) => device.online && device.cliAgents?.engines?.includes(engine));
}

function deviceLabel(devices: readonly CliDeviceView[], deviceId: string | null): string {
  if (!deviceId) return "";
  return devices.find((device) => device.id === deviceId)?.name || "设备不可用";
}

function targetSummary(target: CliDispatchTarget | null | undefined, devices: readonly CliDeviceView[]): string {
  if (!target || (!target.deviceId && !target.engine)) return "未设置";
  const parts: string[] = [];
  if (target.deviceId) parts.push(deviceLabel(devices, target.deviceId));
  if (target.engine) parts.push(ENGINE_LABEL[target.engine]);
  if (target.model) parts.push(target.model);
  if (target.effort) parts.push(EFFORT_LABEL[target.effort] ?? target.effort);
  return parts.join(" · ");
}

function TargetEditor({
  target,
  devices,
  allowAutoEngine,
  deviceAutoLabel,
  disabled,
  onChange,
}: {
  target: CliDispatchTarget;
  devices: readonly CliDeviceView[];
  allowAutoEngine: boolean;
  deviceAutoLabel: string;
  disabled: boolean;
  onChange: (next: CliDispatchTarget) => void;
}) {
  const chosenDevice = target.deviceId ? devices.find((device) => device.id === target.deviceId) : undefined;
  const catalogDevice = target.engine ? pickCatalogDevice(devices, target.deviceId, target.engine) : undefined;
  const live = Boolean(catalogDevice?.cliAgents && hasCliFeature(catalogDevice.cliAgents, "models"));
  const { catalog } = useModelCatalog(catalogDevice?.id ?? "", target.engine ?? "claude", live, target.engine !== null);

  const efforts = useMemo(() => {
    if (!target.engine) return [];
    const found = target.model ? catalog.models.find((item) => item.id === target.model) : undefined;
    if (found && Array.isArray(found.efforts)) return found.efforts;
    if (target.engine === "pi" || target.engine === "zcode" || target.engine === "agy") return found?.efforts ?? [];
    return [...(CLI_EFFORTS[target.engine] ?? [])];
  }, [catalog.models, target.engine, target.model]);

  const deviceOptions = useMemo(() => {
    return [
      { value: "", label: deviceAutoLabel },
      ...devices.map((device) => {
        const suffix = device.online
          ? (device.cliAgents?.engines?.length ? device.cliAgents.engines.join("/") : "在线")
          : device.wakeable ? "休眠" : "离线";
        return { value: device.id, label: `${device.name}（${suffix}）` };
      }),
    ];
  }, [deviceAutoLabel, devices]);

  const note = live || catalog.models.length > 0
    ? undefined
    : (chosenDevice && !chosenDevice.online ? `${chosenDevice.name} 当前离线` : "无在线设备，连上电脑后可选模型");

  const effortOptions = useMemo(
    () => [{ value: "", label: "默认" }, ...efforts.map((level) => ({ value: level, label: EFFORT_LABEL[level] ?? level }))],
    [efforts],
  );

  const handleModelChange = (next: LaunchChoice) => {
    if (!target.engine) return;
    const found = next.model ? catalog.models.find((item) => item.id === next.model) : undefined;
    const allowed = found && Array.isArray(found.efforts)
      ? found.efforts
      : (target.engine === "pi" || target.engine === "zcode" || target.engine === "agy" ? [] : [...(CLI_EFFORTS[target.engine] ?? [])]);
    const validEffort = next.effort && allowed.includes(next.effort) ? next.effort : "";
    onChange({ ...target, model: next.model, effort: validEffort });
  };

  return (
    <div className="dd-stack">
      <div className="dd-field">
        <span className="dd-label">默认设备</span>
        <Select
          aria-label="默认设备"
          value={target.deviceId ?? ""}
          placeholder="设备不可用"
          options={deviceOptions}
          disabled={disabled}
          onChange={(value) => onChange({ ...target, deviceId: value || null })}
        />
      </div>

      <div className="dd-field">
        <span className="dd-label">Harness</span>
        <div className="dd-harness-row" role="radiogroup" aria-label="Harness">
          {allowAutoEngine ? (
            <button
              type="button"
              role="radio"
              className="dd-harness-btn"
              aria-checked={target.engine === null}
              disabled={disabled}
              onClick={() => {
                if (target.engine !== null) onChange({ ...target, engine: null, model: "", effort: "" });
              }}
            >
              <span>自动</span>
            </button>
          ) : null}
          {CLI_ENGINES.map((engine) => {
            const missing = Boolean(chosenDevice?.cliAgents?.engines && !chosenDevice.cliAgents.engines.includes(engine));
            return (
              <button
                key={engine}
                type="button"
                role="radio"
                className="dd-harness-btn"
                aria-checked={target.engine === engine}
                disabled={disabled}
                onClick={() => {
                  if (target.engine !== engine) onChange({ ...target, engine, model: "", effort: "" });
                }}
              >
                <HarnessMark agentId={engine} size="sm" />
                <span>{ENGINE_LABEL[engine]}</span>
                {missing ? <span className="dd-missing-tag">未装</span> : null}
              </button>
            );
          })}
        </div>
      </div>

      {target.engine ? (
        <>
          <div className="dd-field">
            <span className="dd-label">模型</span>
            <div className="model-service-actions dd-model-row">
              <CliModelMenu
                deviceId={catalogDevice?.id ?? ""}
                engine={target.engine}
                live={live}
                choice={{ model: target.model, effort: target.effort }}
                onChange={handleModelChange}
                disabled={disabled}
                note={note}
                triggerClassName="model-picker-trigger dd-model-trigger"
              />
              {target.model ? (
                <button
                  type="button"
                  className="model-clear"
                  title="清除模型"
                  aria-label="清除模型"
                  disabled={disabled}
                  onClick={() => onChange({ ...target, model: "" })}
                >
                  <X size={15} />
                </button>
              ) : null}
            </div>
          </div>

          <div className="dd-field">
            <span className="dd-label">思考强度</span>
            <div className="dd-effort-seg" role="radiogroup" aria-label="思考强度">
              {effortOptions.map((option) => (
                <button
                  key={option.value || "__default__"}
                  type="button"
                  role="radio"
                  aria-checked={(efforts.includes(target.effort) ? target.effort : "") === option.value}
                  disabled={disabled || (efforts.length === 0 && option.value !== "")}
                  onClick={() => onChange({ ...target, effort: option.value })}
                >
                  {option.label}
                </button>
              ))}
            </div>
          </div>
        </>
      ) : null}
    </div>
  );
}

function DispatchDefaultsModal({
  title,
  isGlobal,
  config,
  devices,
  saveState,
  error,
  onSave,
  onReset,
  onClose,
}: {
  title: string;
  isGlobal: boolean;
  config: CliDispatchConfig;
  devices: readonly CliDeviceView[];
  saveState: SaveState;
  error: string;
  onSave: (next: CliDispatchConfig) => void;
  onReset: () => void;
  onClose: () => void;
}) {
  const busy = saveState === "saving";
  const hasFallback = config.fallback !== null;

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      if (document.querySelector(".model-menu.na-model-menu, .nb-select-menu")) return;
      event.stopPropagation();
      onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  const portalRoot = typeof document !== "undefined"
    ? (document.querySelector(".nex-app-shell") ?? document.body)
    : null;
  if (!portalRoot) return null;

  return createPortal(
    <div
      className="dd-modal-backdrop"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div className="dd-modal" role="dialog" aria-modal="true" aria-label={title}>
        <div className="dd-modal-head">
          <div className="dd-modal-head-left">
            <h3>{title}</h3>
            {saveState === "saving" ? <span className="preferences-status">保存中…</span>
              : saveState === "saved" ? <span className="preferences-saved"><Check size={13} />已保存</span> : null}
          </div>
          <button type="button" className="icon-button" aria-label="关闭" onClick={onClose}>
            <X size={16} />
          </button>
        </div>

        <div className="dd-modal-body">
          <section className="dd-sec-box">
            <div className="dd-sec-head">
              <span className="dd-sec-title">首选</span>
              <span className="dd-sec-hint">仅新开会话生效</span>
            </div>
            <TargetEditor
              target={config.primary}
              devices={devices}
              allowAutoEngine={isGlobal}
              deviceAutoLabel="自动（由助手选择）"
              disabled={busy}
              onChange={(primary) => onSave({ ...config, primary })}
            />
          </section>

          <section className="dd-sec-box">
            <div className="dd-sec-head">
              <div>
                <span className="dd-sec-title">备选方案</span>
                <span className="dd-sec-hint dd-sec-sub">设备离线、未安装或启动失败时回退</span>
              </div>
              <label className="device-switch">
                <input
                  type="checkbox"
                  role="switch"
                  aria-label="启用备选方案"
                  checked={hasFallback}
                  disabled={busy}
                  onChange={(event) => {
                    if (event.target.checked) {
                      const alt: CliEngine = config.primary.engine === "codex" ? "claude" : "codex";
                      onSave({ ...config, fallback: { deviceId: null, engine: alt, model: "", effort: "" } });
                    } else {
                      onSave({ ...config, fallback: null });
                    }
                  }}
                />
              </label>
            </div>
            {config.fallback ? (
              <TargetEditor
                target={config.fallback}
                devices={devices}
                allowAutoEngine={false}
                deviceAutoLabel="跟随首选设备"
                disabled={busy}
                onChange={(fallback) => onSave({ ...config, fallback })}
              />
            ) : null}
          </section>

          {error ? <p role="alert" className="model-error">{error}</p> : null}
        </div>

        <div className="dd-modal-foot">
          <button type="button" className="text-button" disabled={busy} onClick={onReset}>
            {isGlobal ? "重置为空" : "恢复跟随全局"}
          </button>
          <button type="button" className="primary dd-done-btn" onClick={onClose}>
            完成
          </button>
        </div>
      </div>
    </div>,
    portalRoot,
  );
}

export function GlobalDispatchDefaults({ active, variant = "default" }: { active: boolean; variant?: "default" | "row" }) {
  const [open, setOpen] = useState(false);
  const { defaults, setDefaults, devices, loaded } = useDispatchEditor(active, open);
  const { saveState, begin, done, fail } = useSaveFlash();
  const [error, setError] = useState("");
  const current = defaults.global;
  const summary = loaded ? targetSummary(current.primary, devices) : "读取中…";
  const fallbackEngine = current.fallback?.engine ?? null;

  async function commit(next: CliDispatchConfig) {
    const prev = defaults;
    setDefaults({ ...defaults, global: next });
    setError("");
    begin();
    try {
      const saved = await saveGlobalDispatchDefaults(next);
      setDefaults(saved);
      broadcast(saved);
      done();
    } catch (cause) {
      setDefaults(prev);
      setError(userErrorText(cause, "保存失败"));
      fail();
    }
  }

  const modal = open ? (
    <DispatchDefaultsModal
      title="助手派发 NexAgent · 全局默认"
      isGlobal
      config={current}
      devices={devices}
      saveState={saveState}
      error={error}
      onSave={(next) => void commit(next)}
      onReset={() => void commit(emptyDispatchConfig())}
      onClose={() => setOpen(false)}
    />
  ) : null;

  if (variant === "row") {
    return (
      <>
        <button type="button" className="ms-row has-icon" onClick={() => setOpen(true)}>
          <span className="ms-row-left">
            <span className="ms-row-ico" aria-hidden="true"><Terminal size={15} /></span>
            <span className="ms-row-title">助手派发 NexAgent</span>
          </span>
          <span className="ms-row-right">
            <span className={`ms-row-val${summary === "未设置" || !loaded ? " is-empty" : ""}`}>{summary}</span>
            <ChevronRight size={15} className="ms-row-chev" aria-hidden="true" />
          </span>
        </button>
        {modal}
      </>
    );
  }

  return (
    <section className="preferences-section dd-global" aria-label="助手派发 NexAgent 默认">
      <button type="button" className="dd-entry-row" onClick={() => setOpen(true)}>
        <div className="dd-entry-left">
          <span className="dd-entry-icon" aria-hidden="true"><Terminal size={16} /></span>
          <div className="dd-entry-copy">
            <span className="dd-entry-title">助手派发 NexAgent</span>
            <span className="dd-entry-sub">
              {current.primary.engine ? <HarnessMark agentId={current.primary.engine} size="sm" /> : null}
              <span className="dd-entry-text">{summary}</span>
              {fallbackEngine ? <span className="dd-fb-tag">备选 {ENGINE_LABEL[fallbackEngine]}</span> : null}
            </span>
          </div>
        </div>
        <span className="dd-entry-action">
          <span>配置</span>
          <ChevronRight size={15} aria-hidden="true" />
        </span>
      </button>

      {modal}
    </section>
  );
}

export function BotDispatchDefaults({
  botId,
  active,
}: {
  botId: string;
  active: boolean;
  onOpenGlobalSettings?: () => void;
}) {
  const [modalScope, setModalScope] = useState<"bot" | "global" | null>(null);
  const { defaults, setDefaults, devices } = useDispatchEditor(active, modalScope !== null);
  const { saveState, begin, done, fail } = useSaveFlash();
  const [error, setError] = useState("");
  // A Bot that only sets its team still follows the global device and Harness.
  const saved = defaults.bots[botId];
  const override = saved && !(isDispatchTargetEmpty(saved.primary) && isDispatchTargetEmpty(saved.fallback)) ? saved : null;
  const isCustom = override !== null;
  const displayed = isCustom ? override : defaults.global;
  const summary = targetSummary(displayed.primary, devices);
  const fallbackSummary = displayed.fallback?.engine ? targetSummary(displayed.fallback, devices) : "";

  async function commitBot(next: CliDispatchConfig | null) {
    const prev = defaults;
    const bots = { ...defaults.bots };
    if (next && !isDispatchConfigEmpty(next)) bots[botId] = next;
    else delete bots[botId];
    setDefaults({ ...defaults, bots });
    setError("");
    begin();
    try {
      const stored = await saveBotDispatchDefaults(botId, next);
      setDefaults(stored);
      broadcast(stored);
      done();
    } catch (cause) {
      setDefaults(prev);
      setError(userErrorText(cause, "保存失败"));
      fail();
    }
  }

  async function commitGlobal(next: CliDispatchConfig) {
    const prev = defaults;
    setDefaults({ ...defaults, global: next });
    setError("");
    begin();
    try {
      const saved = await saveGlobalDispatchDefaults(next);
      setDefaults(saved);
      broadcast(saved);
      done();
    } catch (cause) {
      setDefaults(prev);
      setError(userErrorText(cause, "保存失败"));
      fail();
    }
  }

  return (
    <div className="dd-bot">
      <SegmentedControl<"inherit" | "custom">
        className="field-seg dd-mode-seg"
        label="NexAgent 派发方式"
        options={MODE_OPTIONS}
        value={isCustom ? "custom" : "inherit"}
        onChange={(mode) => {
          if (mode === "inherit" && isCustom) {
            void commitBot(null);
          } else if (mode === "custom" && !isCustom) {
            const seed: CliDispatchConfig = !isDispatchConfigEmpty(defaults.global)
              ? {
                primary: { ...defaults.global.primary, engine: defaults.global.primary.engine ?? "claude" },
                fallback: defaults.global.fallback ? { ...defaults.global.fallback } : null,
              }
              : { primary: { deviceId: null, engine: "claude", model: "", effort: "" }, fallback: null };
            void commitBot(seed);
            setModalScope("bot");
          }
        }}
      />

      <div className="dd-inherit-row">
        <div className="dd-inherit-copy">
          <span className={`dd-inherit-summary${summary === "未设置" ? " is-empty" : ""}`}>
            {displayed.primary.engine ? <HarnessMark agentId={displayed.primary.engine} size="sm" /> : null}
            <span>{summary}</span>
          </span>
          {fallbackSummary ? <span className="dd-inherit-sub">备选：{fallbackSummary}</span> : null}
        </div>
        <button
          type="button"
          className="text-button dd-jump"
          onClick={() => setModalScope(isCustom ? "bot" : "global")}
        >
          {isCustom ? "配置 ▸" : "去全局设置"}
        </button>
      </div>

      {modalScope === "bot" && override ? (
        <DispatchDefaultsModal
          title="NexAgent 派发 · 自定义"
          isGlobal={false}
          config={override}
          devices={devices}
          saveState={saveState}
          error={error}
          onSave={(next) => void commitBot(next)}
          onReset={() => {
            void commitBot(null);
            setModalScope(null);
          }}
          onClose={() => setModalScope(null)}
        />
      ) : null}

      {modalScope === "global" ? (
        <DispatchDefaultsModal
          title="助手派发 NexAgent · 全局默认"
          isGlobal
          config={defaults.global}
          devices={devices}
          saveState={saveState}
          error={error}
          onSave={(next) => void commitGlobal(next)}
          onReset={() => void commitGlobal(emptyDispatchConfig())}
          onClose={() => setModalScope(null)}
        />
      ) : null}
    </div>
  );
}
