export function makeFakeDriver(opts = {}) {
    const kind = opts.kind ?? "fake";
    const handle = {
        created: new Map(),
        decodedConfigs: [],
        disposed: [],
        driver: {
            driverKind: kind,
            metadata: { displayName: `Fake ${kind}` },
            models: { default: `${kind}-1`, options: [{ id: `${kind}-1`, label: `${kind} one` }] },
            decodeConfig(raw) {
                if (raw && typeof raw === "object" && raw.bad) {
                    throw new Error(`${kind}: bad config`);
                }
                handle.decodedConfigs.push(raw);
                return (raw ?? {});
            },
            defaultConfig: () => ({ isDefault: true }),
            async create(input) {
                if (opts.failCreate)
                    throw new Error(opts.failCreate);
                const listeners = new Set();
                const emit = (event) => {
                    for (const l of Array.from(listeners))
                        l(event);
                };
                const instance = {
                    instanceId: input.instanceId,
                    driverKind: kind,
                    displayName: input.displayName,
                    enabled: input.enabled,
                    models: handle.driver.models,
                    snapshot: async () => {
                        if (opts.failSnapshot)
                            throw new Error(opts.failSnapshot);
                        return { state: "available", version: "0.0.0-fake" };
                    },
                    adapter: {
                        provider: kind,
                        capabilities: { sessionModelSwitch: "unsupported", effortLevels: opts.effortLevels },
                        sendTurn: async () => ({ turnId: "fake-turn" }),
                        interruptTurn: async () => { },
                        respondToRequest: async () => "unavailable", // this engine has no asks to answer
                        hasSession: () => false,
                        stopAll: async () => { },
                        onEvent: (listener) => {
                            listeners.add(listener);
                            return () => listeners.delete(listener);
                        },
                    },
                    dispose: async () => {
                        handle.disposed.push(input.instanceId);
                        listeners.clear();
                    },
                };
                handle.created.set(input.instanceId, { instance, emit });
                return instance;
            },
        },
    };
    return handle;
}
