import { randomBytes } from "node:crypto";
import { hash, now, text } from "../store.ts";
import { normalizeFeishuEvent } from "./transport.ts";
function object(v) { return v && typeof v === 'object' ? v : {}; }
/** One transport owner, account-scoped bindings. No application secret leaves its original vault. */
export class FeishuWorkspaceRouter {
    central;
    targets;
    constructor(central, targets) {
        this.central = central;
        this.targets = targets;
        central.db.exec(`CREATE TABLE IF NOT EXISTS feishu_account_bindings(app_id TEXT NOT NULL,tenant_key TEXT NOT NULL,open_id TEXT NOT NULL,issuer TEXT NOT NULL,subject TEXT NOT NULL,enabled INTEGER NOT NULL DEFAULT 1,version INTEGER NOT NULL DEFAULT 1,PRIMARY KEY(app_id,tenant_key,open_id),UNIQUE(app_id,tenant_key,issuer,subject)) STRICT;
      CREATE TABLE IF NOT EXISTS feishu_account_codes(code_hash TEXT PRIMARY KEY,app_id TEXT NOT NULL,issuer TEXT NOT NULL,subject TEXT NOT NULL,expires_at INTEGER NOT NULL,consumed_at INTEGER) STRICT;
      CREATE TABLE IF NOT EXISTS feishu_group_claims(app_id TEXT NOT NULL,tenant_key TEXT NOT NULL,chat_id TEXT NOT NULL,issuer TEXT NOT NULL,subject TEXT NOT NULL,actor_open_id TEXT NOT NULL,enabled INTEGER NOT NULL DEFAULT 1,PRIMARY KEY(app_id,tenant_key,chat_id)) STRICT;
      CREATE TABLE IF NOT EXISTS feishu_group_members(app_id TEXT NOT NULL,tenant_key TEXT NOT NULL,chat_id TEXT NOT NULL,open_id TEXT NOT NULL,seen_at INTEGER NOT NULL,PRIMARY KEY(app_id,tenant_key,chat_id,open_id)) STRICT;
      CREATE TABLE IF NOT EXISTS feishu_router_inbox(app_id TEXT NOT NULL,tenant_key TEXT NOT NULL,message_id TEXT NOT NULL,chat_id TEXT NOT NULL,payload TEXT NOT NULL,state TEXT NOT NULL DEFAULT 'pending',target_issuer TEXT,target_subject TEXT,binding_version INTEGER,actor_open_id TEXT,PRIMARY KEY(app_id,tenant_key,chat_id,message_id)) STRICT;`);
        const inboxColumns = new Set(central.all("PRAGMA table_info(feishu_router_inbox)").map(row => String(row.name)));
        if (!inboxColumns.has("target_issuer"))
            central.db.exec("ALTER TABLE feishu_router_inbox ADD COLUMN target_issuer TEXT;");
        if (!inboxColumns.has("target_subject"))
            central.db.exec("ALTER TABLE feishu_router_inbox ADD COLUMN target_subject TEXT;");
        if (!inboxColumns.has("binding_version"))
            central.db.exec("ALTER TABLE feishu_router_inbox ADD COLUMN binding_version INTEGER;");
        if (!inboxColumns.has("actor_open_id"))
            central.db.exec("ALTER TABLE feishu_router_inbox ADD COLUMN actor_open_id TEXT;");
        // Idempotent legacy inbox migration: extract group membership proofs, scrub historical terminal payloads,
        // and ignore unpinned legacy pending messages (except pending NEX- bind commands) so they can never route cross-account.
        central.transaction(() => {
            central.run(`INSERT OR IGNORE INTO feishu_group_members(app_id,tenant_key,chat_id,open_id,seen_at)
         SELECT app_id,tenant_key,chat_id,json_extract(payload,'$.sender.sender_id.open_id'),?
         FROM feishu_router_inbox
         WHERE payload<>'{}' AND json_valid(payload)=1
           AND json_extract(payload,'$.message.chat_type')='group'
           AND typeof(json_extract(payload,'$.sender.sender_id.open_id'))='text'
           AND json_extract(payload,'$.sender.sender_id.open_id')<>''`, now());
            central.run("UPDATE feishu_router_inbox SET payload='{}' WHERE state IN ('routed','ignored','bound') AND payload<>'{}'");
            const unpinned = central.all("SELECT app_id,tenant_key,chat_id,message_id,payload FROM feishu_router_inbox WHERE state='pending' AND (target_issuer IS NULL OR target_subject IS NULL)");
            for (const row of unpinned) {
                let isBindCode = false;
                try {
                    const parsed = JSON.parse(String(row.payload));
                    if (parsed?.message?.chat_type !== "group" && typeof parsed?.message?.content === "string") {
                        const msgText = String(JSON.parse(parsed.message.content)?.text ?? "").trim();
                        if (msgText.startsWith("NEX-"))
                            isBindCode = true;
                    }
                }
                catch { /* malformed payload */ }
                if (!isBindCode) {
                    central.run("UPDATE feishu_router_inbox SET state='ignored',payload='{}' WHERE app_id=? AND tenant_key=? AND chat_id=? AND message_id=?", row.app_id, row.tenant_key, row.chat_id, row.message_id);
                }
            }
        });
    }
    sharedAppId;
    inFlight = new Set();
    inflightKey(appId, tenantKey, chatId, messageId) { return `${appId}\0${tenantKey}\0${chatId}\0${messageId}`; }
    setSharedApp(appId) { this.sharedAppId = appId; }
    ownershipGuard;
    setOwnershipGuard(guard) { this.ownershipGuard = guard; for (const target of this.targets())
        target.feishu.setOwnershipGuard(guard); }
    identity(target) { return target.store.get("SELECT e.issuer,e.subject FROM external_identities e JOIN identity_provider p ON p.external_identity_id=e.id WHERE e.status='active'"); }
    target(binding) { return this.targets().find(t => { const i = this.identity(t); return i?.issuer === binding.issuer && i.subject === binding.subject; }); }
    source(appId) { return this.targets().find(t => !!t.store.get('SELECT app_id FROM personal_feishu_apps WHERE app_id=?', appId)); }
    app(appId) { const source = this.source(appId); return source?.store.get('SELECT a.*,c.enabled FROM personal_feishu_apps a JOIN personal_connectors c ON c.id=a.connector_id WHERE app_id=?', appId); }
    binding(target, appId) { const i = this.identity(target); return i ? this.central.get('SELECT * FROM feishu_account_bindings WHERE app_id=? AND issuer=? AND subject=? AND enabled=1', appId, i.issuer, i.subject) : undefined; }
    async authorized(target) {
        if (!target.identity || !this.identity(target))
            return false;
        for (const session of target.store.all("SELECT id FROM user_sessions WHERE protocol='native-v1' AND revoked_at IS NULL AND expires_at>?", now())) {
            if (await target.identity.authorizeTask({ authorized_session_id: session.id }, true))
                return true;
        }
        return await target.finance?.authorizeBoundOwner().catch(() => false) ?? false;
    }
    install(target) {
        if (this.ownershipGuard)
            target.feishu.setOwnershipGuard(this.ownershipGuard);
        target.feishu.setRouting({
            routeInbound: (appId, event, kind) => this.dispatch(appId, event, kind),
            sharedApp: (appId) => {
                if (appId !== this.sharedAppId)
                    return this.source(appId) === target ? undefined : { app_id: appId, enabled: 0 };
                const app = this.app(appId), binding = this.binding(target, appId);
                const identity = this.identity(target), claim = !binding && identity ? this.central.get('SELECT * FROM feishu_group_claims WHERE app_id=? AND issuer=? AND subject=? AND enabled=1', appId, identity.issuer, identity.subject) : undefined;
                // Return a disabled sentinel so a removed binding cannot fall back to local owner metadata.
                if (!app || !binding && !claim)
                    return { app_id: appId, enabled: 0 };
                return { app_id: appId, connector_id: app.connector_id, brand: app.brand, enabled: app.enabled, bot_id: target.agents.finance().botId, bot_open_id: app.bot_open_id, owner_open_id: binding?.open_id ?? claim.actor_open_id, tenant_key: binding?.tenant_key ?? claim.tenant_key, private_enabled: binding ? 1 : 0 };
            },
            sendRequest: async (appId, method, path, body, beforeSend) => {
                const source = this.source(appId);
                if (!source)
                    throw new Error('application_unavailable');
                // Direct credential operation avoids recursively resolving the shared-app facade.
                return source.feishu.requestWithCredentials(appId, method, path, body, beforeSend);
            },
            uploadImage: async (appId, bytes, mime, filename, beforeSend) => {
                const source = this.source(appId);
                if (!source)
                    throw new Error("application_unavailable");
                return source.feishu.uploadImageWithCredentials(appId, bytes, mime, filename, beforeSend);
            },
            destinationAllowed: (appId, actor, chatId, audience) => {
                if (appId !== this.sharedAppId)
                    return this.source(appId) === target;
                if (audience === 'private')
                    return this.binding(target, appId)?.open_id === actor;
                const claim = this.central.get('SELECT * FROM feishu_group_claims WHERE app_id=? AND chat_id=? AND enabled=1', appId, chatId);
                return !!claim && this.target(claim) === target;
            },
            authorizeActor: async (appId, actor, chatId, chatType) => {
                const binding = this.binding(target, appId), app = this.app(appId), source = this.source(appId);
                if (!app || app.enabled !== 1 || !source || !await source.feishu.channelAvailable(appId, 'receive'))
                    return false;
                if (appId !== this.sharedAppId)
                    return source === target && (chatType === 'group' || app.owner_open_id === actor);
                if (chatType === 'p2p')
                    return !!binding && binding.open_id === actor && await this.authorized(target);
                const claim = this.central.get('SELECT * FROM feishu_group_claims WHERE app_id=? AND chat_id=? AND enabled=1', appId, chatId);
                return !!claim && this.target(claim) === target;
            },
        });
    }
    appsFor(target) {
        const bindingRows = this.central.all('SELECT * FROM feishu_account_bindings WHERE enabled=1');
        return this.targets().flatMap(owner => owner.store.all("SELECT app_id,brand FROM personal_feishu_apps WHERE app_id=?", this.sharedAppId ?? "").map(app => {
            const binding = bindingRows.find(row => row.app_id === app.app_id && this.target(row) === target);
            return { appId: app.app_id, brand: app.brand, status: this.app(String(app.app_id))?.connection,
                canManageChannel: owner === target && owner.finance?.config?.managedAppId === app.app_id, bound: !!binding, tenantKey: binding?.tenant_key };
        }));
    }
    async startBinding(target, data) {
        const identity = this.identity(target), appId = text(data.appId, 100);
        if (appId !== this.sharedAppId)
            throw new Error("application_not_shared");
        const source = this.source(appId);
        if (!source || !await source.feishu.channelAvailable(appId, "bind"))
            throw new Error("channel_not_transferred");
        if (!identity || !this.app(appId))
            throw new Error('application_or_identity_unavailable');
        const code = 'NEX-' + randomBytes(18).toString('base64url'), expiresAt = now() + 10 * 60_000;
        this.central.insert('feishu_account_codes', { code_hash: hash(code), app_id: appId, issuer: identity.issuer, subject: identity.subject, expires_at: expiresAt, consumed_at: null });
        return { code, expiresAt };
    }
    unbind(target, data) {
        const binding = this.binding(target, text(data.appId, 100));
        if (!binding)
            throw new Error('binding_not_found');
        this.central.transaction(() => {
            this.central.run('UPDATE feishu_account_bindings SET enabled=0,version=version+1 WHERE app_id=? AND tenant_key=? AND open_id=?', binding.app_id, binding.tenant_key, binding.open_id);
            this.central.run('UPDATE feishu_account_codes SET consumed_at=? WHERE app_id=? AND issuer=? AND subject=? AND consumed_at IS NULL', now(), binding.app_id, binding.issuer, binding.subject);
            this.central.run("UPDATE feishu_router_inbox SET state='ignored',payload='{}' WHERE state='pending' AND ((target_issuer=? AND target_subject=?) OR (target_issuer IS NULL AND target_subject IS NULL AND app_id=? AND tenant_key=? AND actor_open_id=?))", binding.issuer, binding.subject, binding.app_id, binding.tenant_key, binding.open_id);
        });
        target.changed();
        // Group public responsibility and its subscriptions remain explicit; no other account inherits them.
        return { ok: true };
    }
    /** Permanently removes bindings, group claims, codes, and unshared memberships/inbox records for a deleted account. */
    purgeSubject(issuer, subject) {
        this.central.transaction(() => {
            const actors = new Map();
            for (const row of this.central.all('SELECT app_id,tenant_key,open_id FROM feishu_account_bindings WHERE issuer=? AND subject=?', issuer, subject)) {
                const appId = String(row.app_id), tenantKey = String(row.tenant_key), openId = String(row.open_id);
                actors.set(`${appId}\0${tenantKey}\0${openId}`, { app_id: appId, tenant_key: tenantKey, open_id: openId });
            }
            for (const row of this.central.all('SELECT app_id,tenant_key,actor_open_id FROM feishu_group_claims WHERE issuer=? AND subject=?', issuer, subject)) {
                const appId = String(row.app_id), tenantKey = String(row.tenant_key), openId = String(row.actor_open_id);
                actors.set(`${appId}\0${tenantKey}\0${openId}`, { app_id: appId, tenant_key: tenantKey, open_id: openId });
            }
            this.central.run('DELETE FROM feishu_account_codes WHERE issuer=? AND subject=?', issuer, subject);
            this.central.run('DELETE FROM feishu_group_claims WHERE issuer=? AND subject=?', issuer, subject);
            this.central.run('DELETE FROM feishu_account_bindings WHERE issuer=? AND subject=?', issuer, subject);
            // 1. Pinned inbox rows: strictly match the deleted (issuer, subject); never touch rows belonging to another subject.
            this.central.run("UPDATE feishu_router_inbox SET state='ignored',payload='{}',target_issuer=NULL,target_subject=NULL,binding_version=NULL,actor_open_id=NULL WHERE state='pending' AND target_issuer=? AND target_subject=?", issuer, subject);
            this.central.run("UPDATE feishu_router_inbox SET payload='{}',target_issuer=NULL,target_subject=NULL,binding_version=NULL,actor_open_id=NULL WHERE target_issuer=? AND target_subject=?", issuer, subject);
            // 2. Unpinned inbox rows and group membership proofs: only remove when this open_id is NOT actively bound to another account.
            for (const row of actors.values()) {
                const reboundElsewhere = this.central.get('SELECT 1 FROM feishu_account_bindings WHERE app_id=? AND tenant_key=? AND open_id=? AND enabled=1 AND (issuer<>? OR subject<>?)', row.app_id, row.tenant_key, row.open_id, issuer, subject);
                if (reboundElsewhere)
                    continue;
                this.central.run('DELETE FROM feishu_group_members WHERE app_id=? AND tenant_key=? AND open_id=?', row.app_id, row.tenant_key, row.open_id);
                this.central.run("UPDATE feishu_router_inbox SET state='ignored',payload='{}',actor_open_id=NULL WHERE state='pending' AND target_issuer IS NULL AND target_subject IS NULL AND app_id=? AND tenant_key=? AND actor_open_id=?", row.app_id, row.tenant_key, row.open_id);
                this.central.run("UPDATE feishu_router_inbox SET payload='{}',actor_open_id=NULL WHERE target_issuer IS NULL AND target_subject IS NULL AND app_id=? AND tenant_key=? AND actor_open_id=?", row.app_id, row.tenant_key, row.open_id);
            }
        });
    }
    async claim(target, data) {
        const appId = text(data.appId, 100), source = this.source(appId);
        if (!source || !await source.feishu.channelAvailable(appId, "bind"))
            throw new Error("channel_not_transferred");
        const binding = this.binding(target, appId), chatId = text(data.chatId, 200);
        if (!binding)
            throw new Error('binding_required');
        // Only a verified inbound event is sufficient membership evidence; arbitrary chat ids cannot claim a group.
        const membership = this.central.get('SELECT 1 FROM feishu_group_members WHERE app_id=? AND tenant_key=? AND chat_id=? AND open_id=?', binding.app_id, binding.tenant_key, chatId, binding.open_id)
            ?? this.central.get("SELECT message_id FROM feishu_router_inbox WHERE app_id=? AND tenant_key=? AND chat_id=? AND payload<>'{}' AND json_extract(payload,'$.sender.sender_id.open_id')=? AND json_extract(payload,'$.message.chat_type')='group'", binding.app_id, binding.tenant_key, chatId, binding.open_id);
        if (!membership)
            throw new Error('verified_group_membership_required');
        const old = this.central.get('SELECT * FROM feishu_group_claims WHERE app_id=? AND tenant_key=? AND chat_id=?', binding.app_id, binding.tenant_key, chatId);
        if (old && this.target(old) !== target)
            throw new Error('group_already_claimed');
        this.central.run('INSERT INTO feishu_group_claims(app_id,tenant_key,chat_id,issuer,subject,actor_open_id) VALUES(?,?,?,?,?,?) ON CONFLICT(app_id,tenant_key,chat_id) DO UPDATE SET enabled=1', binding.app_id, binding.tenant_key, chatId, binding.issuer, binding.subject, binding.open_id);
        return target.feishu.claimGroup({ appId: String(binding.app_id), chatId, actorOpenId: String(binding.open_id) });
    }
    async dispatch(appId, raw, kind, replay) {
        const ignoreReplay = () => {
            if (!replay)
                return;
            this.central.run("UPDATE feishu_router_inbox SET state='ignored',payload='{}' WHERE app_id=? AND tenant_key=? AND chat_id=? AND message_id=? AND state='pending'", replay.appId, replay.tenantKey, replay.chatId, replay.messageId);
        };
        if (replay && (!this.sharedAppId || appId !== this.sharedAppId)) {
            ignoreReplay();
            return;
        }
        const source = this.source(appId);
        if (!source || !await source.feishu.channelAvailable(appId, "receive"))
            throw new Error("channel_not_transferred");
        if (appId !== this.sharedAppId) {
            if (replay) {
                ignoreReplay();
                return;
            }
            return kind === 'card' ? source.feishu.handleCardAction(appId, raw) : source.feishu.receiveMessage(appId, raw);
        }
        const event = normalizeFeishuEvent(raw), sender = object(event.sender), operator = object(event.operator), message = object(event.message);
        const tenant = String(sender.tenant_key ?? operator.tenant_key ?? ''), actor = String(object(sender.sender_id).open_id ?? operator.open_id ?? '');
        if (!tenant || !actor || !this.app(appId))
            throw new Error('unverified_channel_identity');
        const knownTenant = this.central.get('SELECT tenant_key FROM feishu_account_bindings WHERE app_id=? LIMIT 1', appId);
        if (knownTenant && knownTenant.tenant_key !== tenant)
            throw new Error('tenant_mismatch');
        const header = object(object(raw).header);
        if (header.app_id && header.app_id !== appId)
            throw new Error('application_mismatch');
        let binding = this.central.get('SELECT * FROM feishu_account_bindings WHERE app_id=? AND tenant_key=? AND open_id=? AND enabled=1', appId, tenant, actor);
        if (kind === 'card') {
            const target = binding ? this.target(binding) : undefined;
            if (!target || !await this.authorized(target))
                return { toast: { type: 'error', content: '账号绑定已失效，请重新登录' } };
            return target.feishu.handleCardAction(appId, event);
        }
        const chatId = String(message.chat_id ?? ''), messageId = String(message.message_id ?? '');
        if (!chatId || !messageId || sender.sender_type !== 'user')
            return;
        const flightKey = this.inflightKey(appId, tenant, chatId, messageId);
        if (this.inFlight.has(flightKey))
            return;
        this.inFlight.add(flightKey);
        try {
            const finalizeInbox = (state) => {
                this.central.run("UPDATE feishu_router_inbox SET state=?,payload='{}' WHERE app_id=? AND tenant_key=? AND chat_id=? AND message_id=?", state, appId, tenant, chatId, messageId);
            };
            this.central.run('INSERT OR IGNORE INTO feishu_router_inbox(app_id,tenant_key,message_id,chat_id,payload,actor_open_id) VALUES(?,?,?,?,?,?)', appId, tenant, messageId, chatId, JSON.stringify(event), actor);
            const receipt = this.central.get('SELECT state,target_issuer,target_subject,binding_version FROM feishu_router_inbox WHERE app_id=? AND tenant_key=? AND chat_id=? AND message_id=?', appId, tenant, chatId, messageId);
            if (receipt?.state !== 'pending')
                return;
            const pinned = {
                targetIssuer: replay?.targetIssuer ?? (receipt.target_issuer ? String(receipt.target_issuer) : null),
                targetSubject: replay?.targetSubject ?? (receipt.target_subject ? String(receipt.target_subject) : null),
                bindingVersion: replay?.bindingVersion ?? (receipt.binding_version == null ? null : Number(receipt.binding_version)),
            };
            const isInboxStillPending = () => this.central.get('SELECT state FROM feishu_router_inbox WHERE app_id=? AND tenant_key=? AND chat_id=? AND message_id=?', appId, tenant, chatId, messageId)?.state === 'pending';
            let content = '';
            try {
                content = String(object(JSON.parse(String(message.content ?? '{}'))).text ?? '').trim();
            }
            catch { /* unsupported payload */ }
            if (message.chat_type !== 'group' && content.startsWith('NEX-')) {
                const candidate = this.central.get('SELECT * FROM feishu_account_codes WHERE code_hash=? AND app_id=? AND consumed_at IS NULL AND expires_at>?', hash(content), appId, now());
                if (candidate) {
                    const target = this.target(candidate);
                    if (!target || !await this.authorized(target))
                        throw new Error('account_session_required');
                    if (appId !== this.sharedAppId) {
                        finalizeInbox('ignored');
                        return;
                    }
                    const bound = this.central.transaction(() => {
                        const currentInbox = this.central.get('SELECT state FROM feishu_router_inbox WHERE app_id=? AND tenant_key=? AND chat_id=? AND message_id=?', appId, tenant, chatId, messageId);
                        if (currentInbox?.state !== 'pending')
                            return false;
                        const code = this.central.get('SELECT * FROM feishu_account_codes WHERE code_hash=? AND app_id=? AND consumed_at IS NULL AND expires_at>?', hash(content), appId, now());
                        if (!code)
                            throw new Error('bind_code_invalid');
                        const liveBinding = this.central.get('SELECT * FROM feishu_account_bindings WHERE app_id=? AND tenant_key=? AND open_id=? AND enabled=1', appId, tenant, actor);
                        if (liveBinding && (liveBinding.issuer !== code.issuer || liveBinding.subject !== code.subject))
                            throw new Error('actor_already_bound');
                        this.central.run('DELETE FROM feishu_account_bindings WHERE app_id=? AND tenant_key=? AND issuer=? AND subject=? AND enabled=0 AND open_id<>?', appId, tenant, code.issuer, code.subject, actor);
                        const upserted = this.central.run('INSERT INTO feishu_account_bindings(app_id,tenant_key,open_id,issuer,subject) VALUES(?,?,?,?,?) ON CONFLICT(app_id,tenant_key,open_id) DO UPDATE SET issuer=excluded.issuer,subject=excluded.subject,enabled=1,version=version+1 WHERE feishu_account_bindings.enabled=0 OR (feishu_account_bindings.issuer=excluded.issuer AND feishu_account_bindings.subject=excluded.subject)', appId, tenant, actor, code.issuer, code.subject);
                        if (Number(upserted.changes) !== 1)
                            throw new Error('actor_already_bound');
                        const consumed = this.central.run('UPDATE feishu_account_codes SET consumed_at=? WHERE code_hash=? AND consumed_at IS NULL', now(), code.code_hash);
                        if (Number(consumed.changes) !== 1)
                            throw new Error('bind_code_invalid');
                        this.central.run("UPDATE feishu_router_inbox SET state='bound',payload='{}' WHERE app_id=? AND tenant_key=? AND chat_id=? AND message_id=? AND state='pending'", appId, tenant, chatId, messageId);
                        return true;
                    });
                    if (bound)
                        target.changed();
                    return;
                }
                finalizeInbox('bound');
                return;
            }
            // A QR registration already proves the original owner's actor and current Core account association.
            if (!replay && !pinned.targetIssuer && !pinned.targetSubject && !binding && !this.central.get('SELECT app_id FROM feishu_account_bindings WHERE app_id=? AND tenant_key=? AND open_id=?', appId, tenant, actor)) {
                const source = this.source(appId), app = this.app(appId), identity = source ? this.identity(source) : undefined;
                if (source && identity && app?.owner_open_id === actor && await this.authorized(source)) {
                    if (appId !== this.sharedAppId) {
                        finalizeInbox('ignored');
                        return;
                    }
                    this.central.run('INSERT OR IGNORE INTO feishu_account_bindings(app_id,tenant_key,open_id,issuer,subject) VALUES(?,?,?,?,?)', appId, tenant, actor, identity.issuer, identity.subject);
                    binding = this.central.get('SELECT * FROM feishu_account_bindings WHERE app_id=? AND tenant_key=? AND open_id=? AND enabled=1', appId, tenant, actor);
                }
            }
            if (message.chat_type === 'group') {
                if (replay && (!pinned.targetIssuer || !pinned.targetSubject)) {
                    finalizeInbox('ignored');
                    return;
                }
                let claim = this.central.get('SELECT * FROM feishu_group_claims WHERE app_id=? AND tenant_key=? AND chat_id=? AND enabled=1', appId, tenant, chatId);
                if (pinned.targetIssuer || pinned.targetSubject) {
                    if (!claim || claim.issuer !== pinned.targetIssuer || claim.subject !== pinned.targetSubject) {
                        finalizeInbox('ignored');
                        return;
                    }
                }
                if (!isInboxStillPending())
                    return;
                // Record group membership only after inbox dedup/pending verification for live, non-replay events with an active binding or live claim.
                if (!replay && (binding || (claim && this.target(claim)))) {
                    this.central.run('INSERT INTO feishu_group_members(app_id,tenant_key,chat_id,open_id,seen_at) VALUES(?,?,?,?,?) ON CONFLICT(app_id,tenant_key,chat_id,open_id) DO UPDATE SET seen_at=excluded.seen_at', appId, tenant, chatId, actor, now());
                }
                if (!claim && !replay && binding) {
                    const candidateTarget = this.target(binding);
                    if (candidateTarget && await this.authorized(candidateTarget)) {
                        if (appId !== this.sharedAppId) {
                            finalizeInbox('ignored');
                            return;
                        }
                        const app = this.app(appId), mentioned = Array.isArray(message.mentions) && message.mentions.some(m => object(object(m).id).open_id === app?.bot_open_id);
                        if (mentioned) {
                            await this.claim(candidateTarget, { appId, chatId });
                            claim = this.central.get('SELECT * FROM feishu_group_claims WHERE app_id=? AND tenant_key=? AND chat_id=? AND enabled=1', appId, tenant, chatId);
                        }
                    }
                }
                if (claim) {
                    this.central.run("UPDATE feishu_router_inbox SET target_issuer=COALESCE(target_issuer,?),target_subject=COALESCE(target_subject,?) WHERE app_id=? AND tenant_key=? AND chat_id=? AND message_id=? AND state='pending'", claim.issuer, claim.subject, appId, tenant, chatId, messageId);
                }
                if (appId !== this.sharedAppId) {
                    finalizeInbox('ignored');
                    return;
                }
                const liveClaim = this.central.get('SELECT * FROM feishu_group_claims WHERE app_id=? AND tenant_key=? AND chat_id=? AND enabled=1', appId, tenant, chatId);
                const expectedIssuer = pinned.targetIssuer ?? (claim ? String(claim.issuer) : null);
                const expectedSubject = pinned.targetSubject ?? (claim ? String(claim.subject) : null);
                if (!isInboxStillPending())
                    return;
                if (!liveClaim || !expectedIssuer || !expectedSubject || liveClaim.issuer !== expectedIssuer || liveClaim.subject !== expectedSubject) {
                    finalizeInbox('ignored');
                    return;
                }
                const target = this.target(liveClaim);
                if (!target) {
                    finalizeInbox('ignored');
                    return;
                }
                target.feishu.receiveMessage(appId, event);
                finalizeInbox('routed');
                return;
            }
            if (replay && (!pinned.targetIssuer || !pinned.targetSubject)) {
                finalizeInbox('ignored');
                return;
            }
            if (pinned.targetIssuer || pinned.targetSubject) {
                if (!binding || binding.issuer !== pinned.targetIssuer || binding.subject !== pinned.targetSubject || (pinned.bindingVersion != null && Number(binding.version) !== pinned.bindingVersion)) {
                    finalizeInbox('ignored');
                    return;
                }
            }
            else if (binding) {
                this.central.run("UPDATE feishu_router_inbox SET target_issuer=COALESCE(target_issuer,?),target_subject=COALESCE(target_subject,?),binding_version=COALESCE(binding_version,?),actor_open_id=COALESCE(actor_open_id,?) WHERE app_id=? AND tenant_key=? AND chat_id=? AND message_id=? AND state='pending'", binding.issuer, binding.subject, binding.version, actor, appId, tenant, chatId, messageId);
            }
            const expectedIssuer = pinned.targetIssuer ?? (binding ? String(binding.issuer) : null);
            const expectedSubject = pinned.targetSubject ?? (binding ? String(binding.subject) : null);
            const expectedVersion = pinned.bindingVersion ?? (binding ? Number(binding.version) : null);
            const target = binding ? this.target(binding) : undefined;
            if (target && !await this.authorized(target))
                throw new Error('account_session_required');
            if (appId !== this.sharedAppId) {
                finalizeInbox('ignored');
                return;
            }
            // Recheck inbox state and live binding atomically after async authorization so an in-flight unbind/delete cannot be bypassed.
            if (!isInboxStillPending())
                return;
            const liveBinding = this.central.get('SELECT * FROM feishu_account_bindings WHERE app_id=? AND tenant_key=? AND open_id=? AND enabled=1', appId, tenant, actor);
            if (!liveBinding || !expectedIssuer || !expectedSubject || liveBinding.issuer !== expectedIssuer || liveBinding.subject !== expectedSubject || (expectedVersion != null && Number(liveBinding.version) !== expectedVersion)) {
                finalizeInbox('ignored');
                return;
            }
            const liveTarget = this.target(liveBinding);
            if (!liveTarget) {
                finalizeInbox('ignored');
                return;
            }
            liveTarget.feishu.receiveMessage(appId, event);
            finalizeInbox('routed');
        }
        finally {
            this.inFlight.delete(flightKey);
        }
    }
    async recover() {
        for (const row of this.central.all("SELECT * FROM feishu_router_inbox WHERE state='pending'")) {
            const appId = String(row.app_id), tenantKey = String(row.tenant_key), chatId = String(row.chat_id), messageId = String(row.message_id);
            if (this.inFlight.has(this.inflightKey(appId, tenantKey, chatId, messageId)))
                continue;
            const ignoreRow = () => {
                this.central.run("UPDATE feishu_router_inbox SET state='ignored',payload='{}' WHERE app_id=? AND tenant_key=? AND chat_id=? AND message_id=? AND state='pending'", appId, tenantKey, chatId, messageId);
            };
            if (!this.sharedAppId || appId !== this.sharedAppId) {
                ignoreRow();
                continue;
            }
            let parsed;
            try {
                parsed = JSON.parse(String(row.payload));
                if (!parsed || typeof parsed !== 'object' || Object.keys(parsed).length === 0) {
                    ignoreRow();
                    continue;
                }
            }
            catch {
                ignoreRow();
                continue;
            }
            try {
                await this.dispatch(appId, parsed, 'message', {
                    appId,
                    tenantKey,
                    chatId,
                    messageId,
                    targetIssuer: row.target_issuer ? String(row.target_issuer) : null,
                    targetSubject: row.target_subject ? String(row.target_subject) : null,
                    bindingVersion: row.binding_version == null ? null : Number(row.binding_version),
                });
            }
            catch { /* preserved for explicit identity recovery */ }
        }
    }
}
