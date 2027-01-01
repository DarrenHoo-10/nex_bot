package com.nexorai.nexbot.notifications

import com.nexorai.nexbot.core.CliStreamRelay
import com.nexorai.nexbot.core.CoreClient
import com.nexorai.nexbot.sync.Repository
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.cancelChildren
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import okhttp3.OkHttpClient
import org.json.JSONArray
import org.json.JSONObject

internal data class CliSessionSnapshot(
    val key: String,
    val state: String,
    val online: Boolean,
    val hidden: Boolean,
    val archived: Boolean,
    val forkOf: String? = null,
    val sideOf: String? = null,
    val mobileNotify: Boolean? = null,
    val lastActivityAt: Long = 0L,
)

internal data class WorkerCard(val id: String, val preview: String)

internal data class CliAttentionSnapshot(
    val key: String,
    val phase: String,
    val since: Long,
    val hasDispatch: Boolean = false,
    val mobileTitle: String? = null,
    val mobilePreview: String? = null,
    val workerCards: List<WorkerCard> = emptyList(),
    val mobileSilent: Boolean = false,
    val request: NotificationRequestMeta? = null,
    val durationMs: Long? = null,
)

internal data class CliRequestSnapshot(
    val id: String,
    val key: String,
    val kind: String,
    val hasSecret: Boolean = false,
    val mobilePreview: String? = null,
    val expiresAt: Long = 0L,
    val mobileTitle: String? = null,
    val quick: Boolean? = null,
    val command: Boolean? = null,
)

internal data class CliNotificationEvent(
    val sessionKey: String,
    val title: String,
    val body: String,
    val eventId: String,
    val passive: Boolean = false,
    val stage: String? = null,
    val request: NotificationRequestMeta? = null,
    val durationMs: Long? = null,
)

/**
 * Pure main-session notification tracker for Android.
 *
 * Strict eligibility: Android only allows Agent notifications when Core explicitly
 * sets `mobileNotify === true`, and also excludes `forkOf`, `sideOf`, `hidden`,
 * `archived`, and dispatched sessions. Initial snapshots (everything before the
 * first `pong` following `sub.list`) seed state without notifying.
 */
