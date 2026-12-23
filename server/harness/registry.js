// Provider instance registry — port of upstream's ProviderInstanceRegistryLive
// behavior, minus Effect: config map → live instances; unknown driver or
// config-decode failure becomes an UNAVAILABLE SHADOW SNAPSHOT instead of a
// startup failure (that behavior is what makes settings forward/backward
// compatible — do not remove it); dispose tears an instance down without
// touching its siblings.
import { findCliCandidates } from "../env-path.ts";
import { installNpmEngine, npmAvailable, serverInstallFor } from "../engine-install.ts";
/** The driver's install descriptor plus what this machine can do about it. */
function withServerInstall(install, npmPresent) {
    const server = install ? serverInstallFor(install, npmPresent) : null;
    return server ? { ...install, server } : install;
}
/** The `cli` field off a driver's default config, when it has one — the
 * placeholder an override input shows when nothing is set. */
function cliDefaultOf(driver) {
    if (!driver)
        return undefined;
    try {
        const cfg = driver.defaultConfig();
        return typeof cfg?.cli === "string" ? cfg.cli : undefined;
    }
    catch {
        return undefined;
    }
}
/** Raw `config.cli` straight from disk — shadow snapshots can't decode, so
 * this is the only faithful way to echo back what was configured. */
function cliOfRaw(raw) {
    const cli = raw?.cli;
    return typeof cli === "string" && cli ? cli : undefined;
}
export class ProviderRegistry {
    byId = new Map();
    /** decoded per-instance `cli` overrides, for describe() — drivers spawn
     * from their own config; this map only reports what was configured */
    cliByInstance = new Map();
    /** What describe() last read of each live instance. A turn's start checks
     * a thread's own engine against it without waiting on that engine's CLI. */
    lastSnapshots = new Map();
    driversByKind;
    /** Where Settings-driven npm installs go; the data directory by default. */
    enginesBaseDir;
    /** Whether npm is on this machine; injectable because the PATH scan also
     * looks in standard install locations, which tests cannot empty. */
    npmPresent;
    constructor(drivers, options = {}) {
        this.enginesBaseDir = options.enginesBaseDir;
        this.npmPresent = options.npmAvailable ?? npmAvailable;
        this.driversByKind = new Map(drivers.map((d) => [d.driverKind, d]));
    }
    async load(configs, decorate) {
        // Create instances concurrently: a driver's create may probe its CLI with
        // a multi-second timeout, and N slow CLIs must not queue on each other.
        // Each entry resolves to the RegistryEntry it becomes — a create or
        // decode failure stays local to its instance, exactly as before.
        const loaded = await Promise.all(Object.entries(configs).map(async ([instanceId, entry]) => {
            const ready = await this.createEntry(instanceId, entry, decorate);
            // Usable as soon as it is ready, not after the slowest CLI.
            this.byId.set(instanceId, ready);
            return ready;
        }));
        // Config order, not completion order: entries()/describe() are the UI's
        // list and must not shuffle when a slow CLI lands last. An entry that a
        // dispose replaced or removed meanwhile is no longer this load's to place.
        for (const entry of loaded) {
            if (this.byId.get(entry.instanceId) !== entry)
                continue;
            this.byId.delete(entry.instanceId);
            this.byId.set(entry.instanceId, entry);
        }
    }
    async createEntry(instanceId, entry, decorate) {
        // Account edits replace only their own process/session state.
        await this.dispose(instanceId);
        const driver = this.driversByKind.get(entry.driver);
        if (!driver) {
            return {
                instanceId,
                shadow: {
                    instanceId,
                    driverKind: entry.driver,
                    displayName: entry.displayName,
                    cli: cliOfRaw(entry.config),
                    shadow: true,
                    reason: `unknown driver "${entry.driver}" — kept as configured, unavailable here`,
                },
            };
        }
        try {
            const config = entry.config === undefined ? driver.defaultConfig() : driver.decodeConfig(entry.config);
            // Override detection is on the RAW config, never the decoded one:
            // decodeConfig fills in the driver default ("claude", "codex", …),
            // so reading `cli` there would flag every instance as overridden.
            const rawCli = cliOfRaw(entry.config);
            if (rawCli)
                this.cliByInstance.set(instanceId, rawCli);
            const live = await driver.create({
                instanceId,
                displayName: entry.displayName ?? driver.metadata.displayName,
                environment: entry.environment ?? {},
                enabled: entry.enabled ?? true,
                config,
            });
            return { instanceId, live: decorate ? decorate(live) : live };
        }
        catch (e) {
            return {
                instanceId,
                shadow: {
                    instanceId,
                    driverKind: entry.driver,
                    displayName: entry.displayName ?? driver.metadata.displayName,
                    cli: cliOfRaw(entry.config),
                    shadow: true,
                    reason: e instanceof Error ? e.message : String(e),
                },
            };
        }
    }
    get(instanceId) {
        return this.byId.get(instanceId)?.live ?? null;
    }
    /** The snapshot describe() last read of this live instance; absent before
     * the first read, or for an instance that is not live. */
    lastSnapshot(instanceId) {
        return this.byId.get(instanceId)?.live ? this.lastSnapshots.get(instanceId) : undefined;
    }
    /** How the instance's driver is presented and paid for (EngineAccess). */
    access(instanceId) {
        const entry = this.byId.get(instanceId);
        return entry ? this.driversByKind.get(entry.shadow?.driverKind ?? entry.live.driverKind)?.metadata.access ?? "subscription" : undefined;
    }
    /** The configured executable for instance-scoped maintenance actions.
     * This deliberately comes from the registry/config, never an HTTP body. */
    cliTarget(instanceId) {
        const entry = this.byId.get(instanceId);
        if (!entry)
            return null;
        const driverKind = entry.shadow?.driverKind ?? entry.live.driverKind;
        const driver = this.driversByKind.get(driverKind);
        return {
            driverKind,
            cli: this.cliByInstance.get(instanceId) ?? entry.shadow?.cli ?? cliDefaultOf(driver) ?? null,
        };
    }
    entries() {
        return [...this.byId.values()];
    }
    instances() {
        return [...this.byId.values()].flatMap((e) => (e.live ? [e.live] : []));
    }
    async refreshModels(instanceId) {
        const instance = this.get(instanceId);
        if (!instance)
            return false;
        await instance.refreshModels?.();
        return true;
    }
    /** A driver's own installer (a managed download) first; otherwise the
     * app's npm prefix, when the driver's install one-liner is an npm package
     * and npm is on PATH. False means Settings has nothing to offer here. */
    async installRuntime(instanceId) {
        const entry = this.byId.get(instanceId);
        if (!entry)
            return false;
        if (entry.live?.installRuntime) {
            await entry.live.installRuntime();
            return true;
        }
        const driver = this.driversByKind.get(entry.shadow?.driverKind ?? entry.live.driverKind);
        const server = serverInstallFor(driver?.install, this.npmPresent());
        if (!server)
            return false;
        await installNpmEngine(server.package, { baseDir: this.enginesBaseDir, cli: cliDefaultOf(driver) });
        return true;
    }
    async startAuthentication(instanceId) {
        const instance = this.get(instanceId);
        return instance?.startAuthentication ? instance.startAuthentication() : null;
    }
    async getAuthentication(instanceId, flowId) {
        const instance = this.get(instanceId);
        return instance?.getAuthentication ? instance.getAuthentication(flowId) : null;
    }
    async completeAuthentication(instanceId, flowId, callbackUrl) {
        const instance = this.get(instanceId);
        if (!instance?.completeAuthentication)
            return false;
        await instance.completeAuthentication(flowId, callbackUrl);
        return true;
    }
    async cancelAuthentication(instanceId) {
        const instance = this.get(instanceId);
        if (!instance?.cancelAuthentication)
            return false;
        await instance.cancelAuthentication();
        return true;
    }
    /** instance snapshots for the model picker: id, driver, models, health */
    async describe() {
        // Multiple instances may share a driver. Scan each default binary once
        // per response instead of repeating filesystem work for every row.
        const candidatesByName = new Map();
        const candidatesFor = (driver) => {
            const name = cliDefaultOf(driver);
            if (!name)
                return [];
            const cached = candidatesByName.get(name);
            if (cached)
                return cached;
            const found = findCliCandidates(name);
            candidatesByName.set(name, found);
            return found;
        };
        const npmPresent = this.npmPresent();
        return Promise.all(this.entries().map(async (entry) => {
            const driver = this.driversByKind.get(entry.shadow?.driverKind ?? entry.live.driverKind);
            if (entry.shadow) {
                return {
                    instanceId: entry.instanceId,
                    driverKind: entry.shadow.driverKind,
                    displayName: entry.shadow.displayName ?? entry.shadow.driverKind,
                    snapshot: { state: "unavailable", reason: entry.shadow.reason },
                    models: { default: "", options: [] },
                    capabilities: { computerMcp: false, agentsMcp: false, localComputerMcp: false },
                    // an unknown driver has no driver record, hence no install path
                    access: driver?.metadata.access ?? "subscription",
                    install: withServerInstall(driver?.install, npmPresent),
                    cli: entry.shadow.cli,
                    cliDefault: cliDefaultOf(driver),
                    // a shadow is exactly the "your CLI is broken, pick another"
                    // case where the detected-path dropdown matters most
                    cliCandidates: candidatesFor(driver),
                };
            }
            const inst = entry.live;
            let snapshot;
            try {
                snapshot = await inst.snapshot();
            }
            catch (e) {
                snapshot = { state: "unavailable", reason: e instanceof Error ? e.message : String(e) };
            }
            // Only while this is still the live instance: a reload may have
            // replaced it during the read.
            if (this.byId.get(inst.instanceId)?.live === inst)
                this.lastSnapshots.set(inst.instanceId, snapshot);
            return {
                instanceId: inst.instanceId,
                driverKind: inst.driverKind,
                displayName: inst.displayName ?? inst.driverKind,
                snapshot,
                models: inst.models,
                capabilities: {
                    computerMcp: inst.adapter.capabilities.computerMcp === true,
                    agentsMcp: inst.adapter.capabilities.agentsMcp === true,
                    composioMcp: inst.adapter.capabilities.composioMcp === true,
                    phoneMcp: inst.adapter.capabilities.phoneMcp === true,
                    browserMcp: inst.adapter.capabilities.browserMcp === true,
                    images: inst.adapter.capabilities.images === true,
                    effortLevels: inst.adapter.capabilities.effortLevels,
                    modelVariants: inst.adapter.capabilities.modelVariants === true,
                    queueing: inst.adapter.capabilities.queueing === true,
                    localComputerMcp: inst.adapter.capabilities.localComputerMcp === true,
                    approvalReview: inst.reviewPermission !== undefined,
                },
                access: driver?.metadata.access ?? "subscription",
                install: withServerInstall(driver?.install, npmPresent),
                authentication: inst.startAuthentication
                    ? {
                        method: inst.authenticationMethod ?? (inst.getAuthentication && inst.completeAuthentication
                            ? "paste-code" // a link to open, then a code pasted back (Claude)
                            : inst.getAuthentication
                                ? "device-code" // a code to enter at the provider's page (Codex)
                                : "browser"), // a link and a callback URL (managed engines)
                        // the browser may remove the stored sign-in to switch accounts
                        signOut: inst.signOut !== undefined,
                    }
                    : undefined,
                cli: this.cliByInstance.get(inst.instanceId),
                cliDefault: cliDefaultOf(driver),
                // every copy of the driver's default binary on the augmented PATH —
                // the dropdown's "detected" entries. Snapshotted per describe() so a
                // newly installed CLI shows up on the next refresh.
                cliCandidates: candidatesFor(driver),
            };
        }));
    }
    async disposeAll() {
        await Promise.allSettled(this.instances().map((i) => i.dispose()));
        this.byId.clear();
        this.cliByInstance.clear();
        this.lastSnapshots.clear();
    }
    async dispose(instanceId) {
        const entry = this.byId.get(instanceId);
        this.byId.delete(instanceId);
        this.cliByInstance.delete(instanceId);
        this.lastSnapshots.delete(instanceId);
        await entry?.live?.dispose();
    }
}
