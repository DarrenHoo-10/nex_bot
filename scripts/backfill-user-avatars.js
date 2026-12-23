// One-off release operation. Run against stopped, backed-up Core data, never on startup.
import { randomInt } from "node:crypto";
import { existsSync, lstatSync, readdirSync } from "node:fs";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { pathToFileURL } from "node:url";
import { parseArgs } from "node:util";
import { userPortraits } from "../shared/personal-appearance.ts";
export function backfillUserAvatars(dataDir, apply = false) {
    const files = [join(dataDir, "core.db")];
    const accounts = join(dataDir, "account-workspaces");
    if (existsSync(accounts)) {
        if (!lstatSync(accounts).isDirectory())
            throw new Error("工作区目录无效");
        for (const entry of readdirSync(accounts, { withFileTypes: true })) {
            if (!entry.isDirectory() || !/^[a-f0-9]{64}$/.test(entry.name))
                throw new Error("工作区目录无效");
            files.push(join(accounts, entry.name, "core.db"));
        }
    }
    // Inspect every database before the first write. Never create a missing database.
    const pending = files.filter(file => {
        if (!lstatSync(file).isFile())
            throw new Error("工作区数据库无效");
        const db = new DatabaseSync(file, { readOnly: true });
        try {
            return !db.prepare("SELECT version,value_json,updated_at FROM user_preferences WHERE key='user.avatar'").get();
        }
        finally {
            db.close();
        }
    });
    let assigned = 0;
    if (apply) {
        for (const file of pending) {
            const db = new DatabaseSync(file);
            try {
                const appearance = { kind: "preset", id: userPortraits[randomInt(userPortraits.length)].id };
                const result = db.prepare(`INSERT INTO user_preferences(key,value_json,version,updated_at)
          VALUES('user.avatar',?,0,?) ON CONFLICT(key) DO NOTHING`)
                    .run(JSON.stringify({ appearance }), Date.now());
                assigned += Number(result.changes);
            }
            finally {
                db.close();
            }
        }
    }
    return { dryRun: !apply, workspaces: files.length, missingBefore: pending.length, assigned };
}
if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    const { values } = parseArgs({ options: { "data-dir": { type: "string" }, apply: { type: "boolean" } } });
    if (!values["data-dir"]?.trim())
        throw new Error("需要指定 --data-dir <Core 数据目录>");
    console.log(JSON.stringify(backfillUserAvatars(resolve(values["data-dir"]), values.apply)));
}
