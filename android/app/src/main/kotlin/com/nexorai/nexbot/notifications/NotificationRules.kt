package com.nexorai.nexbot.notifications

import android.os.Build
import org.json.JSONObject
import java.time.Instant
import java.time.ZoneId

/**
 * Per-workspace Android notification rules mirroring iOS `MobileNotificationRules`.
 * Persisted on the native side and configured from the WebView settings surface.
 */
data class NotificationRules(
    val attention: Boolean = true,
    val completion: Completion = Completion.Always,
    val replies: Boolean = true,
    val quiet: Boolean = false,
    val quietStart: Int = DEFAULT_QUIET_START,
    val quietEnd: Int = DEFAULT_QUIET_END,
) {
    enum class Completion(val wireValue: String) {
        Always("always"),
        Long("long"),
        Off("off");

        companion object {
            const val LONG_TURN_MS = 300_000L

            fun fromWire(raw: String?): Completion = when (raw) {
                "always" -> Always
                "long" -> Long
                "off" -> Off
                else -> Always
            }
        }
    }

    val clamped: NotificationRules
        get() = copy(
            quietStart = clampMinutes(quietStart),
            quietEnd = clampMinutes(quietEnd),
        )

    val anyEnabled: Boolean
        get() = attention || completion != Completion.Off || replies

    fun isQuiet(minutes: Int): Boolean {
        if (!quiet || quietStart == quietEnd) return false
        val start = clampMinutes(quietStart)
        val end = clampMinutes(quietEnd)
        val current = clampMinutes(minutes)
        return if (start < end) current in start until end else current >= start || current < end
    }

    fun isQuietAt(epochMs: Long, zone: ZoneId = ZoneId.systemDefault()): Boolean {
        if (!quiet || quietStart == quietEnd) return false
        val localTime = Instant.ofEpochMilli(epochMs).atZone(zone).toLocalTime()
        return isQuiet(localTime.hour * 60 + localTime.minute)
    }

    fun toJson(): JSONObject = JSONObject()
        .put("attention", attention)
        .put("completion", completion.wireValue)
        .put("replies", replies)
        .put("quiet", quiet)
        .put("quietStart", clampMinutes(quietStart))
        .put("quietEnd", clampMinutes(quietEnd))

    companion object {
        const val DEFAULT_QUIET_START = 22 * 60
        const val DEFAULT_QUIET_END = 8 * 60

        val ALL_OFF = NotificationRules(
            attention = false,
            completion = Completion.Off,
            replies = false,
            quiet = false,
            quietStart = DEFAULT_QUIET_START,
            quietEnd = DEFAULT_QUIET_END,
        )

        fun clampMinutes(minutes: Int): Int = minutes.coerceIn(0, 1439)

        fun fromJson(obj: JSONObject?): NotificationRules? {
            if (obj == null) return null
            val completion = Completion.fromWire(obj.optString("completion", "always"))
            return NotificationRules(
                attention = obj.optBoolean("attention", true),
                completion = completion,
                replies = obj.optBoolean("replies", true),
                quiet = obj.optBoolean("quiet", false),
                quietStart = clampMinutes(obj.optInt("quietStart", DEFAULT_QUIET_START)),
                quietEnd = clampMinutes(obj.optInt("quietEnd", DEFAULT_QUIET_END)),
            )
        }

        fun fromJsonString(raw: String?): NotificationRules? {
            if (raw.isNullOrBlank()) return null
            return runCatching { fromJson(JSONObject(raw)) }.getOrNull()
        }
    }
}

/** Optional card metadata from Core controlling quick approval buttons. */
data class NotificationRequestMeta(
    val id: String,
    val kind: String,
    val quick: Boolean? = null,
    val command: Boolean? = null,
    val hash: String? = null,
) {
    /**
     * Safety gate: quick approve/deny is ONLY permitted when Core explicitly sends
     * `quick == true` on a `permission` request with a non-empty id. Client never infers `quick`.
     */
    fun canQuickApprove(stage: String? = null): Boolean {
        if (id.isBlank() || kind != "permission" || quick != true) return false
        if (!stage.isNullOrBlank() && stage != "needs_you") return false
        return true
    }

    /**
     * Android requires `setAuthenticationRequired(true)` for the approve button, which is
     * only enforced on Android 12+ (API 31+). Lower API levels never display the approve button.
     */
    fun canShowApproveButton(sdkInt: Int = Build.VERSION.SDK_INT, stage: String? = null): Boolean =
        sdkInt >= Build.VERSION_CODES.S && canQuickApprove(stage)
}

internal fun canShowReplyButton(status: NoticeStatus, request: NotificationRequestMeta?): Boolean =
    request == null && (status == NoticeStatus.Question || status == NoticeStatus.Done || status == NoticeStatus.Reply)

/**
 * Execution-side safety gate for Android notification broadcast actions.
 * Mirrors the display gate so stale or crafted intents can never approve or deny a non-quick card.
 */
internal fun canExecuteDecisionAction(
    action: String,
    request: NotificationRequestMeta?,
    stage: String?,
    sdkInt: Int = Build.VERSION.SDK_INT,
): Boolean {
    if (request == null || stage != "needs_you") return false
    return when (action) {
        NotificationActionReceiver.ACTION_ALLOW -> request.canShowApproveButton(sdkInt, stage)
        NotificationActionReceiver.ACTION_DENY -> request.canQuickApprove(stage)
        else -> false
    }
}

internal data class ActionFailureFeedback(
    val body: String,
    val isStale: Boolean,
)

internal fun classifyActionFailure(
    status: Int?,
    code: String?,
    message: String?,
    isReply: Boolean,
): ActionFailureFeedback {
    val trimmed = message?.trim().orEmpty()
    val lower = trimmed.lowercase()
    val staleCodes = setOf("not_found", "expired", "already_resolved", "turn_changed", "conflict")
    val staleText = trimmed.contains("已处理") ||
        trimmed.contains("已过期") ||
        trimmed.contains("已关闭") ||
        trimmed.contains("不存在") ||
        lower.contains("expired") ||
        lower.contains("already resolved") ||
        lower.contains("already decided")

    if (!isReply && (status == 404 || status == 409 || status == 410 || code in staleCodes || staleText)) {
        return ActionFailureFeedback(body = "该请求已处理或已过期", isStale = true)
    }
    if (status == 401 || status == 403) {
        return ActionFailureFeedback(
            body = if (isReply) "登录已失效，回复未发出" else "登录已失效，操作未执行",
            isStale = false,
        )
    }
    if (isReply) {
        return ActionFailureFeedback(body = "回复未发出", isStale = false)
    }
    val body = if (trimmed.isEmpty()) "操作未成功，请打开应用查看" else "操作未成功：$trimmed"
    return ActionFailureFeedback(body = body, isStale = false)
}

internal fun formatReplyFailureExpandedText(headline: String, failedReplyText: String?): String {
    val cleanHeadline = headline.trim().ifEmpty { "回复未发出" }
    val cleanDraft = failedReplyText?.trim().orEmpty()
    return if (cleanDraft.isEmpty()) cleanHeadline else "$cleanHeadline\n$cleanDraft"
}
