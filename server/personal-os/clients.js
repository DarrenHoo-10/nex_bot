import { randomBytes, randomUUID } from "node:crypto";
import { hash, now, text } from "./store.ts";
/** Maximum concurrent active client sessions kept per user/workspace; older idle ones are evicted. */
export const MAX_ACTIVE_CLIENT_SESSIONS = 10;
// Client identity is separate from the DCP execution credential. Local-owner
// mode is an adapter to the same user_sessions contract as future native login.
export class ClientIdentity {
    store;
    publicCoreId;
    /** Session IDs currently attached to live online device executors; evicted only as a last resort. */
    protectedSessionIds;
    /** Fires after local-mode login evicts an excess session so active streams and phone links close. */
    onSessionEvicted;
    constructor(store, publicCoreId) {
        this.store = store;
        this.publicCoreId = publicCoreId;
    }
    coreId() { return this.publicCoreId ?? String(this.store.get("SELECT core_id FROM workspaces WHERE id=?", this.store.workspace).core_id); }
    authenticate(token) {
        if (!token || token.length > 200)
            return undefined;
        const session = this.store.get("SELECT s.*,c.name client_name FROM user_sessions s LEFT JOIN client_sessions c ON c.session_id=s.id JOIN memberships m ON m.workspace_id=s.workspace_id AND m.user_id=s.user_id JOIN users u ON u.id=s.user_id JOIN workspaces w ON w.id=s.workspace_id WHERE s.token_hash=? AND s.revoked_at IS NULL AND s.expires_at>? AND s.workspace_id=? AND s.user_id=? AND m.status='active' AND u.status='active' AND w.status='active'", hash(token), now(), this.store.workspace, this.store.owner);
        if (session?.client_name)
            this.store.run("UPDATE client_sessions SET last_seen_at=? WHERE session_id=? AND last_seen_at<?", now(), session.id, now() - 60_000);
        return session;
    }
    authenticateTokenSession(sessionId) {
        return this.store.get("SELECT s.*,c.name client_name FROM user_sessions s LEFT JOIN client_sessions c ON c.session_id=s.id JOIN memberships m ON m.workspace_id=s.workspace_id AND m.user_id=s.user_id JOIN users u ON u.id=s.user_id JOIN workspaces w ON w.id=s.workspace_id WHERE s.id=? AND s.revoked_at IS NULL AND s.expires_at>? AND s.workspace_id=? AND s.user_id=? AND m.status='active' AND u.status='active' AND w.status='active'", sessionId, now(), this.store.workspace, this.store.owner);
    }
    invite(name) {
        const token = randomBytes(24).toString("base64url"), inviteId = randomUUID(), expiresAt = now() + 10 * 60_000;
        this.store.insert("client_invites", { id: inviteId, token_hash: hash(token), name: text(name, 80), expires_at: expiresAt, created_at: now() });
        return { id: inviteId, code: token, expiresAt, coreId: this.coreId() };
    }
    /**
     * Enforces the active client session cap inside an open transaction right after inserting a new session.
     * Evicts least-recently-active sessions first, preferring sessions not attached to live online devices.
     */
    evictExcessSessions(keepSessionId, maxSessions = MAX_ACTIVE_CLIENT_SESSIONS) {
        const active = this.store.all(`SELECT s.id,s.upstream_session_ref,c.last_seen_at,s.created_at
       FROM client_sessions c
       JOIN user_sessions s ON s.id=c.session_id
       WHERE s.workspace_id=? AND s.user_id=? AND s.revoked_at IS NULL AND s.expires_at>?
       ORDER BY COALESCE(c.last_seen_at,s.created_at) ASC, s.created_at ASC, s.id ASC`, this.store.workspace, this.store.owner, now());
        if (active.length <= maxSessions)
            return [];
        const excess = active.length - maxSessions;
        const candidates = active.filter((row) => String(row.id) !== keepSessionId);
        const protectedIds = this.protectedSessionIds?.() ?? new Set();
        const unprotected = [];
        const protectedRows = [];
        for (const row of candidates) {
            if (protectedIds.has(String(row.id)))
                protectedRows.push(row);
            else
                unprotected.push(row);
        }
        const evicted = [...unprotected, ...protectedRows].slice(0, excess);
        const at = now();
        for (const row of evicted) {
            this.store.run("UPDATE user_sessions SET revoked_at=?,version=version+1 WHERE id=? AND revoked_at IS NULL", at, row.id);
        }
        return evicted;
    }
    login(code, name) {
        const token = randomBytes(32).toString("base64url"), sessionId = randomUUID(), expiresAt = now() + 30 * 86_400_000;
        let evicted = [];
        this.store.transaction(() => {
            const invite = this.store.get("SELECT * FROM client_invites WHERE token_hash=? AND consumed_at IS NULL AND expires_at>?", hash(text(code, 100)), now());
            if (!invite)
                throw new Error("连接码无效或已过期，请在主设备重新生成");
            this.store.run("UPDATE client_invites SET consumed_at=? WHERE id=?", now(), invite.id);
            this.store.insert("user_sessions", { id: sessionId, workspace_id: this.store.workspace, user_id: this.store.owner, token_hash: hash(token), protocol: "local", revocation_mode: "local", created_at: now(), expires_at: expiresAt });
            this.store.insert("client_sessions", { session_id: sessionId, name: text(name ?? invite.name, 80), last_seen_at: now() });
            evicted = this.evictExcessSessions(sessionId);
        });
        for (const row of evicted)
            this.onSessionEvicted?.(String(row.id));
        return { token, sessionId, expiresAt, coreId: this.coreId(), protocol: "local", version: 1 };
    }
    list() {
        return this.store.all("SELECT c.session_id,c.name,c.client_instance_hash,c.last_seen_at,s.created_at,s.expires_at,s.revoked_at FROM client_sessions c JOIN user_sessions s ON s.id=c.session_id WHERE s.workspace_id=? AND s.user_id=? AND s.revoked_at IS NULL AND s.expires_at>? ORDER BY s.created_at DESC", this.store.workspace, this.store.owner, now());
    }
    revoke(sessionId) {
        if (!this.store.get("SELECT session_id FROM client_sessions WHERE session_id=?", sessionId))
            throw new Error("客户端会话不存在");
        this.store.run("UPDATE user_sessions SET revoked_at=?,version=version+1 WHERE id=? AND revoked_at IS NULL", now(), sessionId);
    }
    rename(sessionId, rawName) {
        if (!this.store.get("SELECT session_id FROM client_sessions WHERE session_id=?", sessionId))
            throw new Error("客户端会话不存在");
        const next = typeof rawName === "string" ? rawName.replace(/[\r\n\t\p{Cc}]/gu, " ").trim().slice(0, 80) : "";
        if (!next)
            throw new Error("请输入设备名称");
        this.store.run("UPDATE client_sessions SET name=? WHERE session_id=?", next, sessionId);
        return next;
    }
}
