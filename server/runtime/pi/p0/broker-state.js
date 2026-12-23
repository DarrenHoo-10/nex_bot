export function sourceKey(source) {
    return JSON.stringify([source.runtimeSessionId, source.assistantEntryId, source.providerToolCallId]);
}
export function recordBrokerCall(state, source, params) {
    const key = sourceKey(source);
    const argumentsJson = JSON.stringify({ label: params.label });
    const existing = state.calls[key];
    if (existing) {
        if (existing.argumentsJson !== argumentsJson)
            throw new Error("tool source reused with different arguments");
        return { callId: existing.callId, deduped: true };
    }
    const callId = `core-call-${++state.count}`;
    state.calls[key] = { callId, argumentsJson };
    return { callId, deduped: false };
}
