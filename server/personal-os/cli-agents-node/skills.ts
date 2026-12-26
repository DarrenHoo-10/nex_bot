import { open, readdir, readFile, stat } from "node:fs/promises";
import path from "node:path";
import { parse } from "yaml";
import { SKILL_LIMIT, skillCommandName, type SkillOption } from "../../../shared/cli-agents.ts";

async function settings(file: string) {
  try { return JSON.parse(await readFile(file, "utf8")); }
  catch { return {}; }
}

/** Only names and frontmatter descriptions cross the device link. */
async function skillRow(file: string, namespace: string, command?: string): Promise<SkillOption | undefined> {
  try {
    if (!(await stat(file)).isFile()) return;
    const handle = await open(file, "r");
    let header: string;
    try {
      const buffer = Buffer.alloc(8192);
      const { bytesRead } = await handle.read(buffer, 0, buffer.length, 0);
      header = buffer.toString("utf8", 0, bytesRead).replace(/^\uFEFF/, "");
    } finally { await handle.close(); }
    const match = /^---\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)/.exec(header);
    const fields = match ? parse(match[1]) : {};
    if (fields?.["user-invocable"] === false) return;
    const name = namespace + (command ?? (typeof fields?.name === "string" && fields.name ? fields.name : path.basename(path.dirname(file))));
    if (name.length > 128 || !skillCommandName.test(name)) return;
    return { name, description: typeof fields?.description === "string" ? fields.description.trim().slice(0, 300) : "" };
  } catch { return; }
}

// Command names come from Markdown filenames. Never send the command body or
// follow directory links when walking nested command folders.
async function readCommands(root: string, namespace: string, commands: Map<string, SkillOption>) {
  const dirs = [root];
  for (let i = 0; i < dirs.length && commands.size < SKILL_LIMIT; i++) {
    const dir = dirs[i];
    for (const entry of await readdir(dir, { withFileTypes: true }).catch(() => [])) {
      const file = path.join(dir, entry.name);
      if (entry.isDirectory() && dirs.length < SKILL_LIMIT) dirs.push(file);
      if (!entry.isFile() || !entry.name.endsWith(".md")) continue;
      const row = await skillRow(file, namespace, entry.name.slice(0, -3));
      if (row && !commands.has(row.name)) commands.set(row.name, row);
      if (commands.size >= SKILL_LIMIT) return;
    }
  }
}

export async function claudeSkills(configDir: string, cwd: string, includeCommands = false) {
  const roots = new Map<string, string>();
  const parents: string[] = [];
  for (let dir = path.resolve(cwd); ; dir = path.dirname(dir)) {
    roots.set(path.join(dir, ".claude", "skills"), "");
    parents.push(dir);
    if (dir === path.dirname(dir)) break;
  }
  roots.set(path.join(configDir, "skills"), "");

  // Plugin skills use /plugin:skill. Scope project installs and respect local overrides.
  const installed = await settings(path.join(configDir, "plugins", "installed_plugins.json"));
  if (installed?.plugins) {
    const enabled = { ...(await settings(path.join(configDir, "settings.json")))?.enabledPlugins };
    for (const dir of [...parents].reverse()) {
      for (const file of ["settings.json", "settings.local.json"]) {
        Object.assign(enabled, (await settings(path.join(dir, ".claude", file)))?.enabledPlugins);
      }
    }
    for (const [id, entries] of Object.entries(installed.plugins)) {
      if (!enabled[id] || !Array.isArray(entries)) continue;
      const entry = entries.find(e => typeof e?.projectPath === "string" && parents.includes(path.resolve(e.projectPath))) ??
        entries.find(e => e && !e.projectPath);
      if (typeof entry?.installPath === "string") roots.set(path.join(entry.installPath, "skills"), id.split("@")[0] + ":");
    }
  }
  const commands = new Map<string, SkillOption>();
  const skills = new Map<string, SkillOption>();
  for (const [root, namespace] of roots) {
    if (includeCommands) await readCommands(path.join(path.dirname(root), "commands"), namespace, commands);
    if (skills.size >= SKILL_LIMIT) continue;
    const entries = await readdir(root, { withFileTypes: true }).catch(() => []);
    for (const entry of entries) {
      if (!entry.isDirectory() && !entry.isSymbolicLink()) continue;
      const row = await skillRow(path.join(root, entry.name, "SKILL.md"), namespace);
      if (row && !skills.has(row.name)) skills.set(row.name, row);
      if (skills.size === SKILL_LIMIT) break;
    }
  }
  for (const name of skills.keys()) commands.delete(name);
  return {
    skills: [...skills.values()].sort((a, b) => a.name.localeCompare(b.name)),
    ...(commands.size && { commands: [...commands.values()] }),
  };
}

export async function piSkills(dir: string, cwd: string) {
  const skills = new Map<string, SkillOption>(), commands = new Map<string, SkillOption>();
  for (const base of [path.join(cwd, ".pi"), path.join(cwd, ".agents"), dir]) {
    await readCommands(path.join(base, "prompts"), "", commands);
    const root = path.join(base, "skills");
    for (const entry of await readdir(root, { withFileTypes: true }).catch(() => [])) {
      if (skills.size >= SKILL_LIMIT) break;
      if (!entry.isDirectory() && !entry.isSymbolicLink()) continue;
      const row = await skillRow(path.join(root, entry.name, "SKILL.md"), "skill:");
      if (row && !skills.has(row.name)) skills.set(row.name, row);
    }
  }
  return { skills: [...skills.values()], commands: [...commands.values()] };
}