internal class CliNotificationTracker(
    private val clock: () -> Long = System::currentTimeMillis,
) {
    // Every live card suppresses a generic needs_you. Only new, unclassified cards
    // retain their notification content while waiting for a batched list delta.
    private data class PendingRequest(val expiresAt: Long, var unclassified: CliRequestSnapshot?)

    private val sessions = mutableMapOf<String, CliSessionSnapshot>()
    private val attentionPhases = mutableMapOf<String, String>()
    private val workingStartedAt = mutableMapOf<String, Long>()
    private val pendingRequestsByKey = mutableMapOf<String, MutableMap<String, PendingRequest>>()
    private val knownEvents = LinkedHashSet<String>()
    private val withdrawnSessions = LinkedHashSet<String>()
    private var seeded = false

    fun drainWithdrawnSessions(): List<String> {
        if (withdrawnSessions.isEmpty()) return emptyList()
        val result = withdrawnSessions.toList()
        withdrawnSessions.clear()
        return result
    }

    fun onFrame(text: String): List<CliNotificationEvent> {
        val obj = runCatching { JSONObject(text) }.getOrNull() ?: return emptyList()
        return when (obj.optString("type")) {
            "pong" -> {
                seeded = true
                emptyList()
            }
            "list" -> {
                val parsed = parseSessions(obj.optJSONArray("sessions"))
                onList(parsed)
            }
            "list.delta" -> {
                val upserts = parseSessions(obj.optJSONArray("upserts"))
                val removes = parseStringList(obj.optJSONArray("removes"))
                onListDelta(upserts, removes)
            }
            "attention" -> {
                onAttention(parseAttention(obj.optJSONArray("sessions")) +
                    parseAttention(obj.optJSONArray("mobileCompletions")))
            }
            "requests" -> {
                val key = obj.optString("key")
                val requests = parseRequests(obj.optJSONArray("requests"), fallbackKey = key)
                onRequests(key, requests)
            }
            "request.resolved" -> {
                val key = obj.optString("key")
                val id = obj.optString("id")
                onRequestResolved(key, id)
                emptyList()
            }
            else -> emptyList()
        }
    }

    internal fun onSeedComplete() {
        seeded = true
    }

    internal fun onList(rows: List<CliSessionSnapshot>): List<CliNotificationEvent> {
        sessions.clear()
        return onListDelta(rows, emptyList())
    }

    internal fun onRequests(key: String, requests: List<CliRequestSnapshot>): List<CliNotificationEvent> {
        if (key.isBlank()) return emptyList()
        // A requests frame replaces the entire queue for this session. A repeated
        // snapshot must neither lose a deferred card nor re-arm one already seen.
        val previous = pendingRequestsByKey.remove(key)
        val active = linkedMapOf<String, PendingRequest>()
        for (request in requests) {
            if (request.id.isBlank() || request.key != key) continue
            val fresh = previous?.get(request.id)?.let { it.unclassified != null } ?: rememberEvent("request:" + request.id)
            val notify = seeded && fresh && attentionPhases[key] != "dispatched"
            active[request.id] = PendingRequest(request.expiresAt, if (notify) request else null)
        }
        if (active.isEmpty()) {
            if (seeded && !previous.isNullOrEmpty()) withdrawnSessions.add(key)
            return emptyList()
        }
        pendingRequestsByKey[key] = active
        return listOfNotNull(takeCard(key))
    }

    private fun activeRequests(key: String): Collection<PendingRequest> {
        val active = pendingRequestsByKey[key] ?: return emptyList()
        val now = clock()
        active.values.removeAll { it.expiresAt != 0L && it.expiresAt <= now }
        if (active.isEmpty()) pendingRequestsByKey.remove(key)
        return active.values
    }

    private fun takeCard(key: String): CliNotificationEvent? {
        val active = activeRequests(key)
        val session = sessions[key] ?: return null
        val latest = active.lastOrNull { it.unclassified != null }?.unclassified ?: return null
        // Once classified, even a muted/offline card must never replay on an upsert.
        active.forEach { it.unclassified = null }
        if (!isMobileNotifyEligible(session) || !session.online || !rememberEvent("card:" + latest.id)) return null
        val body = when {
            latest.hasSecret || latest.kind.startsWith("secret-") -> if (latest.kind == "secret-fill") "请填写密钥" else "允许使用密钥吗？"
            latest.kind == "question" -> latest.mobilePreview ?: "有个问题等你确认"
            latest.kind == "plan" -> latest.mobilePreview ?: "方案已整理好，可以开始吗？"
            else -> latest.mobilePreview ?: "有一项操作待你批准"
        }
        val normalizedKind = when {
            latest.hasSecret || latest.kind.startsWith("secret-") -> "secret"
            latest.kind == "question" -> "question"
            latest.kind == "permission" -> "permission"
            else -> latest.kind
        }
        val meta = NotificationRequestMeta(
            id = latest.id,
            kind = normalizedKind,
            // Safety gate: never infer quick=true; keep Core's explicit boolean only.
            quick = if (normalizedKind == "permission" && latest.quick == true) true else null,
            command = latest.command,
        )
        return CliNotificationEvent(
            sessionKey = key,
            title = notificationTitle(latest.mobileTitle),
            body = body,
            eventId = "card:${latest.id}",
            stage = "needs_you",
            request = meta,
        )
    }

    internal fun onRequestResolved(key: String, id: String) {
        if (key.isBlank() || id.isBlank()) return
        val active = pendingRequestsByKey[key]
        active?.remove(id)
        if (active == null || active.isEmpty()) {
            pendingRequestsByKey.remove(key)
            if (seeded) withdrawnSessions.add(key)
        }
    }

    internal fun onAttention(views: List<CliAttentionSnapshot>): List<CliNotificationEvent> {
        val events = mutableListOf<CliNotificationEvent>()
        val nextPhases = HashMap<String, String>(views.size)
        for (view in views) {
            if (view.key.isBlank()) continue
            if (view.phase == "working") {
                workingStartedAt.putIfAbsent(view.key, if (view.since > 0L) view.since else clock())
            } else if (view.phase != "done") {
                workingStartedAt.remove(view.key)
            }
            if (view.hasDispatch) {
                pendingRequestsByKey[view.key]?.values?.forEach { it.unclassified = null }
                nextPhases[view.key] = "dispatched"
            } else {
                nextPhases[view.key] = attentionPhaseKey(view)
                for (card in view.workerCards) {
                    // The worker's own requests frame is silent and can arrive first.
                    if (!rememberEvent("card:" + card.id) || !seeded || !isMobileNotifyEligible(sessions[view.key])) continue
                    events.add(CliNotificationEvent(view.key, notificationTitle(view.mobileTitle), card.preview, "card:${card.id}", stage = "needs_you"))
                }
            }
        }
        if (seeded) {
            for ((prevKey, prevFp) in attentionPhases) {
                val prevNotifiable = prevFp.startsWith("needs_you:") || prevFp.startsWith("decide:") ||
                    prevFp.startsWith("asked:") || prevFp.startsWith("error:") || prevFp.startsWith("done:")
                val nextFp = nextPhases[prevKey]
                val stillNotifiable = nextFp != null && (
                    nextFp.startsWith("needs_you:") || nextFp.startsWith("decide:") ||
                        nextFp.startsWith("asked:") || nextFp.startsWith("error:") || nextFp.startsWith("done:")
                    )
                if (prevNotifiable && !stillNotifiable && activeRequests(prevKey).isEmpty()) {
                    withdrawnSessions.add(prevKey)
                }
            }
        }
        for (view in views) {
            if (view.key.isBlank() || view.hasDispatch || view.phase !in NOTIFIABLE_PHASES) continue
            val nextFp = nextPhases[view.key] ?: continue
            val eventId = "att:${view.key}:$nextFp"
            if (!rememberEvent(eventId) || !seeded || view.mobileSilent) continue
            if (attentionPhases[view.key] == nextFp) continue
            val session = sessions[view.key] ?: continue
            if (!isMobileNotifyEligible(session)) continue
            if (view.phase == "needs_you") {
                if (view.workerCards.isNotEmpty() || !session.online || session.state != "waiting") continue
                if (activeRequests(view.key).isNotEmpty()) continue
            }
            val durationMs = if (view.phase == "done") {
                view.durationMs ?: workingStartedAt.remove(view.key)?.let { started -> (clock() - started).coerceAtLeast(0L) }
            } else {
                null
            }
            val body = when (view.phase) {
                "error" -> view.mobilePreview?.let { formatErrorPreview(it) } ?: "运行出错"
                "asked" -> view.mobilePreview ?: "有个问题等你确认"
                "decide" -> view.mobilePreview ?: "需要你拍板"
                "done" -> view.mobilePreview ?: "查看最新回复"
                "needs_you" -> view.mobilePreview ?: "需要你确认一下"
                else -> continue
            }
            events.add(
                CliNotificationEvent(
                    sessionKey = view.key,
                    title = notificationTitle(view.mobileTitle),
                    passive = view.phase == "done",
                    body = body,
                    eventId = eventId,
                    stage = view.phase,
                    request = view.request?.takeIf { view.phase == "needs_you" },
                    durationMs = durationMs,
                ),
            )
        }
        attentionPhases.clear()
        attentionPhases.putAll(nextPhases)
        return events
    }

    internal fun onListDelta(
        upserts: List<CliSessionSnapshot>,
        removes: List<String>,
    ): List<CliNotificationEvent> {
        for (removedKey in removes) {
            sessions.remove(removedKey)
            attentionPhases.remove(removedKey)
            workingStartedAt.remove(removedKey)
            pendingRequestsByKey.remove(removedKey)
            if (seeded) withdrawnSessions.add(removedKey)
        }
        // A list update may classify a previously received card, but a waiting
        // state alone is never enough: it may be held for automated review.
        for (session in upserts) sessions[session.key] = session
        return upserts.mapNotNull { takeCard(it.key) }
    }

    private fun notificationTitle(mobileTitle: String?): String =
        sanitizeNotificationLine(mobileTitle, "Agent 会话", 60)

    private fun rememberEvent(id: String): Boolean {
        if (!knownEvents.add(id)) return false
        if (knownEvents.size > MAX_KNOWN_EVENTS) {
            val oldest = knownEvents.iterator().next()
            knownEvents.remove(oldest)
        }
        return true
    }

    companion object {
        private val NOTIFIABLE_PHASES = setOf("error", "needs_you", "decide", "asked", "done")
        private val ERROR_CUE = Regex("(?:^(?:出错|错误|失败|异常)[：:]|(?:未完成|未能|出错|失败|异常|中断|超时|不足|无效|拒绝|断开|过期|受限|无法))")
        private const val MAX_KNOWN_EVENTS = 2048

        private fun formatErrorPreview(preview: String): String =
            if (ERROR_CUE.containsMatchIn(preview)) preview else "出错：$preview"

        internal fun isMobileNotifyEligible(session: CliSessionSnapshot?): Boolean =
            session != null &&
                session.mobileNotify == true &&
                session.forkOf.isNullOrBlank() &&
                session.sideOf.isNullOrBlank() &&
                !session.hidden &&
                !session.archived

        internal fun attentionPhaseKey(view: CliAttentionSnapshot): String = when (view.phase) {
            "needs_you", "decide", "error", "done", "asked" -> "${view.phase}:${view.since}"
            else -> view.phase
        }

        internal fun parseRequestMeta(obj: JSONObject?): NotificationRequestMeta? {
            if (obj == null) return null
            val id = optNullableString(obj, "id") ?: return null
            val kind = optNullableString(obj, "kind") ?: return null
            return NotificationRequestMeta(
                id = id,
                kind = kind,
                quick = optNullableBoolean(obj, "quick"),
                command = optNullableBoolean(obj, "command"),
                hash = optNullableString(obj, "hash"),
            )
        }

        internal fun filterForRules(
            event: CliNotificationEvent,
            rules: NotificationRules,
            nowMs: Long,
        ): Pair<CliNotificationEvent, Boolean>? {
            val isCompletion = event.passive || event.stage == "done"
            val quiet = rules.isQuietAt(nowMs)
            if (isCompletion) {
                if (quiet) return null
                return when (rules.completion) {
                    NotificationRules.Completion.Off -> null
                    NotificationRules.Completion.Long -> {
                        val dur = event.durationMs
                        if (dur != null && dur < NotificationRules.Completion.LONG_TURN_MS) null
                        else event to false
                    }
                    NotificationRules.Completion.Always -> event to false
                }
            }
            if (!rules.attention) return null
            return event to quiet
        }

        private fun optNullableBoolean(obj: JSONObject, name: String): Boolean? {
            if (!obj.has(name) || obj.isNull(name)) return null
            val raw = obj.opt(name)
            return raw as? Boolean
        }

        private fun optNullableString(obj: JSONObject, name: String): String? {
            if (!obj.has(name) || obj.isNull(name)) return null
            return obj.optString(name).takeIf { it.isNotBlank() }
        }

        private fun parseSessions(array: JSONArray?): List<CliSessionSnapshot> {
            if (array == null) return emptyList()
            val out = ArrayList<CliSessionSnapshot>(array.length())
            for (index in 0 until array.length()) {
                val item = array.optJSONObject(index) ?: continue
                val key = item.optString("key")
                if (key.isBlank()) continue
                out.add(
                    CliSessionSnapshot(
                        key = key,
                        state = item.optString("state"),
                        online = item.optBoolean("online", false),
                        hidden = item.optBoolean("hidden", false),
                        archived = item.optBoolean("archived", false),
                        forkOf = optNullableString(item, "forkOf"),
                        sideOf = optNullableString(item, "sideOf"),
                        mobileNotify = optNullableBoolean(item, "mobileNotify"),
                        lastActivityAt = item.optLong("lastActivityAt", 0L),
                    ),
                )
            }
            return out
        }

        private fun parseAttention(array: JSONArray?): List<CliAttentionSnapshot> {
            if (array == null) return emptyList()
            val out = ArrayList<CliAttentionSnapshot>(array.length())
            for (index in 0 until array.length()) {
                val item = array.optJSONObject(index) ?: continue
                val key = item.optString("key")
                val phase = item.optString("phase")
                if (key.isBlank() || phase.isBlank()) continue
                out.add(
                    CliAttentionSnapshot(
                        key = key,
                        phase = phase,
                        since = item.optLong("since", 0L),
                        mobileTitle = optNullableString(item, "mobileTitle"),
                        mobilePreview = optNullableString(item, "mobilePreview"),
                        hasDispatch = item.has("dispatch") && !item.isNull("dispatch"),
                        mobileSilent = item.optBoolean("mobileSilent", false),
                        request = parseRequestMeta(item.optJSONObject("request")),
                        durationMs = if (item.has("turnDurationMs") && !item.isNull("turnDurationMs")) {
                            item.optLong("turnDurationMs")
                        } else if (item.has("durationMs") && !item.isNull("durationMs")) {
                            item.optLong("durationMs")
                        } else {
                            null
                        },
                        workerCards = buildList {
                            val cards = item.optJSONArray("workerCards") ?: return@buildList
                            for (i in 0 until cards.length()) {
                                val card = cards.optJSONObject(i) ?: continue
                                val id = optNullableString(card, "id") ?: continue
                                val preview = optNullableString(card, "preview") ?: continue
                                add(WorkerCard(id, preview))
                            }
                        },
                    ),
                )
            }
            return out
        }

        private fun parseRequests(array: JSONArray?, fallbackKey: String): List<CliRequestSnapshot> {
            if (array == null) return emptyList()
            val out = ArrayList<CliRequestSnapshot>(array.length())
            for (index in 0 until array.length()) {
                val item = array.optJSONObject(index) ?: continue
                val id = item.optString("id")
                if (id.isBlank()) continue
                val key = item.optString("key").ifBlank { fallbackKey }
                out.add(
                    CliRequestSnapshot(
                        id = id,
                        key = key,
                        kind = item.optString("kind"),
                        mobileTitle = optNullableString(item, "mobileTitle"),
                        mobilePreview = optNullableString(item, "mobilePreview"),
                        hasSecret = item.has("secret") && !item.isNull("secret"),
                        expiresAt = item.optLong("expiresAt", 0L),
                        quick = optNullableBoolean(item, "quick"),
                        command = optNullableBoolean(item, "command"),
                    ),
                )
            }
            return out
        }

        private fun parseStringList(array: JSONArray?): List<String> {
            if (array == null) return emptyList()
            val out = ArrayList<String>(array.length())
            for (index in 0 until array.length()) {
                val value = array.optString(index)
                if (value.isNotBlank()) out.add(value)
            }
            return out
        }
    }
}

