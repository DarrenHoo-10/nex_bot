package com.nexorai.nexbot.notifications

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.os.Build
import androidx.core.app.RemoteInput
import com.nexorai.nexbot.NexBotApp
import com.nexorai.nexbot.core.CoreException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeout

/**
 * Handles Approve / Deny / Reply actions tapped directly on Android notifications.
 *
 * Enforces account isolation (refuses execution when the signed-in account digest differs),
 * one-shot approval only (never sends `always` or `remember`), and truthful failure notices
 * without retrying expired or already-resolved cards.
 */
class NotificationActionReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val action = intent.action ?: return
        if (action !in SUPPORTED_ACTIONS) return
        val kind = intent.getStringExtra(NotificationNotifier.EXTRA_TARGET_KIND) ?: return
        val targetId = when (kind) {
            NotificationNotifier.TARGET_CLI -> intent.getStringExtra(NotificationNotifier.EXTRA_CLI_SESSION)
            NotificationNotifier.TARGET_BOT -> intent.getStringExtra(NotificationNotifier.EXTRA_BOT)
            else -> null
        }?.takeIf { it.isNotBlank() } ?: return
        val accountDigest = intent.getStringExtra(NotificationNotifier.EXTRA_ACCOUNT_DIGEST)
        val requestId = intent.getStringExtra(EXTRA_REQUEST_ID)?.takeIf { it.isNotBlank() }
        val requestKind = intent.getStringExtra(EXTRA_REQUEST_KIND)?.takeIf { it.isNotBlank() }
        val requestQuick: Boolean? = if (intent.hasExtra(EXTRA_REQUEST_QUICK)) {
            intent.getBooleanExtra(EXTRA_REQUEST_QUICK, false)
        } else {
            null
        }
        val stage = intent.getStringExtra(EXTRA_STAGE)?.takeIf { it.isNotBlank() }
        val requestHash = intent.getStringExtra(EXTRA_REQUEST_HASH)?.takeIf { it.isNotBlank() }
        val title = intent.getStringExtra(EXTRA_TITLE)?.takeIf { it.isNotBlank() } ?: "NexBot"
        val replyText = if (action == ACTION_REPLY) {
            RemoteInput.getResultsFromIntent(intent)?.getCharSequence(KEY_REPLY_TEXT)?.toString()?.trim()
        } else {
            null
        }

        val app = context.applicationContext as? NexBotApp ?: return
        val repository = app.repository
        val notifier = app.notifier

        if (action == ACTION_REPLY && replyText.isNullOrBlank()) return
        val requestMeta = if (requestId != null && requestKind != null) {
            NotificationRequestMeta(
                id = requestId,
                kind = requestKind,
                quick = requestQuick,
                hash = requestHash,
            )
        } else {
            null
        }
        if (action == ACTION_ALLOW || action == ACTION_DENY) {
            // Defense-in-depth: re-verify quick=true, kind=permission, stage=needs_you (and API 31+ for allow).
            if (!canExecuteDecisionAction(action, requestMeta, stage, Build.VERSION.SDK_INT)) return
        }

        val pending = goAsync()
        scope.launch {
            try {
                // Account mismatch / logged-out guard (works even on cold start before Repository.start()).
                val verifiedDigest = accountDigest?.takeIf { repository.isSameAccountDigestForNotification(it) }
                if (verifiedDigest == null) {
                    if (kind == NotificationNotifier.TARGET_CLI) notifier.cancelCliSession(targetId)
                    else notifier.cancelBot(targetId)
                    return@launch
                }

                withTimeout(ACTION_TIMEOUT_MS) {
                    when (action) {
                        ACTION_ALLOW, ACTION_DENY -> {
                            val allow = action == ACTION_ALLOW
                            val id = requestId ?: return@withTimeout
                            if (kind == NotificationNotifier.TARGET_CLI) {
                                repository.answerCliRequestFromNotification(id, allow, verifiedDigest)
                                notifier.cancelCliSession(targetId)
                            } else {
                                repository.decideBotApprovalFromNotification(id, requestHash, allow, verifiedDigest)
                                notifier.cancelBot(targetId)
                            }
                        }
                        ACTION_REPLY -> {
                            val text = replyText ?: return@withTimeout
                            if (kind == NotificationNotifier.TARGET_CLI) {
                                repository.sendCliReplyFromNotification(targetId, text, verifiedDigest)
                                notifier.cancelCliSession(targetId)
                            } else {
                                repository.sendBotReplyFromNotification(targetId, text, verifiedDigest)
                                notifier.cancelBot(targetId)
                            }
                        }
                    }
                }
            } catch (failure: Throwable) {
                val core = failure as? CoreException
                val feedback = classifyActionFailure(
                    status = core?.status,
                    code = core?.code,
                    message = core?.message ?: failure.message,
                    isReply = action == ACTION_REPLY,
                )
                if (action != ACTION_REPLY || feedback.isStale) {
                    if (kind == NotificationNotifier.TARGET_CLI) notifier.cancelCliSession(targetId)
                    else notifier.cancelBot(targetId)
                }
                val verifiedDigest = accountDigest?.takeIf { repository.isSameAccountDigestForNotification(it) }
                if (verifiedDigest != null) {
                    notifier.actionFeedback(
                        kind = kind,
                        targetId = targetId,
                        title = title,
                        body = feedback.body,
                        accountDigest = verifiedDigest,
                        failedReplyText = if (action == ACTION_REPLY) replyText else null,
                        stage = stage,
                    )
                }
            } finally {
                pending.finish()
            }
        }
    }

    companion object {
        const val ACTION_ALLOW = "com.nexorai.nexbot.action.NOTIFY_ALLOW"
        const val ACTION_DENY = "com.nexorai.nexbot.action.NOTIFY_DENY"
        const val ACTION_REPLY = "com.nexorai.nexbot.action.NOTIFY_REPLY"
        const val KEY_REPLY_TEXT = "com.nexorai.nexbot.extra.REPLY_TEXT"
        const val EXTRA_REQUEST_ID = "com.nexorai.nexbot.extra.REQUEST_ID"
        const val EXTRA_REQUEST_KIND = "com.nexorai.nexbot.extra.REQUEST_KIND"
        const val EXTRA_REQUEST_QUICK = "com.nexorai.nexbot.extra.REQUEST_QUICK"
        const val EXTRA_STAGE = "com.nexorai.nexbot.extra.STAGE"
        const val EXTRA_REQUEST_HASH = "com.nexorai.nexbot.extra.REQUEST_HASH"
        const val EXTRA_TITLE = "com.nexorai.nexbot.extra.TITLE"

        private const val ACTION_TIMEOUT_MS = 8_000L
        private val SUPPORTED_ACTIONS = setOf(ACTION_ALLOW, ACTION_DENY, ACTION_REPLY)
        private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    }
}
