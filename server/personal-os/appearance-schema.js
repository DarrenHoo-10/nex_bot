import { defaultAppearance } from "../../shared/personal-appearance.ts";
export const appearanceSchema = `CREATE TABLE bot_appearance (
  bot_id TEXT PRIMARY KEY REFERENCES bots(id),
  appearance_json TEXT NOT NULL,
  version INTEGER NOT NULL DEFAULT 1
);`;
// Migration 92 only. Preserve the former color or silhouette where possible.
const replacements = new Map([
    ["teal", "green"], ["ink", "slate"], ["blue", "blue"], ["clay", "apricot"], ["plum", "iris"],
    ["blue-maid", "blue"], ["orange-flower", "apricot"], ["white-dragon", "green"], ["purple-cat", "iris"], ["gold-bat", "apricot"],
    ["cat", "iris"], ["bear", "apricot"], ["fox", "apricot"], ["rabbit", "petal"], ["panda", "slate"],
    ["penguin", "slate"], ["sprout", "green"], ["frog", "green"], ["robot", "blue"], ["secretary-01", "blue"],
]);
export function migratePlushAvatars(store) {
    const bots = store.all(`SELECT b.id, a.appearance_json FROM bots b LEFT JOIN bot_appearance a ON a.bot_id=b.id
    WHERE b.status!='deleted' ORDER BY b.status='active' DESC, b.created_at, b.rowid`);
    // These optional columns are added by the Feishu module after Core schema setup.
    const canQueue = store.get(`SELECT count(*) AS n FROM pragma_table_info('personal_feishu_apps')
    WHERE name IN ('profile_revision','profile_status','bot_id')`)?.n === 3;
    for (const bot of bots) {
        const botId = String(bot.id);
        let replacement;
        if (bot.appearance_json != null) {
            let old;
            try {
                old = JSON.parse(String(bot.appearance_json));
            }
            catch {
                continue;
            }
            // Only rewrite known built-in families. Never touch uploads, even if their file is unavailable.
            if (!["companion", "portrait", "graphic", "q"].includes(old?.kind))
                continue;
            replacement = replacements.get(old.kind === "companion" ? old.color : old.id);
        }
        const look = replacement ? { kind: "plush", id: replacement } : defaultAppearance(botId, String(bots[0].id));
        store.run(`INSERT INTO bot_appearance(bot_id,appearance_json,version) VALUES(?,?,1)
      ON CONFLICT(bot_id) DO UPDATE SET appearance_json=excluded.appearance_json,version=version+1`, botId, JSON.stringify(look));
        if (canQueue)
            store.run("UPDATE personal_feishu_apps SET profile_revision=profile_revision+1,profile_status='pending' WHERE bot_id=?", botId);
    }
}
