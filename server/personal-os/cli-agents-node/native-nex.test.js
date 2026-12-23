// Isolated regression tests for `native-nex.ts` and its TOML/hook/skill installers.
// Every test operates strictly inside a fresh `os.tmpdir()` directory with explicit
// `env` / `claudeDirs` / `codexHomes` overrides and never reads or modifies the host profile.
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, symlinkSync, writeFileSync, } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { NATIVE_MCP_SERVER, hasManagedNativeMcp, publishNativeNex, } from "./native-nex.ts";
import { MAX_CONFIG_FILE_BYTES } from "./native-nex-fs.ts";
import { PROMPT_HOOK_TIMEOUT_SECONDS, buildPromptHookCommand, buildPromptHookEntry, isLosslessJson, powershellDualSafePathExpr, } from "./native-nex-hooks.ts";
import { LEGACY_NEX_OPEN_MARKER, NATIVE_SKILL_NAME, renderNativeTeamSkill } from "./native-nex-skill.ts";
import { NATIVE_MCP_BEGIN_PREFIX, NATIVE_MCP_END, inspectCodexToml, renderCodexNativeMcpBlock, } from "./native-nex-toml.ts";
let root;
let home;
let binDir;
const cleanups = [];
function mkDir(target) {
    mkdirSync(target, { recursive: true, mode: 0o700 });
    return target;
}
function publish(overrides = {}) {
    const fn = publishNativeNex({
        home,
        binDir,
        node: process.execPath,
        platform: process.platform,
        pipe: "\\\\.\\pipe\\nex-native-test",
        httpUrl: "http://127.0.0.1:45678",
        token: "secret-native-token-value-12345",
        env: {},
        ...overrides,
    });
    cleanups.push(fn);
    return fn;
}
beforeEach(() => {
    root = mkdtempSync(path.join(os.tmpdir(), "native-nex-test-"));
    home = mkDir(path.join(root, "home"));
    binDir = mkDir(path.join(root, "data", "cli-agents-bin"));
});
afterEach(() => {
    for (const fn of cleanups.splice(0).reverse()) {
        try {
            fn();
        }
        catch {
            // best effort
        }
    }
    rmSync(root, { recursive: true, force: true });
});
describe("native-nex launcher, native.json, and legacy takeover", () => {
    it("writes binDir/native.json with 0600, pins launcher node without NEXBOT_HOOK_NODE, cleans stale open.json, and leaks no token", () => {
        const claudeDir = mkDir(path.join(home, ".claude"));
        const codexHome = mkDir(path.join(home, ".codex"));
        const agentsDir = mkDir(path.join(home, ".agents"));
        const legacyOpen = path.join(binDir, "open.json");
        writeFileSync(legacyOpen, JSON.stringify({ pipe: "old-pipe", httpUrl: null, token: "old-token" }));
        const token = "super-secret-token-never-leaked";
        const cleanup = publish({
            token,
            claudeDirs: [claudeDir],
            codexHomes: [codexHome],
        });
        const endpoint = path.join(binDir, "native.json");
        expect(existsSync(endpoint)).toBe(true);
        expect(existsSync(legacyOpen)).toBe(false);
        expect(JSON.parse(readFileSync(endpoint, "utf8"))).toEqual({
            pipe: "\\\\.\\pipe\\nex-native-test",
            httpUrl: "http://127.0.0.1:45678",
            token,
        });
        if (process.platform !== "win32") {
            expect(statSync(endpoint).mode & 0o077).toBe(0);
        }
        const launcher = path.join(home, ".nexbot", "bin", process.platform === "win32" ? "nex.cmd" : "nex");
        const launcherText = readFileSync(launcher, "utf8");
        // Native launcher must never allow NEXBOT_HOOK_NODE env override.
        expect(launcherText).not.toContain("NEXBOT_HOOK_NODE");
        expect(launcherText).toContain(process.execPath);
        const filesToCheck = [
            launcher,
            path.join(agentsDir, "skills", NATIVE_SKILL_NAME, "SKILL.md"),
            path.join(claudeDir, "skills", NATIVE_SKILL_NAME, "SKILL.md"),
            path.join(claudeDir, "settings.json"),
            path.join(codexHome, "skills", NATIVE_SKILL_NAME, "SKILL.md"),
            path.join(codexHome, "config.toml"),
            path.join(codexHome, "hooks.json"),
        ];
        for (const file of filesToCheck) {
            expect(existsSync(file)).toBe(true);
            expect(readFileSync(file, "utf8")).not.toContain(token);
        }
        cleanup();
        expect(existsSync(endpoint)).toBe(false);
        expect(existsSync(launcher)).toBe(false);
        expect(hasManagedNativeMcp(codexHome)).toBe(false);
    });
    it("safely takes over a legacy nex-open wrapper and refuses to overwrite a user-owned wrapper", () => {
        const bin = mkDir(path.join(home, ".nexbot", "bin"));
        const isWin = process.platform === "win32";
        const launcher = path.join(bin, isWin ? "nex.cmd" : "nex");
        const legacyWrapper = isWin
            ? `@echo off\r\nrem ${LEGACY_NEX_OPEN_MARKER}\r\necho old\r\n`
            : `#!/usr/bin/env sh\n# ${LEGACY_NEX_OPEN_MARKER}\necho old\n`;
        writeFileSync(launcher, legacyWrapper);
        const cleanup = publish({ claudeDirs: [], codexHomes: [] });
        const replaced = readFileSync(launcher, "utf8");
        expect(replaced).toContain("NexBot managed native-nex launcher");
        expect(replaced).not.toContain(LEGACY_NEX_OPEN_MARKER);
        expect(replaced).not.toContain("NEXBOT_HOOK_NODE");
        cleanup();
        expect(existsSync(launcher)).toBe(false);
        const userWrapper = isWin ? "@echo off\r\necho my custom nex\r\n" : "#!/usr/bin/env sh\necho my custom nex\n";
        writeFileSync(launcher, userWrapper);
        expect(() => publish({ claudeDirs: [], codexHomes: [] })).toThrow("NexAgent launcher path unavailable");
        expect(readFileSync(launcher, "utf8")).toBe(userWrapper);
    });
    it("preserves a launcher edited by the user after publish on cleanup", () => {
        const cleanup = publish({ claudeDirs: [], codexHomes: [] });
        const launcher = path.join(home, ".nexbot", "bin", process.platform === "win32" ? "nex.cmd" : "nex");
        const edited = `${readFileSync(launcher, "utf8")}\n# user edit\n`;
        writeFileSync(launcher, edited);
        cleanup();
        expect(readFileSync(launcher, "utf8")).toBe(edited);
    });
});
describe("native skills and stale nex-open cleanup", () => {
    it("installs nexbot-team only in existing roots, never touches global nex skills, and cleans only marked nex-open", () => {
        const agentsDir = mkDir(path.join(home, ".agents"));
        const claudeDir = mkDir(path.join(home, ".claude"));
        const agyDir = mkDir(path.join(home, ".gemini", "config"));
        const customZcode = mkDir(path.join(root, "custom-zcode"));
        const globalNexSkill = path.join(mkDir(path.join(agyDir, "skills", "nex")), "SKILL.md");
        writeFileSync(globalNexSkill, "---\nname: nex\n---\nuser global nex gateway skill\n");
        const userOwnedTeamSkill = path.join(mkDir(path.join(agentsDir, "skills", NATIVE_SKILL_NAME)), "SKILL.md");
        writeFileSync(userOwnedTeamSkill, "---\nname: nexbot-team\n---\nuser custom team skill\n");
        const staleMarked = path.join(mkDir(path.join(claudeDir, "skills", "nex-open")), "SKILL.md");
        writeFileSync(staleMarked, `<!-- ${LEGACY_NEX_OPEN_MARKER} -->\nstale\n`);
        const userNexOpen = path.join(mkDir(path.join(agyDir, "skills", "nex-open")), "SKILL.md");
        writeFileSync(userNexOpen, "user-owned nex-open\n");
        const cleanup = publish({
            claudeDirs: [claudeDir],
            codexHomes: [],
            env: { ZCODE_CLI_HOME: customZcode },
        });
        expect(existsSync(staleMarked)).toBe(false);
        expect(readFileSync(userNexOpen, "utf8")).toBe("user-owned nex-open\n");
        expect(readFileSync(globalNexSkill, "utf8")).toContain("user global nex gateway skill");
        expect(readFileSync(userOwnedTeamSkill, "utf8")).toContain("user custom team skill");
        expect(existsSync(path.join(home, ".zcode"))).toBe(false);
        const claudeSkill = path.join(claudeDir, "skills", NATIVE_SKILL_NAME, "SKILL.md");
        const agySkill = path.join(agyDir, "skills", NATIVE_SKILL_NAME, "SKILL.md");
        const zcodeSkill = path.join(customZcode, "skills", NATIVE_SKILL_NAME, "SKILL.md");
        for (const file of [claudeSkill, agySkill, zcodeSkill]) {
            expect(existsSync(file)).toBe(true);
        }
        const userEditedAgySkill = `${readFileSync(agySkill, "utf8")}\nCustom local note.\n`;
        writeFileSync(agySkill, userEditedAgySkill);
        cleanup();
        expect(existsSync(claudeSkill)).toBe(false);
        expect(existsSync(zcodeSkill)).toBe(false);
        expect(readFileSync(agySkill, "utf8")).toBe(userEditedAgySkill);
        expect(readFileSync(userOwnedTeamSkill, "utf8")).toContain("user custom team skill");
        expect(readFileSync(globalNexSkill, "utf8")).toContain("user global nex gateway skill");
    });
    it("renders concise platform-appropriate skill guidance with required boundaries", () => {
        const winSkill = renderNativeTeamSkill("win32");
        const posixSkill = renderNativeTeamSkill("darwin");
        expect(winSkill).toContain(`name: ${NATIVE_SKILL_NAME}`);
        expect(winSkill).toContain('& "$HOME\\.nexbot\\bin\\nex.cmd"');
        expect(posixSkill).toContain("~/.nexbot/bin/nex");
        for (const text of [winSkill, posixSkill]) {
            expect(text).toContain("NEX_SESSION");
            expect(text).toContain("nexbot_native");
            expect(text).toContain("guide");
            expect(text).toContain("devices");
            expect(text).toContain("--device");
            expect(text).toContain("--cwd");
            expect(text).toContain("git pull");
            expect(text).toContain("inbox");
            expect(text).toContain("AGY");
            expect(text).toContain("ZCode");
            expect(text).not.toContain("自动唤醒");
            expect(text).not.toContain("会自动叫醒");
        }
    });
});
describe("Codex config.toml injection via smol-toml and hasManagedNativeMcp", () => {
    it("restores exact original TOML bytes on cleanup (no concurrent edit) including trailing newline style and fake headers in comments/strings", () => {
        const codexExact = mkDir(path.join(root, "codex-exact"));
        const configExact = path.join(codexExact, "config.toml");
        // Deliberately omits trailing newline and includes comment + multiline string mentioning our table and fake markers.
        const initialNoTrailingNl = [
            "# User comment mentioning [mcp_servers.nexbot_native]",
            'model = "gpt-5.4"',
            'developer_instructions = """',
            "[mcp_servers.nexbot_native]",
            `${NATIVE_MCP_BEGIN_PREFIX}${"0".repeat(64)}`,
            NATIVE_MCP_END,
            '"""',
            "",
            "[projects.'C:\\Users\\Alice\\repo']",
            'trust_level = "trusted"',
            "",
            "[mcp_servers]",
            'other = { command = "other-mcp" }',
        ].join("\n");
        writeFileSync(configExact, initialNoTrailingNl);
        const cleanup = publish({ claudeDirs: [], codexHomes: [codexExact] });
        expect(NATIVE_MCP_SERVER).toBe("nexbot_native");
        expect(hasManagedNativeMcp(codexExact)).toBe(true);
        cleanup();
        expect(hasManagedNativeMcp(codexExact)).toBe(false);
        // Exact byte-for-byte restoration of the original content (comments, multiline string, and missing trailing newline intact).
        expect(readFileSync(configExact, "utf8")).toBe(initialNoTrailingNl);
    });
    it("surgically removes only the managed block while preserving original comments/strings AND concurrent user tables", () => {
        const codexA = mkDir(path.join(root, "codex-a"));
        const codexB = mkDir(path.join(root, "codex-b"));
        const configA = path.join(codexA, "config.toml");
        const initial = [
            "# User comment mentioning [mcp_servers.nexbot_native]",
            'model = "gpt-5.4"',
            'developer_instructions = """',
            "[mcp_servers.nexbot_native]",
            '"""',
            "",
            "[projects.'C:\\Users\\Alice\\repo']",
            'trust_level = "trusted"',
            "",
            "[mcp_servers]",
            'other = { command = "other-mcp" }',
            "",
        ].join("\n");
        writeFileSync(configA, initial);
        const cleanup = publish({ claudeDirs: [], codexHomes: [codexA] });
        expect(hasManagedNativeMcp(codexA)).toBe(true);
        expect(hasManagedNativeMcp(codexB)).toBe(false);
        const written = readFileSync(configA, "utf8");
        expect(written).toContain(NATIVE_MCP_BEGIN_PREFIX);
        expect(written).toContain(`"--native-codex"`);
        expect(written).toContain(`ELECTRON_RUN_AS_NODE = "1"`);
        expect(written).toContain(NATIVE_MCP_END);
        // Concurrent user edit appending another table after our managed block.
        const appendedUserTable = "\n[features]\ncodex_hooks = true\n";
        writeFileSync(configA, `${written}${appendedUserTable}`);
        expect(hasManagedNativeMcp(codexA)).toBe(true);
        cleanup();
        expect(hasManagedNativeMcp(codexA)).toBe(false);
        const afterCleanup = readFileSync(configA, "utf8");
        expect(afterCleanup).not.toContain(NATIVE_MCP_BEGIN_PREFIX);
        expect(afterCleanup).not.toContain(NATIVE_MCP_END);
        // Original comment and multiline string mentioning [mcp_servers.nexbot_native] are preserved intact!
        expect(afterCleanup).toContain("# User comment mentioning [mcp_servers.nexbot_native]");
        expect(afterCleanup).toContain('developer_instructions = """\n[mcp_servers.nexbot_native]\n"""');
        expect(afterCleanup).toContain("[projects.'C:\\Users\\Alice\\repo']");
        expect(afterCleanup).toContain("[features]\ncodex_hooks = true\n");
        expect(inspectCodexToml(afterCleanup).status).toBe("absent");
    });
    it("skips conflicting TOML forms, duplicate keys, sealed inline tables, and broken TOML without modifying the file", () => {
        const cases = [
            ["bare table", '[mcp_servers.nexbot_native]\ncommand = "user"\n'],
            ["double-quoted table", '[mcp_servers."nexbot_native"]\ncommand = "user"\n'],
            ["single-quoted table", "['mcp_servers'.'nexbot_native']\ncommand = 'user'\n"],
            ["unicode-escaped table", '[mcp_servers."nexbot\\u005fnative"]\ncommand = "user"\n'],
            ["nested subtable", '[mcp_servers.nexbot_native.env]\nFOO = "1"\n'],
            ["dotted key at root", 'mcp_servers.nexbot_native.command = "user"\n'],
            ["key inside [mcp_servers]", '[mcp_servers]\nnexbot_native = { command = "user" }\n'],
            ["sealed inline mcp_servers table", 'mcp_servers = { other = { command = "x" } }\n'],
            ["array of tables", '[[mcp_servers.nexbot_native]]\ncommand = "user"\n'],
            ["array of mcp_servers", '[[mcp_servers]]\nname = "x"\n'],
            ["duplicate key (invalid TOML)", 'model = "a"\nmodel = "b"\n'],
            ["duplicate table (invalid TOML)", '[features]\na = true\n[features]\nb = true\n'],
            ["unclosed multiline string", 'developer_instructions = """\nunclosed\n'],
            ["unclosed array", 'args = ["a", "b"\n'],
            ["unquoted scalar value", "model = gpt-5.4\n"],
            ["dangling begin marker", `${NATIVE_MCP_BEGIN_PREFIX}${"a".repeat(64)}\nmodel = "x"\n`],
        ];
        for (const [label, content] of cases) {
            const dir = mkDir(path.join(root, `conflict-${label.replace(/[^a-z0-9]/gi, "-")}`));
            const file = path.join(dir, "config.toml");
            writeFileSync(file, content);
            const cleanup = publish({ claudeDirs: [], codexHomes: [dir] });
            expect(readFileSync(file, "utf8"), label).toBe(content);
            expect(hasManagedNativeMcp(dir), label).toBe(false);
            cleanup();
            expect(readFileSync(file, "utf8"), label).toBe(content);
        }
    });
    it("detects user edits to command, nex-mcp.mjs path, extra keys, or keys after # END via digest verification and preserves them", () => {
        const codexCmd = mkDir(path.join(root, "codex-edited-cmd"));
        const codexScript = mkDir(path.join(root, "codex-edited-script"));
        const codexExtra = mkDir(path.join(root, "codex-edited-extra"));
        const codexAfter = mkDir(path.join(root, "codex-extended-after"));
        const cleanup = publish({
            claudeDirs: [],
            codexHomes: [codexCmd, codexScript, codexExtra, codexAfter],
        });
        const fileCmd = path.join(codexCmd, "config.toml");
        const editedCmd = readFileSync(fileCmd, "utf8").replace(`command = ${JSON.stringify(process.execPath)}`, 'command = "/usr/local/bin/custom-node"');
        writeFileSync(fileCmd, editedCmd);
        const fileScript = path.join(codexScript, "config.toml");
        const editedScript = readFileSync(fileScript, "utf8").replace(JSON.stringify(path.join(binDir, "nex-mcp.mjs")), JSON.stringify(path.join(root, "user-custom", "nex-mcp.mjs")));
        writeFileSync(fileScript, editedScript);
        const fileExtra = path.join(codexExtra, "config.toml");
        const editedExtra = readFileSync(fileExtra, "utf8").replace(NATIVE_MCP_END, `startup_timeout_sec = 30\n${NATIVE_MCP_END}`);
        writeFileSync(fileExtra, editedExtra);
        const fileAfter = path.join(codexAfter, "config.toml");
        const extendedAfter = `${readFileSync(fileAfter, "utf8")}startup_timeout_sec = 30\n`;
        writeFileSync(fileAfter, extendedAfter);
        for (const dir of [codexCmd, codexScript, codexExtra, codexAfter]) {
            expect(hasManagedNativeMcp(dir)).toBe(false);
        }
        // Cleanup must preserve all user-modified blocks.
        cleanup();
        expect(readFileSync(fileCmd, "utf8")).toBe(editedCmd);
        expect(readFileSync(fileScript, "utf8")).toBe(editedScript);
        expect(readFileSync(fileExtra, "utf8")).toBe(editedExtra);
        expect(readFileSync(fileAfter, "utf8")).toBe(extendedAfter);
        // Subsequent publish must NEVER reset user-edited command or swapped nex-mcp.mjs path!
        const cleanup2 = publish({
            claudeDirs: [],
            codexHomes: [codexCmd, codexScript, codexExtra, codexAfter],
        });
        expect(readFileSync(fileCmd, "utf8")).toBe(editedCmd);
        expect(readFileSync(fileScript, "utf8")).toBe(editedScript);
        expect(readFileSync(fileExtra, "utf8")).toBe(editedExtra);
        expect(readFileSync(fileAfter, "utf8")).toBe(extendedAfter);
        cleanup2();
    });
    it("handles UTF-8 BOM, CRLF, and empty [mcp_servers] table cleanly", () => {
        const block = renderCodexNativeMcpBlock({
            node: "C:\\Program Files\\NexBot\\NexBot.exe",
            mcpScript: "C:\\Users\\Alice Smith\\data\\nex-mcp.mjs",
            eol: "\r\n",
        });
        expect(inspectCodexToml(`\uFEFF${block}\r\n`).status).toBe("managed");
        const dir = mkDir(path.join(root, "codex-empty-table"));
        const file = path.join(dir, "config.toml");
        const original = "[mcp_servers]\n";
        writeFileSync(file, original);
        const cleanup = publish({ claudeDirs: [], codexHomes: [dir] });
        expect(hasManagedNativeMcp(dir)).toBe(true);
        cleanup();
        expect(readFileSync(file, "utf8")).toBe(original);
    });
});
describe("Codex hooks.json and Claude settings.json UserPromptSubmit merging", () => {
    it("restores exact original JSON formatting & empty hooks/arrays on cleanup without reformatting when unchanged", () => {
        const claudeDir = mkDir(path.join(root, "claude-exact"));
        const codexHome = mkDir(path.join(root, "codex-exact-hook"));
        const claudeFile = path.join(claudeDir, "settings.json");
        const codexFile = path.join(codexHome, "hooks.json");
        // Deliberately non-standard formatting (compact + empty hooks / empty array, no trailing newline).
        const originalClaude = '{"model":"claude-opus-4-6","hooks":{}}';
        const originalCodex = '{\r\n    "trusted_hash": "keep-exact",\r\n    "hooks": {\r\n        "UserPromptSubmit": []\r\n    }\r\n}';
        writeFileSync(claudeFile, originalClaude);
        writeFileSync(codexFile, originalCodex);
        const cleanup1 = publish({ claudeDirs: [claudeDir], codexHomes: [codexHome] });
        // Even across an idempotent relink before disconnect, exact original bytes are restored on final cleanup.
        const cleanup2 = publish({ claudeDirs: [claudeDir], codexHomes: [codexHome] });
        cleanup1();
        cleanup2();
        expect(readFileSync(claudeFile, "utf8")).toBe(originalClaude);
        expect(readFileSync(codexFile, "utf8")).toBe(originalCodex);
    });
    it("merges schema-clean prompt hooks, preserves concurrent edits and originally empty containers", () => {
        const claudeDir = mkDir(path.join(root, "claude-user"));
        const codexHome = mkDir(path.join(root, "codex-user"));
        const claudeSettingsFile = path.join(claudeDir, "settings.json");
        const codexHooksFile = path.join(codexHome, "hooks.json");
        const originalClaude = {
            model: "claude-opus-4-6",
            permissions: { defaultMode: "default", allow: ["Read"] },
            hooks: {
                PreToolUse: [{ matcher: "Bash", hooks: [{ type: "command", command: "echo pre", timeout: 5 }] }],
                UserPromptSubmit: [],
            },
        };
        writeFileSync(claudeSettingsFile, `${JSON.stringify(originalClaude, null, 2)}\n`);
        const originalCodex = {
            trusted_hash: "keep-user-trust-unchanged",
            hooks: {
                UserPromptSubmit: [{ hooks: [{ type: "command", command: "echo codex-user", timeout: 5 }] }],
            },
        };
        writeFileSync(codexHooksFile, `${JSON.stringify(originalCodex, null, 2)}\n`);
        const cleanup = publish({ claudeDirs: [claudeDir], codexHomes: [codexHome] });
        const claudeAfter = JSON.parse(readFileSync(claudeSettingsFile, "utf8"));
        expect(claudeAfter.permissions).toEqual(originalClaude.permissions);
        const claudeUps = claudeAfter.hooks.UserPromptSubmit;
        expect(claudeUps).toHaveLength(1);
        const claudeManaged = claudeUps[0];
        expect(Object.keys(claudeManaged)).toEqual(["hooks"]);
        expect(claudeManaged.hooks[0]?.type).toBe("command");
        expect(claudeManaged.hooks[0]?.timeout).toBe(PROMPT_HOOK_TIMEOUT_SECONDS);
        expect(String(claudeManaged.hooks[0]?.command)).toContain("hook prompt --engine claude");
        const codexAfter = JSON.parse(readFileSync(codexHooksFile, "utf8"));
        expect(codexAfter.trusted_hash).toBe("keep-user-trust-unchanged");
        const codexUps = codexAfter.hooks.UserPromptSubmit;
        expect(codexUps).toHaveLength(2);
        const codexManaged = codexUps[1];
        expect(Object.keys(codexManaged)).toEqual(["hooks"]);
        expect(Object.keys(codexManaged.hooks[0]).sort()).toEqual(["command", "timeout", "type"]);
        expect(codexManaged.hooks[0]?.timeout).toBe(PROMPT_HOOK_TIMEOUT_SECONDS);
        expect(String(codexManaged.hooks[0]?.command)).toContain("hook prompt --engine codex");
        // Simulate concurrent edit to Claude settings.json: originally empty UserPromptSubmit array must still survive cleanup.
        claudeAfter.theme = "dark";
        writeFileSync(claudeSettingsFile, `${JSON.stringify(claudeAfter, null, 2)}\n`);
        cleanup();
        const claudeCleaned = JSON.parse(readFileSync(claudeSettingsFile, "utf8"));
        expect(claudeCleaned.theme).toBe("dark");
        expect(claudeCleaned.hooks.UserPromptSubmit).toEqual([]);
        expect(claudeCleaned.hooks.PreToolUse).toEqual(originalClaude.hooks.PreToolUse);
        expect(readFileSync(codexHooksFile, "utf8")).toBe(`${JSON.stringify(originalCodex, null, 2)}\n`);
    });
    it("builds dual-shell pipeline-safe Windows Codex commands (spaces & non-ASCII, no bypass) and safe Claude/POSIX commands", () => {
        const winCodexCmd = buildPromptHookCommand({
            engine: "codex",
            launcherPath: "C:\\Users\\张三 O'Brien $100% A+B\\.nexbot\\bin\\nex.cmd",
            platform: "win32",
        });
        // Must start with an executable (pipeline-safe for `[Console]::In.ReadLine() | {cmd}` and valid under `cmd.exe /C`).
        expect(winCodexCmd.startsWith('powershell.exe -NoProfile -NonInteractive -Command "')).toBe(true);
        expect(winCodexCmd.toLowerCase()).not.toContain("bypass");
        expect(winCodexCmd).toContain("hook prompt --engine codex");
        // Payload inside outer double quotes must contain ZERO `$`, `%`, `` ` ``, inner `"`, or non-ASCII bytes.
        const inner = winCodexCmd.slice(winCodexCmd.indexOf('"') + 1, -1);
        expect(inner).not.toContain('"');
        expect(inner).not.toContain("$");
        expect(inner).not.toContain("%");
        expect(inner).not.toContain("`");
        expect([...inner].every((ch) => ch.charCodeAt(0) >= 0x20 && ch.charCodeAt(0) <= 0x7e)).toBe(true);
        expect(powershellDualSafePathExpr("C:\\Users\\Alice Smith\\.nexbot\\bin\\nex.cmd")).toBe("'C:\\Users\\Alice Smith\\.nexbot\\bin\\nex.cmd'");
        const winClaudeEntry = buildPromptHookEntry({
            engine: "claude",
            launcherPath: "C:\\Users\\Alice O'Brien\\.nexbot\\bin\\nex.cmd",
            platform: "win32",
        });
        expect(winClaudeEntry.hooks[0]?.shell).toBe("powershell");
        expect(winClaudeEntry.hooks[0]?.command).toContain("'C:\\Users\\Alice O''Brien\\.nexbot\\bin\\nex.cmd'");
        expect(winClaudeEntry.hooks[0]?.command).toContain("hook prompt --engine claude");
        const winCodexEntry = buildPromptHookEntry({
            engine: "codex",
            launcherPath: "C:\\Users\\Alice\\.nexbot\\bin\\nex.cmd",
            platform: "win32",
        });
        expect(winCodexEntry.hooks[0]?.shell).toBeUndefined();
        const posixCmd = buildPromptHookCommand({
            engine: "codex",
            launcherPath: "/Users/Alice O'Brien/$HOME/.nexbot/bin/nex",
            platform: "darwin",
        });
        expect(posixCmd).toContain("'/Users/Alice O'\\''Brien/$HOME/.nexbot/bin/nex'");
        expect(posixCmd).toContain("hook prompt --engine codex");
        expect(posixCmd).toContain("|| true");
    });
    it("skips corrupt JSON, non-lossless JSON (big integers / duplicate keys), unexpected hooks shapes, and preserves user-modified hooks", () => {
        expect(isLosslessJson('{"id": 9007199254740993}')).toBe(false);
        expect(isLosslessJson('{"a": 1, "a": 2}')).toBe(false);
        expect(isLosslessJson('{"ok": 42, "ratio": 0.5}')).toBe(true);
        const badClaude = mkDir(path.join(root, "bad-claude"));
        const badSettings = path.join(badClaude, "settings.json");
        writeFileSync(badSettings, "{ invalid json");
        const bigIntClaude = mkDir(path.join(root, "bigint-claude"));
        const bigIntSettings = path.join(bigIntClaude, "settings.json");
        const bigIntRaw = '{"bigId": 9007199254740993}\n';
        writeFileSync(bigIntSettings, bigIntRaw);
        const dupKeyCodex = mkDir(path.join(root, "dupkey-codex"));
        const dupKeyHooks = path.join(dupKeyCodex, "hooks.json");
        const dupKeyRaw = '{"a": 1, "a": 2}\n';
        writeFileSync(dupKeyHooks, dupKeyRaw);
        const badCodex = mkDir(path.join(root, "bad-codex"));
        const badHooks = path.join(badCodex, "hooks.json");
        const nonArrayHooks = JSON.stringify({ hooks: { UserPromptSubmit: "not-an-array" } });
        writeFileSync(badHooks, nonArrayHooks);
        const goodClaude = mkDir(path.join(root, "good-claude"));
        const goodSettings = path.join(goodClaude, "settings.json");
        const cleanup1 = publish({
            claudeDirs: [badClaude, bigIntClaude, goodClaude],
            codexHomes: [badCodex, dupKeyCodex],
        });
        expect(readFileSync(badSettings, "utf8")).toBe("{ invalid json");
        expect(readFileSync(bigIntSettings, "utf8")).toBe(bigIntRaw);
        expect(readFileSync(dupKeyHooks, "utf8")).toBe(dupKeyRaw);
        expect(readFileSync(badHooks, "utf8")).toBe(nonArrayHooks);
        // User modifies timeout on our installed hook: cleanup and subsequent publish must preserve it without duplicating.
        const parsed = JSON.parse(readFileSync(goodSettings, "utf8"));
        parsed.hooks.UserPromptSubmit[0].hooks[0].timeout = 9;
        const userModified = `${JSON.stringify(parsed, null, 2)}\n`;
        writeFileSync(goodSettings, userModified);
        cleanup1();
        expect(readFileSync(goodSettings, "utf8")).toBe(userModified);
        const cleanup2 = publish({ claudeDirs: [goodClaude], codexHomes: [] });
        const afterRelink = JSON.parse(readFileSync(goodSettings, "utf8"));
        expect(afterRelink.hooks.UserPromptSubmit).toHaveLength(1);
        expect(afterRelink.hooks.UserPromptSubmit[0].hooks[0].timeout).toBe(9);
        cleanup2();
    });
});
describe("idempotency, cross-process owner protection, size pre-check, switches, and security boundaries", () => {
    it("keeps repeated link idempotent and prevents stale in-process cleanup from deleting a newer installation", () => {
        const claudeDir = mkDir(path.join(home, ".claude"));
        const codexHome = mkDir(path.join(home, ".codex"));
        const endpoint = path.join(binDir, "native.json");
        const launcher = path.join(home, ".nexbot", "bin", process.platform === "win32" ? "nex.cmd" : "nex");
        const skill = path.join(claudeDir, "skills", NATIVE_SKILL_NAME, "SKILL.md");
        const configToml = path.join(codexHome, "config.toml");
        const hooksJson = path.join(codexHome, "hooks.json");
        const settingsJson = path.join(claudeDir, "settings.json");
        const cleanup1 = publish({ token: "token-1", claudeDirs: [claudeDir], codexHomes: [codexHome] });
        const cleanup2 = publish({ token: "token-2", claudeDirs: [claudeDir], codexHomes: [codexHome] });
        expect(JSON.parse(readFileSync(settingsJson, "utf8")).hooks.UserPromptSubmit).toHaveLength(1);
        expect(JSON.parse(readFileSync(hooksJson, "utf8")).hooks.UserPromptSubmit).toHaveLength(1);
        expect(readFileSync(configToml, "utf8").split(NATIVE_MCP_BEGIN_PREFIX)).toHaveLength(2);
        cleanup1();
        expect(JSON.parse(readFileSync(endpoint, "utf8")).token).toBe("token-2");
        expect(existsSync(launcher)).toBe(true);
        expect(existsSync(skill)).toBe(true);
        expect(hasManagedNativeMcp(codexHome)).toBe(true);
        expect(existsSync(hooksJson)).toBe(true);
        expect(existsSync(settingsJson)).toBe(true);
        cleanup2();
        cleanup2();
        expect(existsSync(endpoint)).toBe(false);
        expect(existsSync(launcher)).toBe(false);
        expect(existsSync(skill)).toBe(false);
        expect(existsSync(configToml)).toBe(false);
        expect(existsSync(hooksJson)).toBe(false);
        expect(existsSync(settingsJson)).toBe(false);
    });
    it("skips ALL cleanup when another process replaced binDir/native.json with new credentials", () => {
        const claudeDir = mkDir(path.join(home, ".claude"));
        const codexHome = mkDir(path.join(home, ".codex"));
        const endpoint = path.join(binDir, "native.json");
        const launcher = path.join(home, ".nexbot", "bin", process.platform === "win32" ? "nex.cmd" : "nex");
        const skill = path.join(claudeDir, "skills", NATIVE_SKILL_NAME, "SKILL.md");
        const configToml = path.join(codexHome, "config.toml");
        const hooksJson = path.join(codexHome, "hooks.json");
        const settingsJson = path.join(claudeDir, "settings.json");
        const oldCleanup = publish({ token: "old-proc-token", claudeDirs: [claudeDir], codexHomes: [codexHome] });
        // Simulate another process (client update / overlapping restart) taking ownership of native.json.
        const newCreds = JSON.stringify({ pipe: "\\\\.\\pipe\\new-proc", httpUrl: null, token: "new-proc-token" });
        writeFileSync(endpoint, newCreds, { mode: 0o600 });
        // Old process exits and invokes its cleanup: MUST skip removing EVERY shared artifact.
        oldCleanup();
        expect(readFileSync(endpoint, "utf8")).toBe(newCreds);
        expect(existsSync(launcher)).toBe(true);
        expect(existsSync(skill)).toBe(true);
        expect(hasManagedNativeMcp(codexHome)).toBe(true);
        expect(existsSync(configToml)).toBe(true);
        expect(existsSync(hooksJson)).toBe(true);
        expect(existsSync(settingsJson)).toBe(true);
    });
    it("skips writing TOML/JSON when appending would exceed MAX_CONFIG_FILE_BYTES", () => {
        const claudeDir = mkDir(path.join(root, "huge-claude"));
        const codexHome = mkDir(path.join(root, "huge-codex"));
        const nearLimit = MAX_CONFIG_FILE_BYTES - 32;
        const hugeToml = `# ${"x".repeat(nearLimit - 3)}\n`;
        const hugeTomlFile = path.join(codexHome, "config.toml");
        writeFileSync(hugeTomlFile, hugeToml);
        const hugeJson = `{"pad":"${"y".repeat(nearLimit - 12)}"}\n`;
        const hugeJsonFile = path.join(claudeDir, "settings.json");
        writeFileSync(hugeJsonFile, hugeJson);
        const cleanup = publish({ claudeDirs: [claudeDir], codexHomes: [codexHome] });
        expect(readFileSync(hugeTomlFile, "utf8")).toBe(hugeToml);
        expect(readFileSync(hugeJsonFile, "utf8")).toBe(hugeJson);
        expect(hasManagedNativeMcp(codexHome)).toBe(false);
        cleanup();
    });
    it("respects install switches in env", () => {
        const claudeDir = mkDir(path.join(home, ".claude"));
        const codexHome = mkDir(path.join(home, ".codex"));
        const noop = publish({
            claudeDirs: [claudeDir],
            codexHomes: [codexHome],
            env: { NEXBOT_NATIVE_NEX: "0" },
        });
        expect(existsSync(path.join(binDir, "native.json"))).toBe(false);
        expect(existsSync(path.join(codexHome, "config.toml"))).toBe(false);
        noop();
        const partial = publish({
            claudeDirs: [claudeDir],
            codexHomes: [codexHome],
            env: { NEXBOT_NATIVE_CODEX_MCP: "0", NEXBOT_NATIVE_HOOKS: "0" },
        });
        expect(existsSync(path.join(binDir, "native.json"))).toBe(true);
        expect(existsSync(path.join(claudeDir, "skills", NATIVE_SKILL_NAME, "SKILL.md"))).toBe(true);
        expect(existsSync(path.join(codexHome, "config.toml"))).toBe(false);
        expect(existsSync(path.join(codexHome, "hooks.json"))).toBe(false);
        expect(existsSync(path.join(claudeDir, "settings.json"))).toBe(false);
        partial();
    });
    it("rejects relative custom configDirs, project-level configs inside git repos, and sibling user homes", () => {
        const repo = mkDir(path.join(root, "my-repo"));
        mkDir(path.join(repo, ".git"));
        const repoCodex = mkDir(path.join(repo, ".codex"));
        const repoClaude = mkDir(path.join(repo, ".claude"));
        const usersRoot = mkDir(path.join(root, "Users"));
        const aliceHome = mkDir(path.join(usersRoot, "Alice"));
        const bobCodex = mkDir(path.join(usersRoot, "Bob", ".codex"));
        const cleanup = publish({
            home: aliceHome,
            claudeDirs: [repoClaude, "./.claude", ".claude"],
            codexHomes: [repoCodex, bobCodex, "./.codex", ".codex"],
            env: { CODEX_HOME: "./.codex", CLAUDE_CONFIG_DIR: ".claude" },
        });
        expect(existsSync(path.join(repoCodex, "config.toml"))).toBe(false);
        expect(existsSync(path.join(repoCodex, "hooks.json"))).toBe(false);
        expect(existsSync(path.join(repoClaude, "settings.json"))).toBe(false);
        expect(existsSync(path.join(repoClaude, "skills"))).toBe(false);
        expect(existsSync(path.join(bobCodex, "config.toml"))).toBe(false);
        expect(hasManagedNativeMcp("./.codex")).toBe(false);
        cleanup();
    });
    it("never rolls back user edits or deletes user files via stale snapshots after user removes our block/hook", () => {
        const claudeDir = mkDir(path.join(root, "stale-snap-claude"));
        const codexHome = mkDir(path.join(root, "stale-snap-codex"));
        const settingsFile = path.join(claudeDir, "settings.json");
        const tomlFile = path.join(codexHome, "config.toml");
        // 1. Link #1 creates config.toml and settings.json from scratch (existedBefore = false).
        const cleanup1 = publish({ claudeDirs: [claudeDir], codexHomes: [codexHome] });
        expect(existsSync(tomlFile)).toBe(true);
        expect(existsSync(settingsFile)).toBe(true);
        // 2. User removes our block/hook and replaces both files with their own content.
        const userToml = 'model = "user-kept"\n';
        const userJson = '{"model":"user-kept"}\n';
        writeFileSync(tomlFile, userToml);
        writeFileSync(settingsFile, userJson);
        // 3. Old cleanup #1 finds no match (changed=false) and MUST release its stale snapshot.
        cleanup1();
        expect(readFileSync(tomlFile, "utf8")).toBe(userToml);
        expect(readFileSync(settingsFile, "utf8")).toBe(userJson);
        // 4. Link #2 installs on top of user's content, then cleanup #2 MUST restore user's content (never unlink!).
        const cleanup2 = publish({ claudeDirs: [claudeDir], codexHomes: [codexHome] });
        cleanup2();
        expect(readFileSync(tomlFile, "utf8")).toBe(userToml);
        expect(readFileSync(settingsFile, "utf8")).toBe(userJson);
        // 5. Same scenario when Link #3 runs BEFORE Cleanup #2 (overlapping relink after user replaced file).
        const cleanup3a = publish({ claudeDirs: [claudeDir], codexHomes: [codexHome] });
        const newerUserToml = 'model = "user-newer"\n';
        const newerUserJson = '{"model":"user-newer"}\n';
        writeFileSync(tomlFile, newerUserToml);
        writeFileSync(settingsFile, newerUserJson);
        const cleanup3b = publish({ claudeDirs: [claudeDir], codexHomes: [codexHome] });
        cleanup3a();
        cleanup3b();
        expect(readFileSync(tomlFile, "utf8")).toBe(newerUserToml);
        expect(readFileSync(settingsFile, "utf8")).toBe(newerUserJson);
    });
    it("never resurrects stale crashed-process TOML blocks or canonical JSON hooks on upgrade + logout", () => {
        const claudeDir = mkDir(path.join(root, "crash-upgrade-claude"));
        const codexHome = mkDir(path.join(root, "crash-upgrade-codex"));
        const settingsFile = path.join(claudeDir, "settings.json");
        const tomlFile = path.join(codexHome, "config.toml");
        // Seed stale managed entries left behind by a previous crashed process at an old path.
        const oldHome = mkDir(path.join(root, "old-home"));
        const oldBinDir = mkDir(path.join(root, "old-data", "cli-agents-bin"));
        const oldBlock = renderCodexNativeMcpBlock({
            node: process.execPath,
            mcpScript: path.join(oldBinDir, "nex-mcp.mjs"),
        });
        writeFileSync(tomlFile, `model = "gpt-5.4"\n\n${oldBlock}\n`);
        const oldLauncher = path.join(oldHome, ".nexbot", "bin", process.platform === "win32" ? "nex.cmd" : "nex");
        const oldHookEntry = buildPromptHookEntry({
            engine: "claude",
            launcherPath: oldLauncher,
            platform: process.platform,
        });
        writeFileSync(settingsFile, `${JSON.stringify({ model: "claude-opus-4-6", hooks: { UserPromptSubmit: [oldHookEntry] } }, null, 2)}\n`);
        // New process upgrades both entries to the new binDir / home paths, then logs out.
        const cleanup = publish({ claudeDirs: [claudeDir], codexHomes: [codexHome] });
        expect(hasManagedNativeMcp(codexHome)).toBe(true);
        expect(readFileSync(tomlFile, "utf8")).toContain(JSON.stringify(path.join(binDir, "nex-mcp.mjs")));
        expect(readFileSync(settingsFile, "utf8")).not.toContain(oldHome);
        cleanup();
        // Neither the new nor the old crashed NexBot entry may survive, while user settings stay intact!
        const finalToml = readFileSync(tomlFile, "utf8");
        expect(hasManagedNativeMcp(codexHome)).toBe(false);
        expect(finalToml).toContain('model = "gpt-5.4"');
        expect(finalToml).not.toContain(NATIVE_MCP_BEGIN_PREFIX);
        expect(finalToml).not.toContain(oldBinDir);
        const finalSettings = JSON.parse(readFileSync(settingsFile, "utf8"));
        expect(finalSettings).toEqual({ model: "claude-opus-4-6" });
    });
    it("refuses non-UTF-8 config files without decoding U+FFFD or overwriting them", () => {
        const claudeDir = mkDir(path.join(root, "bad-utf8-claude"));
        const codexHome = mkDir(path.join(root, "bad-utf8-codex"));
        const tomlFile = path.join(codexHome, "config.toml");
        const settingsFile = path.join(claudeDir, "settings.json");
        const invalidTomlBytes = Buffer.from([0x6d, 0x6f, 0x64, 0x65, 0x6c, 0x20, 0x3d, 0x20, 0x22, 0xff, 0xfe, 0x22, 0x0a]);
        const invalidJsonBytes = Buffer.from([0x7b, 0x22, 0x61, 0x22, 0x3a, 0x22, 0xc3, 0x28, 0x22, 0x7d, 0x0a]);
        writeFileSync(tomlFile, invalidTomlBytes);
        writeFileSync(settingsFile, invalidJsonBytes);
        const cleanup = publish({ claudeDirs: [claudeDir], codexHomes: [codexHome] });
        expect(readFileSync(tomlFile).equals(invalidTomlBytes)).toBe(true);
        expect(readFileSync(settingsFile).equals(invalidJsonBytes)).toBe(true);
        expect(hasManagedNativeMcp(codexHome)).toBe(false);
        cleanup();
        expect(readFileSync(tomlFile).equals(invalidTomlBytes)).toBe(true);
        expect(readFileSync(settingsFile).equals(invalidJsonBytes)).toBe(true);
    });
    it("rejects symlinked directories/files and unsafe POSIX permissions while preserving safe modes", () => {
        const realTarget = mkDir(path.join(root, "real-codex"));
        const linkedCodex = path.join(root, "linked-codex");
        let createdLink = false;
        try {
            symlinkSync(realTarget, linkedCodex, process.platform === "win32" ? "junction" : "dir");
            createdLink = true;
        }
        catch {
            // Skip symlink creation if environment forbids it.
        }
        if (createdLink) {
            const cleanup = publish({ claudeDirs: [], codexHomes: [linkedCodex] });
            expect(existsSync(path.join(realTarget, "config.toml"))).toBe(false);
            expect(hasManagedNativeMcp(linkedCodex)).toBe(false);
            cleanup();
        }
        if (process.platform !== "win32") {
            const unsafeDir = mkDir(path.join(root, "unsafe-codex"));
            chmodSync(unsafeDir, 0o777);
            const cleanupUnsafe = publish({ claudeDirs: [], codexHomes: [unsafeDir] });
            expect(existsSync(path.join(unsafeDir, "config.toml"))).toBe(false);
            expect(hasManagedNativeMcp(unsafeDir)).toBe(false);
            cleanupUnsafe();
            const safeDir = mkDir(path.join(root, "safe-mode-codex"));
            const cfg = path.join(safeDir, "config.toml");
            writeFileSync(cfg, 'model = "gpt-5.4"\n', { mode: 0o644 });
            chmodSync(cfg, 0o644);
            const cleanupSafe = publish({ claudeDirs: [], codexHomes: [safeDir] });
            expect(statSync(cfg).mode & 0o777).toBe(0o644);
            cleanupSafe();
            expect(statSync(cfg).mode & 0o777).toBe(0o644);
        }
    });
});
