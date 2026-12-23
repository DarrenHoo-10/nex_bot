// Harness adapters and extensible contracts (workbench plan section 2).
//
// Each CLI harness is described in one registry (`HarnessAdapter`):
//   1. capabilities (`caps`) and declarative feature flags (`features`)
//   2. transcript record mapping strategy (`transcript`, shared by reader & search)
//   3. runtime execution hooks (`HarnessDriver`, plugged into CliAgentBridge)
//   4. pluggable session discovery sources (`HarnessSessionSource`)
//
// Adding a new harness only requires registering its adapter (plus optional
// launch/model/driver strategies when it diverges from the default terminal +
// JSONL template); Core, TranscriptReader, searchSessions and the UI stay
// engine-agnostic.
import path from "node:path";
import { agyRecordItems } from "./agy-native.ts";
import { claudeRecordToItems, codexRecordToItems, } from "./items.ts";
/** A session inside one of nex_bot's own herdr-core terminals: everything
 * works, because the terminal is ours. */
const terminalCaps = (session) => session.terminal ? { sendVia: "terminal", steer: true, interrupt: true, terminal: true, fork: "copy" } : none();
const none = () => ({ steer: false, interrupt: false, terminal: false, fork: "none" });
const CODEX_V2_MARK = Buffer.from('"item_completed"');
const claude = {
    id: "claude",
    label: "Claude Code",
    features: {
        probe: "cli",
        fork: true,
        modelPicker: true,
        screenPrompts: true,
        statusTurnFallback: true,
        transcriptTurnTails: false,
        hooks: true,
        unknownWriterCheck: false,
        configDirEnv: { variable: "CLAUDE_CONFIG_DIR", defaultSubdir: ".claude" },
    },
    transcript: {
        mapRecord: (record, ctx) => claudeRecordToItems(record, ctx),
        rewriteLocalImages: true,
        dedupeCompactionNotices: true,
        idPrefilter: true,
    },
    caps(session) {
        if (session.terminal)
            return terminalCaps(session);
        // Claude’s inbox takes “send now” for steering and stopping.
        if (session.sendVia === "inbox")
            return { sendVia: "inbox", steer: true, interrupt: true, terminal: false, fork: "copy" };
        return none();
    },
};
const codex = {
    id: "codex",
    label: "Codex",
    features: {
        probe: "cli",
        fork: true,
        modelPicker: true,
        screenPrompts: true,
        statusTurnFallback: false,
        transcriptTurnTails: true,
        hooks: false,
        unknownWriterCheck: true,
        configDirEnv: { variable: "CODEX_HOME", defaultSubdir: ".codex" },
    },
    transcript: {
        mapRecord: (record, ctx) => codexRecordToItems(record, ctx),
        alternateFormatMark: CODEX_V2_MARK,
        retryImageWithoutAlternateFormat: true,
        rewriteLocalImages: true,
        dedupeCompactionNotices: true,
        idPrefilter: true,
        searchRecord(record, ctx) {
            // v1 files carry text in response_item records, v2 files in event_msg item_completed
            const v2 = typeof record === "object" && record !== null && record.type === "event_msg";
            return codexRecordToItems(record, { ...ctx, codexV2: v2 }).items;
        },
    },
    caps(session) {
        if (session.terminal)
            return terminalCaps(session);
        // a thread loaded in a shared app-server daemon takes messages and steers
        // the running turn; there is no interrupt path through the daemon
        if (session.sendVia === "daemon")
            return { sendVia: "daemon", steer: true, interrupt: false, terminal: false, fork: "copy" };
        if (session.sendVia === "inbox")
            return { sendVia: "inbox", steer: false, interrupt: false, terminal: false, fork: "copy" };
        return none();
    },
};
const zcode = {
    id: "zcode",
    label: "ZCode",
    features: {
        probe: "directory",
        fork: false,
        modelPicker: true,
        screenPrompts: false,
        statusTurnFallback: false,
        transcriptTurnTails: false,
        hooks: false,
        unknownWriterCheck: false,
    },
    caps(session) {
        if (session.terminal)
            return terminalCaps(session);
        // a session the device's host channel has attached takes messages, guidance
        // and interrupts; without an attached host the sessions stay read-only
        if (session.sendVia === "host")
            return { sendVia: "host", steer: true, interrupt: true, terminal: false, fork: "none" };
        return none();
    },
};
const agy = {
    id: "agy",
    label: "Antigravity CLI",
    features: {
        probe: "cli",
        fork: false,
        modelPicker: true,
        screenPrompts: false,
        statusTurnFallback: true,
        transcriptTurnTails: false,
        hooks: false,
        unknownWriterCheck: false,
        configDirEnv: { variable: "ANTIGRAVITY_CLI_CONFIG_DIR", defaultSubdir: path.join(".gemini", "antigravity-cli"), alwaysExport: true },
    },
    transcript: {
        mapRecord: (record, ctx) => ({ items: agyRecordItems(record, ctx.fallbackTs) }),
        rewriteLocalImages: false,
        dedupeCompactionNotices: false,
        idPrefilter: false,
    },
    caps(session) {
        if (session.terminal)
            return { ...terminalCaps(session), fork: "none" };
        if (session.sendVia === "acp")
            return { sendVia: "acp", steer: true, interrupt: true, terminal: false, fork: "none" };
        return none();
    },
};
const BUILTIN_ADAPTERS = [claude, codex, zcode, agy];
/** Extensible registry of harness adapters; tests and plugins may instantiate
 * isolated registries or register overrides with a clean disposer. */
export class HarnessRegistry {
    adapters = new Map();
    constructor(initial = BUILTIN_ADAPTERS) {
        for (const adapter of initial)
            this.adapters.set(adapter.id, adapter);
    }
    get(engine) {
        return this.adapters.get(engine) ?? null;
    }
    all() {
        return [...this.adapters.values()];
    }
    register(adapter) {
        const previous = this.adapters.get(adapter.id);
        this.adapters.set(adapter.id, adapter);
        return () => {
            if (this.adapters.get(adapter.id) !== adapter)
                return;
            if (previous)
                this.adapters.set(adapter.id, previous);
            else
                this.adapters.delete(adapter.id);
        };
    }
}
const defaultRegistry = new HarnessRegistry();
export function createHarnessRegistry(initial = BUILTIN_ADAPTERS) {
    return new HarnessRegistry(initial);
}
export function registerHarness(adapter) {
    return defaultRegistry.register(adapter);
}
export function harnessFor(engine) {
    return defaultRegistry.get(engine);
}
export function allHarnesses() {
    return defaultRegistry.all();
}
const normalizeDir = (dir, platform) => {
    const resolved = (platform === "win32" ? path.win32 : path.posix).resolve(dir).replace(/[\\/]+$/, "");
    return platform === "win32" ? resolved.toLowerCase() : resolved;
};
/** Computes the engine-specific configDir environment override from the harness descriptor. */
export function harnessConfigEnv(engine, configDir, homedir, platform, registry = defaultRegistry) {
    const spec = registry.get(engine)?.features.configDirEnv;
    if (!spec || !configDir)
        return {};
    if (spec.alwaysExport)
        return { [spec.variable]: configDir };
    const fallback = (platform === "win32" ? path.win32 : path.posix).join(homedir, spec.defaultSubdir);
    return normalizeDir(configDir, platform) !== normalizeDir(fallback, platform) ? { [spec.variable]: configDir } : {};
}
