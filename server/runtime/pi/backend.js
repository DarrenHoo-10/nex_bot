export function resolveBackend(env) {
    const raw = env.NEX_BACKEND;
    if (raw === undefined || raw === "" || raw === "legacy")
        return "legacy";
    if (raw === "personal-os")
        return "personal-os";
    throw new Error(`Unknown NEX_BACKEND: ${raw}`);
}
