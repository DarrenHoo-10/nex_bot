import { useState } from "react";
import { X } from "lucide-react";
import { Select } from "./ui";

interface Field { name: string; label: string; value?: string; required?: boolean; multiline?: boolean; hint?: string; choices?: Array<{ value: string; label: string }> }
export function Editor({ title, fields, onClose, onSubmit }: { title: string; fields: Field[]; onClose: () => void; onSubmit: (data: Record<string, string>) => Promise<unknown> }) {
  const [pending, setPending] = useState(false);
  return <><div className="modal-heading"><h2>{title}</h2><button onClick={onClose} aria-label="关闭"><X size={18}/></button></div><form onSubmit={(e) => { e.preventDefault(); const data = Object.fromEntries(new FormData(e.currentTarget)) as Record<string, string>; setPending(true); void onSubmit(data).finally(() => setPending(false)); }}>{fields.map((field, index) => <label className="field" key={field.name}>{field.label}{field.choices ? <Select name={field.name} defaultValue={field.value} required={field.required} options={field.choices}/> : field.multiline ? <textarea name={field.name} required={field.required} defaultValue={field.value} rows={6}/> : <input autoFocus={index === 0} name={field.name} required={field.required} defaultValue={field.value}/>} {field.hint ? <small>{field.hint}</small> : null}</label>)}<div className="actions"><button className="primary" disabled={pending}>保存</button><button type="button" onClick={onClose}>取消</button></div></form></>;
}
export function Confirm({ title, detail, onClose, onConfirm }: { title: string; detail: string; onClose: () => void; onConfirm: () => Promise<unknown> }) {
  return <><h2>{title}</h2><p>{detail}</p><div className="actions"><button className="danger" onClick={() => void onConfirm()}>确认</button><button autoFocus onClick={onClose}>取消</button></div></>;
}

export type SettingsCategory = "general" | "account" | "model" | "library" | "secrets" | "connectors" | "devices" | "agyRotate" | "team" | "stats" | "about";
export const SETTINGS_CATEGORY_LABELS: Record<SettingsCategory, string> = {
  general: "通用",
  account: "账号与登录设备",
  model: "模型",
  library: "知识库",
  secrets: "密钥",
  connectors: "连接器",
  devices: "设备",
  agyRotate: "AGY 账号池",
  team: "协作",
  stats: "用量统计",
  about: "关于",
};
