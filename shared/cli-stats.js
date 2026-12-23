// Shared contracts for NexAgent × TokenDance unified statistics and quota monitoring.
// Historical/aggregated metrics live in TokenDance; nex_bot Core proxies them via
// authenticated BFF routes and enriches device entries with Core device metadata.
export function isFreshQuotaSample(observed, now) {
    const age = now - observed;
    return age >= -5 * 60_000 && age < 30 * 60_000;
}
export function quotaHarnessId(id) {
    switch (id.toLowerCase()) {
        case "agy":
        case "antigravity-cli": return "antigravity";
        case "claude": return "claude-code";
        case "codex-cli": return "codex";
        case "z-code": return "zcode";
        default: return id.toLowerCase();
    }
}
export function quotaHarnessAccounts(devices) {
    const groups = new Map();
    for (const { installationId, deviceId, deviceName, agents } of devices) {
        for (const agent of agents) {
            const harnessId = quotaHarnessId(agent.harnessId);
            const group = groups.get(harnessId) ?? { harnessId, accounts: [] };
            groups.set(harnessId, group);
            if (!agent.accountId && !agent.windows.length && !["unlimited", "no_quota"].includes(agent.status)) {
                if (!group.latestUnread || (Date.parse(agent.observedAt) || 0) > (Date.parse(group.latestUnread.observedAt) || 0)) {
                    group.latestUnread = agent.status === "ok" || agent.status === "ready" ? { ...agent, status: "unavailable" } : agent;
                }
                continue;
            }
            const provider = harnessId === "zcode" ? agent.windows[0]?.provider : undefined;
            const id = agent.accountId ?? JSON.stringify([installationId, harnessId, provider]);
            const sources = agent.sources?.length ? agent.sources : [{ installationId, deviceId, deviceName }];
            group.accounts.push({ id, agent, sources });
        }
    }
    for (const { accounts } of groups.values()) {
        accounts.sort((a, b) => Number(!!b.agent.accountId) - Number(!!a.agent.accountId) || a.id.localeCompare(b.id));
    }
    return [...groups.values()].sort((a, b) => a.harnessId.localeCompare(b.harnessId));
}
export const COLLECTOR_ERROR_CODES = [
    "lock_held",
    "register_conflict",
    "register_unauthorized",
    "bootstrap_failed",
    "crashed",
];
export function isCollectorErrorCode(value) {
    return typeof value === "string" && COLLECTOR_ERROR_CODES.includes(value);
}
