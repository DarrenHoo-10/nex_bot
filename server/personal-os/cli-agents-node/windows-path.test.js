import { afterEach, describe, expect, it } from "vitest";
import { expandWindowsVars, mergeWindowsPath, refreshWindowsPath, registryPathValue, windowsCodexShellPath } from "./windows-path.ts";
describe("PowerShell discovery for Windows Codex hooks", () => {
    const runtime = "C:\\Users\\Example User\\.cache\\codex-runtimes\\codex-primary-runtime\\dependencies\\native\\powershell";
    const system = "C:\\Program Files\\PowerShell\\7";
    const base = { Path: "C:\\Tools;C:\\Windows", UserProfile: "C:\\Users\\Example User", ProgramFiles: "C:\\Program Files" };
    it("adds only the bundled PowerShell folder after the terminal shim and preserves both input environments", async () => {
        const launch = Object.freeze({ Path: "D:\\nex-bin;C:\\Tools;C:\\Windows", CODEX_HOME: "D:\\alternate" });
        const onlyBundled = async (file) => file === runtime + "\\pwsh.exe";
        expect(await windowsCodexShellPath(base, launch, onlyBundled)).toEqual({ Path: launch.Path + ";" + runtime });
        expect(await windowsCodexShellPath(base, {}, onlyBundled)).toEqual({ Path: base.Path + ";" + runtime });
        expect(base.Path).toBe("C:\\Tools;C:\\Windows");
    });
    it("prefers installed PowerShell over the bundle without displacing an existing PATH choice", async () => {
        const env = { ...base, PROGRAMW6432: base.ProgramFiles };
        const allPresent = async () => true;
        expect(await windowsCodexShellPath(env, { PATH: "D:\\custom-pwsh" }, allPresent))
            .toEqual({ PATH: "D:\\custom-pwsh;" + system });
        expect(await windowsCodexShellPath(env, { Path: '"c:\\PROGRAM FILES\\PowerShell\\7\\";C:\\Tools' }, allPresent))
            .toEqual({});
    });
    it("leaves the existing shell alone when candidates are missing, unreadable or not trusted install paths", async () => {
        expect(await windowsCodexShellPath(base, {}, async () => false)).toEqual({});
        const attempted = [];
        const env = { ...base, USERPROFILE: undefined, UserProfile: "..\\project", LOCALAPPDATA: "D:\\app;D:\\other" };
        expect(await windowsCodexShellPath(env, { CODEX_HOME: "D:\\project" }, async (file) => {
            attempted.push(file);
            throw new Error("unreadable");
        })).toEqual({});
        expect(attempted).toEqual([system + "\\pwsh.exe"]);
    });
});
describe("the PATH an installer wrote to the registry", () => {
    const env = { USERPROFILE: "C:\\Users\\me", LocalAppData: "C:\\Users\\me\\AppData\\Local" };
    it("expands %NAME% references case-insensitively and leaves unknown ones", () => {
        expect(expandWindowsVars("%UserProfile%\\.local\\bin;%LOCALAPPDATA%\\agy\\bin;%NOPE%\\x", env))
            .toBe("C:\\Users\\me\\.local\\bin;C:\\Users\\me\\AppData\\Local\\agy\\bin;%NOPE%\\x");
    });
    it("appends only the folders the PATH lacks, after the ones it has", () => {
        const current = "C:\\Windows\\System32;C:\\Users\\me\\.local\\bin\\";
        expect(mergeWindowsPath(current, ["%USERPROFILE%\\.local\\bin;C:\\Tools", "c:\\tools\\;relative\\dir;;C:\\Windows\\System32"], env))
            .toBe("C:\\Windows\\System32;C:\\Users\\me\\.local\\bin\\;C:\\Tools");
        expect(mergeWindowsPath("", ["C:\\A"], env)).toBe("C:\\A");
    });
    it("reads the Path value out of reg query output", () => {
        const output = "\r\nHKEY_CURRENT_USER\\Environment\r\n    Path    REG_EXPAND_SZ    %USERPROFILE%\\.local\\bin;C:\\Tools\r\n\r\n";
        expect(registryPathValue(output)).toBe("%USERPROFILE%\\.local\\bin;C:\\Tools");
        expect(registryPathValue("    Path    REG_SZ    C:\\A\r\n")).toBe("C:\\A");
        expect(registryPathValue("ERROR: The system was unable to find the specified registry key or value.")).toBeNull();
    });
    describe("refreshing this process's PATH", () => {
        const saved = process.env.PATH;
        afterEach(() => { process.env.PATH = saved; });
        it("adds the registry folders and survives a failed read", async () => {
            process.env.PATH = "C:\\Windows";
            await refreshWindowsPath(async (key) => (key.startsWith("HKCU") ? "C:\\Users\\me\\.local\\bin" : null));
            expect(process.env.PATH).toBe("C:\\Windows;C:\\Users\\me\\.local\\bin");
            await refreshWindowsPath(async () => { throw new Error("reg.exe missing"); });
            expect(process.env.PATH).toBe("C:\\Windows;C:\\Users\\me\\.local\\bin");
        });
    });
});
