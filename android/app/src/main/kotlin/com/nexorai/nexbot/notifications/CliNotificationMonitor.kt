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
    val title: String,
    val state: String,
    val online: Boolean,
    val hidden: Boolean,
    val archived: Boolean,
    val forkOf: String? = null,
    val sideOf: String? = null,
    val mobileNotify: Boolean? = null,
    val lastActivityAt: Long = 0L,
)

internal data class CliAttentionSnapshot(
    val key: String,
    val phase: String,
    val since: Long,
    val hasDispatch: Boolean = false,
    val mobileTitle: String? = null,
    val mobilePreview: String? = null,
)

internal data class CliRequestSnapshot(
    val id: String,
    val key: String,
    val kind: String,
    val hasSecret: Boolean = false,
    val mobilePreview: String? = null,
    val expiresAt: Long = 0L,
)

internal data class CliNotificationEvent(
    val sessionKey: String,
    val title: String,
    val body: String,
    val eventId: String,
    val passive: Boolean = false,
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
    private val sessions = mutableMapOf<String, CliSessionSnapshot>()
    private val workbenchTitles = mutableMapOf<String, String>()
    private val attentionPhases = mutableMapOf<String, String>()
    private val pendingRequestsByKey = mutableMapOf<String, MutableSet<String>>()
    private val knownRequestIds = LinkedHashSet<String>()
    private var seeded = false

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
            "workbench" -> {
                onWorkbench(parseWorkbenchTitles(obj.optJSONArray("sessions")))
                emptyList()
            }
            "attention" -> {
                onAttention(parseAttention(obj.optJSONArray("sessions")))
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
        for (row in rows) {
            sessions[row.key] = row
        }
        return emptyList()
    }

    internal fun onWorkbench(titles: Map<String, String>) {
        workbenchTitles.clear()
        workbenchTitles.putAll(titles)
    }

    internal fun onRequests(key: String, requests: List<CliRequestSnapshot>): List<CliNotificationEvent> {
        val now = clock()
        val activeIds = requests
            .filter { it.id.isNotBlank() && (it.expiresAt == 0L || it.expiresAt > now) }
            .mapTo(mutableSetOf()) { it.id }
        if (key.isNotBlank()) {
            if (activeIds.isEmpty()) pendingRequestsByKey.remove(key)
            else pendingRequestsByKey[key] = activeIds
        }
        val fresh = mutableListOf<CliRequestSnapshot>()
        for (request in requests) {
            if (request.id.isBlank()) continue
            val isNew = rememberRequestId(request.id)
            if (isNew && (request.expiresAt == 0L || request.expiresAt > now)) {
                fresh.add(request)
            }
        }
        if (!seeded || fresh.isEmpty()) return emptyList()
        val latest = fresh.last()
        if (latest.key != key || attentionPhases[key] == "dispatched") return emptyList()
        val targetKey = key
        val session = sessions[targetKey] ?: return emptyList()
        if (!isMobileNotifyEligible(session) || !session.online) return emptyList()
        val body = when {
            latest.hasSecret || latest.kind.startsWith("secret-") -> if (latest.kind == "secret-fill") "请填写密钥" else "允许使用密钥吗？"
            latest.kind == "question" -> latest.mobilePreview ?: "有个问题等你确认"
            latest.kind == "plan" -> latest.mobilePreview ?: "方案已整理好，可以开始吗？"
            else -> latest.mobilePreview ?: "有一项操作待你批准"
        }
        return listOf(
            CliNotificationEvent(
                sessionKey = targetKey,
                title = resolveTitle(targetKey, session),
                body = body,
                eventId = "card:${latest.id}",
            ),
        )
    }

    internal fun onRequestResolved(key: String, id: String) {
        if (key.isBlank() || id.isBlank()) return
        val active = pendingRequestsByKey[key] ?: return
        active.remove(id)
        if (active.isEmpty()) pendingRequestsByKey.remove(key)
    }

    internal fun onAttention(views: List<CliAttentionSnapshot>): List<CliNotificationEvent> {
        val nextPhases = HashMap<String, String>(views.size)
        for (view in views) {
            if (view.key.isNotBlank()) nextPhases[view.key] = if (view.hasDispatch) "dispatched" else attentionPhaseKey(view)
        }
        if (!seeded) {
            attentionPhases.clear()
            attentionPhases.putAll(nextPhases)
            return emptyList()
        }
        val events = mutableListOf<CliNotificationEvent>()
        for (view in views) {
            if (view.key.isBlank() || view.hasDispatch) continue
            if (view.phase !in NOTIFIABLE_PHASES) continue
            val nextFp = nextPhases[view.key] ?: continue
            if (attentionPhases[view.key] == nextFp) continue
            val session = sessions[view.key] ?: continue
            if (!isMobileNotifyEligible(session)) continue
            if (view.phase == "needs_you") {
                if (!session.online || session.state != "waiting") continue
                if (!pendingRequestsByKey[view.key].isNullOrEmpty()) continue
            }
            val body = when (view.phase) {
                "error" -> view.mobilePreview?.let { formatErrorPreview(it) } ?: "运行出错"
                "asked" -> view.mobilePreview ?: "有个问题等你确认"
                "done" -> view.mobilePreview ?: "查看最新回复"
                "needs_you" -> view.mobilePreview ?: "需要你确认一下"
                else -> continue
            }
            events.add(
                CliNotificationEvent(
                    sessionKey = view.key,
                    title = view.mobileTitle ?: resolveTitle(view.key, session),
                    passive = view.phase == "done",
                    body = body,
                    eventId = "att:${view.key}:$nextFp",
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
            pendingRequestsByKey.remove(removedKey)
            workbenchTitles.remove(removedKey)
        }
        // Only Core attention knows whether a waiting session is held for
        // automated review. List deltas on their own must never alert.
        for (session in upserts) sessions[session.key] = session
        return emptyList()
    }

    private fun resolveTitle(key: String, session: CliSessionSnapshot): String {
        val preferred = workbenchTitles[key]?.takeIf { it.isNotBlank() } ?: session.title
        return sanitizeNotificationLine(preferred, "Agent 会话", 60)
    }

    private fun rememberRequestId(id: String): Boolean {
        if (!knownRequestIds.add(id)) return false
        if (knownRequestIds.size > MAX_KNOWN_REQUESTS) {
            val oldest = knownRequestIds.iterator().next()
            knownRequestIds.remove(oldest)
        }
        return true
    }

    companion object {
        private val NOTIFIABLE_PHASES = setOf("error", "needs_you", "asked", "done")
        private val ERROR_CUE = Regex("(?:^(?:出错|错误|失败|异常)[：:]|(?:未完成|未能|出错|失败|异常|中断|超时|不足|无效|拒绝|断开|过期|受限|无法))")
        private const val MAX_KNOWN_REQUESTS = 2048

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
            "needs_you", "error", "done", "asked" -> "${view.phase}:${view.since}"
            else -> view.phase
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
                        title = item.optString("title"),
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

        private fun parseWorkbenchTitles(array: JSONArray?): Map<String, String> {
            if (array == null) return emptyMap()
            val out = HashMap<String, String>(array.length())
            for (index in 0 until array.length()) {
                val item = array.optJSONObject(index) ?: continue
                val key = optNullableString(item, "sessionKey") ?: continue
                val title = optNullableString(item, "title") ?: continue
                out[key] = title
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
                        mobilePreview = optNullableString(item, "mobilePreview"),
                        hasSecret = item.has("secret") && !item.isNull("secret"),
                        expiresAt = item.optLong("expiresAt", 0L),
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
 * the lifetime of Repository's live stream, including its background grace.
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
            combine(repository.state, repository.liveStreamActive, repository.cliNotificationsEnabled,
                repository.sessionStreamEpoch) { state, live, enabled, epoch ->
                val conn = state.connection
                if (!live || !enabled || conn == null || state.phase != Repository.Phase.Ready) null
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
                if (events.isEmpty()) return
                owner.launch {
                    if (done.isCompleted || !repository.cliNotificationsEnabled.value ||
                        !repository.liveStreamActive.value || !repository.isSameAccountDigest(digest)) return@launch
                    for (event in events) {
                        if (!repository.isCliSessionSuppressedInForeground(event.sessionKey)) {
                            notifier.cliSession(event.sessionKey, event.title, event.body, digest, event.eventId, event.passive)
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