/**
 * The WebView closes its sockets on pause. Keep a list-only subscription for
 * the lifetime of the signed-in Repository session so background completions
 * continue to reach the system notification tray after the main stream pauses.
 * Each connection has an independent baseline and owns its pending callbacks.
 */
internal class CliNotificationMonitor(
    private val repository: Repository,
    private val notifier: Notifier,
    private val scope: CoroutineScope,
    private val http: OkHttpClient = CoreClient.defaultHttp(),
) {
    private data class Target(val digest: String, val epoch: Long)
    private var observer: Job? = null

    fun start() {
        if (observer != null) return
        observer = scope.launch {
            combine(repository.state, repository.notificationRules, repository.sessionStreamEpoch) { state, rules, epoch ->
                val conn = state.connection
                val wantsCli = rules.attention || rules.completion != NotificationRules.Completion.Off
                if (!wantsCli || conn == null || state.phase != Repository.Phase.Ready) null
                else notificationAccountDigest(conn.origin, conn.publicCoreId, conn.sessionId)?.let { Target(it, epoch) }
            }.distinctUntilChanged().collectLatest { target ->
                if (target == null) return@collectLatest
                var attempt = 0
                while (isActive) {
                    repository.awaitRefreshIfInFlight()
                    val snap = repository.currentSessionSnapshot() ?: break
                    if (!repository.isSameAccountDigest(target.digest)) break
                    val code = listen(snap, target.digest)
                    if (code == CliStreamRelay.CLOSE_UNAUTHORIZED) break
                    if (code == CliStreamRelay.CLOSE_NORMAL) attempt = 0
                    delay((1_000L shl attempt).coerceAtMost(15_000L))
                    attempt = (attempt + 1).coerceAtMost(4)
                }
            }
        }
    }

    fun stop() {
        observer?.cancel()
        observer = null
    }

    private suspend fun listen(snap: Repository.SessionSnapshot, digest: String): Int = coroutineScope {
        val owner = this
        val id = "notifications"
        val done = CompletableDeferred<Int>()
        val tracker = CliNotificationTracker()
        lateinit var relay: CliStreamRelay
        val sink = object : CliStreamRelay.Sink {
            override fun opened(id: String) {
                relay.sendText(id, """{"type":"sub.list"}""")
                owner.launch {
                    while (isActive && !done.isCompleted) {
                        relay.sendText(id, """{"type":"ping"}""")
                        delay(20_000L)
                    }
                }
            }
            override fun text(id: String, text: String) {
                val events = tracker.onFrame(text)
                val withdrawn = tracker.drainWithdrawnSessions()
                if (events.isEmpty() && withdrawn.isEmpty()) return
                owner.launch {
                    if (done.isCompleted || !repository.isSameAccountDigest(digest)) return@launch
                    for (key in withdrawn) {
                        notifier.cancelCliSession(key)
                    }
                    val rules = repository.notificationRules.value
                    val nowMs = System.currentTimeMillis()
                    for (event in events) {
                        val (allowed, silent) = CliNotificationTracker.filterForRules(event, rules, nowMs) ?: continue
                        if (!repository.isCliSessionSuppressedInForeground(allowed.sessionKey)) {
                            notifier.cliSession(
                                sessionKey = allowed.sessionKey,
                                title = allowed.title,
                                body = allowed.body,
                                accountDigest = digest,
                                eventId = allowed.eventId,
                                passive = allowed.passive,
                                stage = allowed.stage,
                                request = allowed.request,
                                silent = silent,
                            )
                        }
                    }
                }
            }
            override fun binary(id: String, base64: String) = Unit
            override fun closed(id: String, code: Int) { done.complete(code) }
        }
        relay = CliStreamRelay(snap.origin, { snap.token }, sink, http)
        try {
            relay.open(id)
            done.await()
        } finally {
            relay.close(id, CliStreamRelay.CLOSE_GOING_AWAY)
            coroutineContext.cancelChildren()
        }
    }
}
