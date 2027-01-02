import { useEffect, useState } from "react";
import { LocateFixed } from "lucide-react";
import { Select, Switch } from "../ui";
import { SegmentedControl } from "../ui/motion";
import type { FloatPreferences, FloatSettingsBridge } from "./float-bridge";
import { accountTitle, useFloatUsage } from "./float-usage";

export function FloatSettings({ bridge }: { bridge: FloatSettingsBridge }) {
  const [prefs, setPrefs] = useState<FloatPreferences>();
  const [error, setError] = useState("");
  const { accounts, account } = useFloatUsage(prefs, !!prefs?.enabled, true);
  useEffect(() => {
    let current = true;
    const unsubscribe = bridge.listen(value => { current = false; setPrefs(value); setError(""); });
    void bridge.read().then(value => { if (current) setPrefs(value); }, () => {
      if (current) setError("无法读取悬浮窗设置");
    });
    return () => { current = false; unsubscribe(); };
  }, [bridge]);
  const update = (patch: Parameters<FloatSettingsBridge["update"]>[0]) => {
    void bridge.update(patch).then(value => { setPrefs(value); setError(""); }, () => setError("悬浮窗设置保存失败"));
  };
  const disabled = !prefs?.enabled;
  const showUsage = !!prefs?.usage;
  const toggle = (key: "enabled" | "usage" | "snap", label: string) => (
    <div className="pref-row">
      <div className="pref-copy"><strong>{label}</strong>{key === "enabled" && <small>主窗口收起时显示</small>}</div>
      <Switch aria-label={label} checked={!!prefs?.[key]} disabled={!prefs || (key !== "enabled" && disabled)}
        onChange={event => update({ [key]: event.target.checked })}/>
    </div>
  );
  return <section className="pref-group">
    <h3 className="pref-group-label">悬浮窗</h3>
    <div className="pref-card">
      {toggle("enabled", "启用悬浮窗")}
      {toggle("snap", "贴边吸附")}
      {toggle("usage", "显示用量环")}
      {prefs && showUsage && <>
        <div className="pref-row pref-row-wrap">
          <div className="pref-copy"><strong>Token 统计范围</strong></div>
          <SegmentedControl label="Token 统计范围" value={prefs.scope} disabled={disabled}
            options={[{ value: "local", label: "本机" }, { value: "all", label: "全部设备" }]}
            onChange={scope => update({ scope })}/>
        </div>
        <div className="pref-row">
          <div className="pref-copy"><strong>额度账号</strong></div>
          <Select aria-label="额度账号" value={prefs.account} disabled={disabled}
            placeholder="请选择额度账号" onChange={value => update({ account: value })}
            options={[
              { value: "", label: !prefs.account && account ? `自动 · ${accountTitle(account)}` : "自动选择" },
              ...accounts.map(item => ({ value: item.id, label: accountTitle(item) })),
            ]}/>
        </div>
        <div className="pref-row pref-row-wrap">
          <div className="pref-copy"><strong>外圈显示</strong></div>
          <SegmentedControl label="外圈显示" value={prefs.period} disabled={disabled}
            options={[{ value: "week", label: "每周" }, { value: "fiveHour", label: "5 小时" }]}
            onChange={period => update({ period })}/>
        </div>
      </>}
      <button type="button" className="pref-row pref-row-link" disabled={!prefs} onClick={() => update({ resetPosition: true })}>
        恢复悬浮窗位置<LocateFixed size={16}/>
      </button>
    </div>
    {error && <small role="alert">{error}</small>}
  </section>;
}
