import { realpath, stat } from "node:fs/promises";
import path from "node:path";
import { DISPATCH_DONE_WHEN_MAX, isDispatchCheckItem } from "../../../shared/cli-dispatch.ts";
import { gitRunner } from "./device-git.ts";
import { resolveFilePath } from "./file-read.ts";
async function fileFailure(cwd, name) {
    try {
        const root = await realpath(cwd);
        const target = await realpath(resolveFilePath(name, root));
        const relative = path.relative(root, target);
        if (relative === ".." || relative.startsWith(".." + path.sep) || path.isAbsolute(relative))
            return "路径超出会话目录";
        return (await stat(target)).isFile() ? "" : "不是普通文件";
    }
    catch (error) {
        const code = error.code;
        return code === "ENOENT" || code === "ENOTDIR" ? "文件不存在" : null;
    }
}
/** The bridge supplies cwd from its own session. No check text is ever passed to git. */
export async function dispatchChecks(cwd, items, options = {}) {
    if (!path.isAbsolute(cwd) || !items.length || items.length > DISPATCH_DONE_WHEN_MAX || !items.every(isDispatchCheckItem)) {
        throw new Error("无效的自动检查");
    }
    let clean = "", pushed = "";
    if (items.includes("git:clean") || items.includes("git:pushed")) {
        const git = gitRunner({ ...options, env: { ...options.env, GIT_NO_LAZY_FETCH: "1" } });
        try {
            const status = await git(cwd, [
                "-c", "core.fsmonitor=false", "status", "--porcelain=v2", "--branch", "--no-ahead-behind",
                "--no-renames", "--untracked-files=normal", "--ignore-submodules=none",
            ]);
            if (/^[12u?!] /m.test(status))
                clean = "工作区有未提交改动";
            if (items.includes("git:pushed")) {
                if (!/^# branch\.upstream /m.test(status))
                    pushed = "当前分支没有上游分支";
                else {
                    const ahead = await git(cwd, ["rev-list", "--count", "@{upstream}..HEAD", "--"]).catch(() => "");
                    if (!/^\d+$/.test(ahead.trim()))
                        pushed = null;
                    else if (Number(ahead) > 0)
                        pushed = `有 ${ahead.trim()} 个未推送的提交`;
                }
            }
        }
        catch {
            clean = pushed = null;
        }
    }
    const checks = await Promise.all(items.map(async (item) => {
        const detail = item === "git:clean" ? clean : item === "git:pushed" ? pushed : await fileFailure(cwd, item.slice(5));
        if (detail === null) {
            return { item, ok: null, detail: item.startsWith("git:") ? "无法读取 Git 状态，未检查" : "无法检查文件" };
        }
        return { item, ok: detail === "", detail };
    }));
    return { checks };
}
