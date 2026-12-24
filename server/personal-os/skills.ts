import { text, type CoreStore } from "./store.ts";
import { readFileSync } from "node:fs";
const catalog = [
  { id: "devices", title: "设备识别与授权", actions: ["device.inventory", "device.info"] },
  { id: "computer", title: "操作电脑窗口", actions: ["device.computer"] },
  { id: "memory", title: "记忆检索与维护", actions: ["memory.find", "memory.open", "memory.source", "memory.save", "memory.delete"] },
  { id: "collaboration", title: "联系其他 Agent", actions: ["agent.directory", "agent.delegate"] },
  { id: "routines", title: "定时与主动汇报", actions: ["routine.list", "routine.save"] },
  { id: "agent-reach", title: "全网调研与平台内容获取（Agent Reach：搜索、网页、小红书、Twitter、B站、Reddit、YouTube、GitHub 等）", actions: ["device.exec"] },
];
export function skillList() {
  return catalog.map(skill => ({ ...skill, version: 1, builtin: true }));
}
export function skillRead(skillId: string) {
  if (!catalog.some(skill => skill.id === skillId)) throw new Error("技能不存在");
  return { id: skillId, version: 1, content: readFileSync(new URL(`./skills/${skillId}/SKILL.md`, import.meta.url), "utf8") };
}

export function readBotSkill(store: CoreStore, botId: string, skillId: string) {
  const row = store.get("SELECT id,title,version,content FROM bot_skills WHERE bot_id=? AND id=?", botId, skillId);
  if (row) return { ...row, builtin: false, actions: [], content: String(row.content) };
  return skillRead(skillId);
}

export function listSkills(store: CoreStore, botId: string, args: Record<string, unknown>) {
  const { offset = 0, limit = 50 } = args;
  if (!Number.isSafeInteger(offset) || Number(offset) < 0 || !Number.isSafeInteger(limit) || Number(limit) < 1 || Number(limit) > 100)
    throw new Error("技能目录分页无效");
  const start = Number(offset), size = Number(limit);
  const builtin = skillList();
  const first = builtin.slice(start, start + size);
  const custom = store.all("SELECT id,title,version FROM bot_skills WHERE bot_id=? ORDER BY id LIMIT ? OFFSET ?",
    botId, size - first.length + 1, Math.max(0, start - builtin.length));
  const skills = [...first, ...custom.slice(0, size - first.length).map(row => ({
    id: String(row.id), title: String(row.title), version: Number(row.version), builtin: false, actions: [],
  }))];
  return { skills, nextOffset: start + size < builtin.length || first.length + custom.length > size ? start + size : null };
}

export function checkSkillVersion(store: CoreStore, botId: string, skillId: string, version: unknown) {
  if (catalog.some(skill => skill.id === skillId)) throw new Error("内置技能为只读");
  const current = store.get("SELECT version FROM bot_skills WHERE bot_id=? AND id=?", botId, skillId);
  if (!current) throw new Error("自定义技能不存在");
  if (!Number.isSafeInteger(version) || current.version !== version) throw new Error("技能版本不匹配，请重新读取后操作");
}

function skillContent(value: unknown) {
  if (typeof value !== "string" || !value.trim() || value.length > 20_000) throw new Error("技能正文须为 1 到 20000 字的文本");
  return value;
}

// The runtime commits the edit and its tool result in one transaction.
export function changeSkill(store: CoreStore, botId: string, skillId: string, args: Record<string, unknown>) {
  if (args.action === "skill.create") {
    if (args.skillId !== undefined) throw new Error("新技能 ID 由系统生成");
    const title = text(args.title, 120), content = skillContent(args.content);
    store.run("INSERT INTO bot_skills(id,bot_id,title,content) VALUES(?,?,?,?)", skillId, botId, title, content);
    return { id: skillId, title, version: 1, builtin: false };
  }
  const version = Number(args.expectedVersion);
  if (args.action === "skill.delete") {
    if (!store.run("DELETE FROM bot_skills WHERE bot_id=? AND id=? AND version=?", botId, skillId, version).changes)
      throw new Error("技能已变化，请重新读取");
    return { id: skillId, deleted: true };
  }
  if (args.action !== "skill.update") throw new Error("未知技能操作");
  const title = args.title === undefined ? null : text(args.title, 120);
  const content = args.content === undefined ? null : skillContent(args.content);
  if (title === null && content === null) throw new Error("请提供要修改的标题或正文");
  if (!store.run("UPDATE bot_skills SET title=COALESCE(?,title),content=COALESCE(?,content),version=version+1 WHERE bot_id=? AND id=? AND version=?",
    title, content, botId, skillId, version).changes) throw new Error("技能已变化，请重新读取");
  return { id: skillId, version: version + 1, builtin: false };
}
