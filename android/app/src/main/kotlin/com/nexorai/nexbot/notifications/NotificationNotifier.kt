package com.nexorai.nexbot.notifications

import android.Manifest
import android.annotation.SuppressLint
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.RectF
import android.net.Uri
import android.os.Build
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.app.Person
import androidx.core.app.RemoteInput
import androidx.core.content.ContextCompat
import androidx.core.content.pm.ShortcutInfoCompat
import androidx.core.content.pm.ShortcutManagerCompat
import androidx.core.graphics.drawable.IconCompat
import com.nexorai.nexbot.MainActivity
import com.nexorai.nexbot.R
import com.nexorai.nexbot.ui.CompanionLook
import java.security.MessageDigest
import kotlin.math.min

/**
 * Local notifications while the Android process is alive.
 *
 * Notifications are merged per Bot or per Agent main session via NotificationManager tags,
 * tagged with an account digest for cross-account isolation, and carry only concise
 * non-sensitive status copy with VISIBILITY_PRIVATE.
 */
class NotificationNotifier(private val context: Context) : Notifier {
    private val manager = requireNotNull(context.getSystemService(NotificationManager::class.java))
    private val lastSound = mutableMapOf<String, Long>()
    private val recentEvents = LinkedHashSet<String>()
    private val avatars = android.util.LruCache<CompanionLook, Bitmap>(CompanionLook.entries.size)
    private val dismissed = "${context.packageName}.MESSAGE_DISMISSED"

    init {
        // The application owns this notifier for the lifetime of the process.
        ContextCompat.registerReceiver(context, object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) {
                synchronized(this@NotificationNotifier) { runCatching { removeEmptySummaries() } }
            }
        }, IntentFilter(dismissed), ContextCompat.RECEIVER_NOT_EXPORTED)
    }

    override fun approval(botId: String, botName: String) {
        approval(botId = botId, botName = botName, accountDigest = null, eventId = null)
    }

    override fun reply(botId: String, botName: String) {
        reply(botId = botId, botName = botName, accountDigest = null, eventId = null)
    }

    override fun approval(
        botId: String,
        botName: String,
        accountDigest: String?,
        eventId: String?,
        preview: String?,
        look: CompanionLook?,
        request: NotificationRequestMeta?,
        silent: Boolean,
    ) {
        if (botId.isBlank()) return
        post(
            tag = botTag(botId),
            id = BOT_NOTIFICATION_ID,
            kind = TARGET_BOT,
            targetId = botId,
            title = botName,
            text = preview,
            status = NoticeStatus.Approval,
            look = look,
            accountDigest = accountDigest,
            eventId = eventId,
            stage = "needs_you",
            request = request,
            silent = silent,
        )
    }

    override fun reply(
        botId: String,
        botName: String,
        accountDigest: String?,
        eventId: String?,
        preview: String?,
        urgent: Boolean,
        look: CompanionLook?,
        report: Boolean,
        silent: Boolean,
        stage: String?,
    ) {
        if (botId.isBlank()) return
        post(
            tag = botTag(botId),
            id = BOT_NOTIFICATION_ID,
            kind = TARGET_BOT,
            targetId = botId,
            title = botName,
            text = preview,
            status = replyStatus(urgent, report, preview, stage),
            look = look,
            accountDigest = accountDigest,
            eventId = eventId,
            stage = stage,
            request = null,
            silent = silent,
        )
    }

    override fun cliSession(
        sessionKey: String,
        title: String,
        body: String,
        accountDigest: String?,
        eventId: String?,
        passive: Boolean,
        stage: String?,
        request: NotificationRequestMeta?,
        silent: Boolean,
    ) {
        if (sessionKey.isBlank()) return
        post(
            tag = cliTag(sessionKey),
            id = CLI_NOTIFICATION_ID,
            kind = TARGET_CLI,
            targetId = sessionKey,
            title = title,
            text = body,
            status = cliStatus(sessionKey, eventId, passive, stage, request),
            look = CompanionLook.Green,
            accountDigest = accountDigest,
            eventId = eventId,
            stage = stage,
            request = request,
            silent = silent,
        )
    }

    @Synchronized
    @SuppressLint("MissingPermission")
    override fun actionFeedback(
        kind: String,
        targetId: String,
        title: String,
        body: String,
        accountDigest: String?,
        failedReplyText: String?,
        stage: String?,
    ) {
        if (!allowed()) return
        val channel = if (enabled(ACTION_CHANNEL)) ACTION_CHANNEL else if (enabled(QUIET_CHANNEL)) QUIET_CHANNEL else return
        val subject = sanitizeNotificationLine(title, context.getString(R.string.app_name), MAX_TITLE_CHARS)
        val message = sanitizeNotificationLine(body, "操作未成功，请打开应用查看", 150)
        val preservedReply = failedReplyText?.trim()?.takeIf { it.isNotEmpty() }
        val expandedMessage = if (preservedReply != null) {
            formatReplyFailureExpandedText(message, preservedReply)
        } else {
            message
        }
        val canReplyAgain = preservedReply != null && !accountDigest.isNullOrBlank()
        val pending = PendingIntent.getActivity(
            context,
            requestCodeFor("feedback:$kind", targetId),
            buildNotificationIntent(context, kind, targetId, accountDigest),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val builder = NotificationCompat.Builder(context, channel)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(subject)
            .setContentText(message)
            .setStyle(NotificationCompat.BigTextStyle().bigText(expandedMessage))
            .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
            .setAutoCancel(true)
            .setContentIntent(pending)
        if (canReplyAgain) {
            attachReplyAction(builder, kind, targetId, subject, stage, accountDigest!!, requestCodeSuffix = "feedback")
        }
        runCatching {
            manager.notify(feedbackTag(kind, targetId), FEEDBACK_NOTIFICATION_ID, builder.build())
        }
    }

    override fun cancelBot(botId: String) {
        if (botId.isNotBlank()) {
            cancelChild(botTag(botId), BOT_NOTIFICATION_ID)
            cancelChild(feedbackTag(TARGET_BOT, botId), FEEDBACK_NOTIFICATION_ID)
        }
    }

    override fun cancelCliSession(sessionKey: String) {
        if (sessionKey.isNotBlank()) {
            cancelChild(cliTag(sessionKey), CLI_NOTIFICATION_ID)
            cancelChild(feedbackTag(TARGET_CLI, sessionKey), FEEDBACK_NOTIFICATION_ID)
        }
    }

    @Synchronized
    private fun cancelChild(tag: String, id: Int) {
        runCatching {
            manager.cancel(tag, id)
            removeEmptySummaries(tag)
        }
    }

    private fun removeEmptySummaries(removed: String? = null) {
        // Auto-cancel may already have removed the tapped child before navigation.
        val active = manager.activeNotifications
        for (summary in active) {
            val group = summary.tag ?: continue
            if (summary.id != SUMMARY_ID || !group.startsWith(GROUP_PREFIX)) continue
            // Cancelling a summary also removes all remaining children.
            val hasChild = active.any {
                it.notification.group == group && it.id != SUMMARY_ID && it.tag != removed
            }
            if (!hasChild) manager.cancel(group, SUMMARY_ID)
        }
    }

    @Synchronized
    override fun cancelAllMessageNotifications() {
        recentEvents.clear()
        lastSound.clear()
        runCatching {
            manager.activeNotifications.forEach { active ->
                if (active.tag?.startsWith(TAG_PREFIX) == true) manager.cancel(active.tag, active.id)
            }
            manager.cancel(BOT_NOTIFICATION_ID)
            manager.cancel(CLI_NOTIFICATION_ID)
        }
        // Shortcuts carry conversation titles and must not outlive the account.
        runCatching {
            messageShortcuts().map { it.id }.takeIf { it.isNotEmpty() }
                ?.let { ShortcutManagerCompat.removeLongLivedShortcuts(context, it) }
        }
    }

    private fun enabled(channel: String) =
        manager.getNotificationChannel(channel)?.importance?.let { it != NotificationManager.IMPORTANCE_NONE } == true

    override fun isSystemEnabled(): Boolean = allowed() && (enabled(ACTION_CHANNEL) || enabled(QUIET_CHANNEL))

    private fun allowed(): Boolean {
        val compat = NotificationManagerCompat.from(context)
        if (!compat.areNotificationsEnabled()) return false
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            val granted = ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) ==
                PackageManager.PERMISSION_GRANTED
            if (!granted) return false
        }
        return true
    }

    private fun rememberEvent(accountDigest: String?, eventId: String?): Boolean {
        val cleanId = eventId?.trim()?.takeIf { it.isNotEmpty() } ?: return true
        if (!recentEvents.add("${accountDigest.orEmpty()}|$cleanId")) return false
        if (recentEvents.size > MAX_RECENT_EVENTS) recentEvents.remove(recentEvents.first())
        return true
    }

    @Synchronized
    @SuppressLint("MissingPermission")
    private fun post(
        tag: String,
        id: Int,
        kind: String,
        targetId: String,
        title: String,
        text: String?,
        status: NoticeStatus,
        look: CompanionLook?,
        accountDigest: String?,
        eventId: String?,
        stage: String? = null,
        request: NotificationRequestMeta? = null,
        silent: Boolean = false,
    ) {
        if (!allowed()) return
        val channelId = if (silent && enabled(QUIET_CHANNEL)) QUIET_CHANNEL else status.channel
        if (!enabled(channelId)) {
            cancelChild(tag, id)
            return
        }
        if (!rememberEvent(accountDigest, eventId)) return
        val agent = kind == TARGET_CLI
        val fallback = if (agent) R.string.notification_cli_default_title else R.string.app_name
        val subject = sanitizeNotificationLine(title, context.getString(fallback), MAX_TITLE_CHARS)
        val body = notificationBody(text, status)
        val group = GROUP_PREFIX + accountDigest.orEmpty()
        val pending = PendingIntent.getActivity(
            context,
            requestCodeFor(kind, targetId),
            buildNotificationIntent(context, kind, targetId, accountDigest),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val delete = PendingIntent.getBroadcast(
            context, 0,
            Intent(dismissed).setPackage(context.packageName),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val now = android.os.SystemClock.elapsedRealtime()
        lastSound.entries.removeAll { now - it.value >= 30_000L }
        val key = "$group|$tag"
        val repeat = key in lastSound
        val mode = context.resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK
        val night = mode == Configuration.UI_MODE_NIGHT_YES
        val color = notificationColor(agent, night)
        val timestamp = System.currentTimeMillis()
        fun base() = NotificationCompat.Builder(context, channelId)
            .setSmallIcon(R.drawable.ic_notification)
            .setColor(color)
            .setWhen(timestamp)
            .setShowWhen(true)
            .setCategory(status.category)
            .apply { status.label?.let(::setSubText) }
        val publicVersion = base().setContentTitle(context.getString(R.string.app_name)).build()
        val builder = base()
            .setContentTitle(subject)
            .setContentText(body)
            .setGroup(group)
            .setSilent(!status.action || silent || repeat)
            .setOnlyAlertOnce(repeat)
            .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
            .setPublicVersion(publicVersion)
            .setAutoCancel(true)
            .setDeleteIntent(delete)
            .setContentIntent(pending)
        attachActions(builder, kind, targetId, subject, status, stage, request, accountDigest)
        val avatar = look?.let(::notificationAvatar)
        val shortcut = avatar?.let { conversation(tag, subject, it, buildNotificationIntent(context, kind, targetId, accountDigest)) }
        if (shortcut != null) {
            // Android puts a conversation's picture on the left without any backdrop.
            val sender = Person.Builder().setName(subject).setKey(shortcut.id).setIcon(IconCompat.createWithBitmap(avatar)).build()
            builder.setShortcutInfo(shortcut).setStyle(
                NotificationCompat.MessagingStyle(Person.Builder().setName(context.getString(R.string.notification_self)).build())
                    .addMessage(body, timestamp, sender),
            )
        } else {
            builder.setStyle(NotificationCompat.BigTextStyle().bigText(body)).setLargeIcon(avatar)
        }
        runCatching {
            manager.notify(tag, id, builder.build())
            if (status.action && !silent && !repeat) lastSound[key] = now
            val hasSibling = manager.activeNotifications.any {
                it.notification.group == group && it.id != SUMMARY_ID && it.tag != tag
            }
            if (hasSibling) {
                val channel = if (enabled(QUIET_CHANNEL)) QUIET_CHANNEL else status.channel
                val summary = NotificationCompat.Builder(context, channel)
                    .setSmallIcon(R.drawable.ic_notification)
                    .setContentTitle(context.getString(R.string.app_name))
                    .setGroup(group)
                    .setGroupSummary(true)
                    .setSilent(true)
                    .setOnlyAlertOnce(true)
                    .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
                    .setPublicVersion(publicVersion)
                    .build()
                manager.notify(group, SUMMARY_ID, summary)
            }
        }
    }

    private fun attachActions(
        builder: NotificationCompat.Builder,
        kind: String,
        targetId: String,
        title: String,
        status: NoticeStatus,
        stage: String?,
        request: NotificationRequestMeta?,
        accountDigest: String?,
    ) {
        if (accountDigest.isNullOrBlank()) return
        if (request != null && request.canQuickApprove(stage)) {
            // Approve requires device unlock (Android 12+); omit approve on lower Android versions.
            if (request.canShowApproveButton(Build.VERSION.SDK_INT, stage)) {
                val allowPending = PendingIntent.getBroadcast(
                    context,
                    requestCodeFor("allow:$kind:${request.id}", targetId),
                    buildActionIntent(NotificationActionReceiver.ACTION_ALLOW, kind, targetId, title, accountDigest, stage, request),
                    PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
                )
                val allowAction = NotificationCompat.Action.Builder(0, context.getString(R.string.approval_allow), allowPending)
                    .setAuthenticationRequired(true)
                    .setShowsUserInterface(false)
                    .build()
                builder.addAction(allowAction)
            }
            val denyPending = PendingIntent.getBroadcast(
                context,
                requestCodeFor("deny:$kind:${request.id}", targetId),
                buildActionIntent(NotificationActionReceiver.ACTION_DENY, kind, targetId, title, accountDigest, stage, request),
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
            val denyAction = NotificationCompat.Action.Builder(0, context.getString(R.string.approval_deny), denyPending)
                .setAuthenticationRequired(false)
                .setShowsUserInterface(false)
                .build()
            builder.addAction(denyAction)
            return
        }
        if (canShowReplyButton(status, request)) {
            attachReplyAction(builder, kind, targetId, title, stage, accountDigest)
        }
    }

    private fun attachReplyAction(
        builder: NotificationCompat.Builder,
        kind: String,
        targetId: String,
        title: String,
        stage: String?,
        accountDigest: String,
        requestCodeSuffix: String? = null,
    ) {
        val remoteInput = RemoteInput.Builder(NotificationActionReceiver.KEY_REPLY_TEXT)
            .setLabel(context.getString(R.string.notification_reply))
            .build()
        val replyFlags = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_MUTABLE
        } else {
            PendingIntent.FLAG_UPDATE_CURRENT
        }
        val requestKind = if (requestCodeSuffix.isNullOrBlank()) "reply:$kind" else "reply:$requestCodeSuffix:$kind"
        val replyPending = PendingIntent.getBroadcast(
            context,
            requestCodeFor(requestKind, targetId),
            buildActionIntent(NotificationActionReceiver.ACTION_REPLY, kind, targetId, title, accountDigest, stage, null),
            replyFlags,
        )
        val replyAction = NotificationCompat.Action.Builder(0, context.getString(R.string.notification_reply), replyPending)
            .addRemoteInput(remoteInput)
            .setAuthenticationRequired(true)
            .setShowsUserInterface(false)
            .setAllowGeneratedReplies(false)
            .build()
        builder.addAction(replyAction)
    }

    private fun buildActionIntent(
        action: String,
        kind: String,
        targetId: String,
        title: String,
        accountDigest: String,
        stage: String?,
        request: NotificationRequestMeta?,
    ): Intent = Intent(context, NotificationActionReceiver::class.java).apply {
        this.action = action
        data = Uri.Builder()
            .scheme("nexbot-action")
            .authority(kind)
            .appendPath(targetId)
            .apply { if (request != null) appendPath(request.id) }
            .build()
        putExtra(EXTRA_TARGET_KIND, kind)
        if (kind == TARGET_CLI) putExtra(EXTRA_CLI_SESSION, targetId)
        else putExtra(EXTRA_BOT, targetId)
        putExtra(EXTRA_ACCOUNT_DIGEST, accountDigest)
        putExtra(NotificationActionReceiver.EXTRA_TITLE, title)
        if (!stage.isNullOrBlank()) {
            putExtra(NotificationActionReceiver.EXTRA_STAGE, stage)
        }
        if (request != null) {
            putExtra(NotificationActionReceiver.EXTRA_REQUEST_ID, request.id)
            putExtra(NotificationActionReceiver.EXTRA_REQUEST_KIND, request.kind)
            putExtra(NotificationActionReceiver.EXTRA_REQUEST_QUICK, request.quick == true)
            if (!request.hash.isNullOrBlank()) {
                putExtra(NotificationActionReceiver.EXTRA_REQUEST_HASH, request.hash)
            }
        }
    }

    /**
     * Publishes the long-lived shortcut a conversation notification needs. Null before Android 13, where it
     * could not be kept out of the launcher's long-press menu, or when the system declines it.
     */
    private fun conversation(tag: String, title: String, avatar: Bitmap, open: Intent): ShortcutInfoCompat? = runCatching {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return@runCatching null
        val shortcut = ShortcutInfoCompat.Builder(context, tag)
            .setShortLabel(title)
            .setLongLived(true)
            .setExcludedFromSurfaces(ShortcutInfoCompat.SURFACE_LAUNCHER)
            .setIcon(IconCompat.createWithBitmap(avatar))
            .setIntent(open.setAction(Intent.ACTION_VIEW))
            .build()
        // Background publishing is rate limited, so an unchanged conversation is not published again.
        val known = messageShortcuts().firstOrNull { it.id == tag }
        if (known?.shortLabel?.toString() != title) ShortcutManagerCompat.pushDynamicShortcut(context, shortcut)
        shortcut.takeIf { messageShortcuts().any { it.id == tag } }
    }.getOrNull()

    private fun messageShortcuts() = ShortcutManagerCompat.getShortcuts(
        context,
        ShortcutManagerCompat.FLAG_MATCH_DYNAMIC or ShortcutManagerCompat.FLAG_MATCH_CACHED,
    ).filter { it.id.startsWith(TAG_PREFIX) }

    private fun notificationAvatar(look: CompanionLook): Bitmap? {
        avatars.get(look)?.let { return it }
        val mark = look.externalAsset
        val body = decodeAsset(mark ?: "$PLUSH_ASSET_DIR/${look.file}.webp") ?: return null
        val eyesName = if (look == CompanionLook.Green) "green-eyes" else "blue-eyes"
        val eyes = if (mark == null) decodeAsset("$PLUSH_ASSET_DIR/$eyesName.webp") else null
        try {
            if (mark == null && eyes == null) return null
            val size = 192
            val output = Bitmap.createBitmap(size, size, Bitmap.Config.ARGB_8888)
            val canvas = Canvas(output)
            val paint = Paint(Paint.ANTI_ALIAS_FLAG or Paint.FILTER_BITMAP_FLAG)
            val box = if (mark == null) size * .92f else size.toFloat()
            val offset = (size - box) / 2f
            drawScaledFit(canvas, body, offset, offset, box, paint)
            if (eyes != null) {
                canvas.translate(offset + box * look.x, offset + box * look.y)
                canvas.rotate(look.tilt)
                val width = box * look.width
                drawScaledFit(canvas, eyes, -width / 2f, -width / 2f, width, paint)
            }
            avatars.put(look, output)
            return output
        } finally {
            body.recycle()
            eyes?.recycle()
        }
    }

    private fun decodeAsset(path: String): Bitmap? = runCatching {
        context.assets.open(path).use { BitmapFactory.decodeStream(it) }
    }.getOrNull()

    private fun drawScaledFit(canvas: Canvas, source: Bitmap, ox: Float, oy: Float, box: Float, paint: Paint) {
        val bw = source.width.toFloat().coerceAtLeast(1f)
        val bh = source.height.toFloat().coerceAtLeast(1f)
        val scale = min(box / bw, box / bh)
        val dw = bw * scale
        val dh = bh * scale
        val left = ox + (box - dw) / 2f
        val top = oy + (box - dh) / 2f
        canvas.drawBitmap(source, null, RectF(left, top, left + dw, top + dh), paint)
    }

    companion object {
        private const val LEGACY_CHANNEL = "nexbot"
        private const val TAG_PREFIX = "nexbot-msg:"
        private const val GROUP_PREFIX = "${TAG_PREFIX}group:"
        private const val SUMMARY_ID = 2103
        const val EXTRA_TARGET_KIND = "com.nexorai.nexbot.TARGET_KIND"
        const val EXTRA_BOT = "com.nexorai.nexbot.BOT_ID"
        const val EXTRA_CLI_SESSION = "com.nexorai.nexbot.CLI_SESSION_KEY"
        const val EXTRA_ACCOUNT_DIGEST = "com.nexorai.nexbot.ACCOUNT_DIGEST"
        const val TARGET_BOT = "bot"
        const val TARGET_CLI = "cli"
        private const val BOT_NOTIFICATION_ID = 2101
        private const val CLI_NOTIFICATION_ID = 2102
        private const val FEEDBACK_NOTIFICATION_ID = 2104
        private const val MAX_RECENT_EVENTS = 512
        private const val MAX_TITLE_CHARS = 60
        private const val PLUSH_ASSET_DIR = "workspace/companions/plush"

        internal fun botTag(botId: String): String = "${TAG_PREFIX}bot:$botId"

        internal fun cliTag(sessionKey: String): String = "${TAG_PREFIX}cli:$sessionKey"

        internal fun feedbackTag(kind: String, targetId: String): String = "${TAG_PREFIX}feedback:$kind:$targetId"

        internal fun requestCodeFor(kind: String, targetId: String): Int =
            "$kind:$targetId".hashCode() and 0x7FFFFFFF

        internal fun buildNotificationIntent(
            context: Context,
            kind: String,
            targetId: String,
            accountDigest: String?,
        ): Intent = Intent(context, MainActivity::class.java).apply {
            // Unique data URI prevents FLAG_UPDATE_CURRENT from coalescing different conversations' PendingIntents.
            data = Uri.Builder()
                .scheme("nexbot")
                .authority("notify")
                .appendPath(kind)
                .appendPath(targetId)
                .build()
            putExtra(EXTRA_TARGET_KIND, kind)
            if (kind == TARGET_CLI) putExtra(EXTRA_CLI_SESSION, targetId)
            else putExtra(EXTRA_BOT, targetId)
            if (!accountDigest.isNullOrBlank()) putExtra(EXTRA_ACCOUNT_DIGEST, accountDigest)
            // SINGLE_TOP delivers warm taps to onNewIntent() instead of recreating MainActivity/WebView.
            flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP
        }

        fun createChannel(context: Context) {
            val manager = context.getSystemService(NotificationManager::class.java) ?: return
            val old = manager.getNotificationChannel(LEGACY_CHANNEL)
            for (id in listOf(ACTION_CHANNEL, QUIET_CHANNEL)) {
                // Recreating an existing channel can lower its importance.
                if (manager.getNotificationChannel(id) != null) continue
                val name = if (id == ACTION_CHANNEL) R.string.notification_action else R.string.notification_quiet
                val channel = NotificationChannel(id, context.getString(name), initialImportance(id, old?.importance))
                if (id == QUIET_CHANNEL) channel.setSound(null, null)
                manager.createNotificationChannel(channel)
            }
            if (old != null) manager.deleteNotificationChannel(LEGACY_CHANNEL)
        }
    }
}

internal const val ACTION_CHANNEL = "nexbot_action"
internal const val QUIET_CHANNEL = "nexbot_quiet"

internal fun initialImportance(id: String, legacy: Int?): Int = when {
    legacy == NotificationManager.IMPORTANCE_NONE -> NotificationManager.IMPORTANCE_NONE
    id == ACTION_CHANNEL -> NotificationManager.IMPORTANCE_HIGH
    else -> NotificationManager.IMPORTANCE_LOW
}

internal enum class NoticeStatus(val action: Boolean, val label: String?, val category: String) {
    Approval(true, "等你批准", NotificationCompat.CATEGORY_REMINDER),
    Question(true, "等你回答", NotificationCompat.CATEGORY_REMINDER),
    Secret(true, "等你填密钥", NotificationCompat.CATEGORY_REMINDER),
    Decide(true, "等你定", NotificationCompat.CATEGORY_REMINDER),
    Waiting(true, "等你处理", NotificationCompat.CATEGORY_REMINDER),
    Error(true, "出错了", NotificationCompat.CATEGORY_ERROR),
    Done(false, "有结果了", NotificationCompat.CATEGORY_STATUS),
    Reply(false, null, NotificationCompat.CATEGORY_MESSAGE);

    val channel get() = if (action) ACTION_CHANNEL else QUIET_CHANNEL
}

internal fun cliStatus(
    key: String,
    eventId: String?,
    passive: Boolean,
    stage: String? = null,
    request: NotificationRequestMeta? = null,
): NoticeStatus {
    if (request != null) {
        return when (request.kind) {
            "permission" -> NoticeStatus.Approval
            "question" -> NoticeStatus.Question
            "secret", "secret-fill", "secret-reveal" -> NoticeStatus.Secret
            else -> NoticeStatus.Waiting
        }
    }
    if (!stage.isNullOrBlank()) {
        return when (stage) {
            "error" -> NoticeStatus.Error
            "needs_you" -> NoticeStatus.Approval
            "decide" -> NoticeStatus.Decide
            "asked" -> NoticeStatus.Question
            "done" -> NoticeStatus.Done
            else -> if (passive) NoticeStatus.Done else NoticeStatus.Waiting
        }
    }
    return when {
        passive -> NoticeStatus.Done
        eventId?.startsWith("att:$key:error:") == true -> NoticeStatus.Error
        eventId?.startsWith("att:$key:asked:") == true -> NoticeStatus.Question
        eventId?.startsWith("att:$key:decide:") == true -> NoticeStatus.Decide
        else -> NoticeStatus.Waiting
    }
}

private val ERROR_CUE = Regex("^错误[：:]|受阻|未完成|未能|出错|失败|异常|中断|超时|不足|无效|拒绝|断开|过期|受限|无法")

internal fun replyStatus(
    urgent: Boolean,
    report: Boolean,
    preview: String?,
    stage: String? = null,
): NoticeStatus {
    if (!stage.isNullOrBlank()) {
        return when (stage) {
            "error" -> NoticeStatus.Error
            "needs_you" -> NoticeStatus.Approval
            "decide" -> NoticeStatus.Decide
            "asked" -> NoticeStatus.Question
            "done" -> NoticeStatus.Done
            else -> NoticeStatus.Reply
        }
    }
    return when {
        !urgent -> if (report) NoticeStatus.Done else NoticeStatus.Reply
        preview?.trimEnd()?.lastOrNull() in listOf('？', '?') -> NoticeStatus.Question
        ERROR_CUE.containsMatchIn(preview.orEmpty()) -> NoticeStatus.Error
        else -> NoticeStatus.Decide
    }
}

internal fun notificationBody(text: String?, status: NoticeStatus): String {
    val fallback = when (status) {
        NoticeStatus.Approval, NoticeStatus.Decide, NoticeStatus.Waiting -> "请确认下一步操作"
        NoticeStatus.Question -> "有个问题等你回答"
        NoticeStatus.Secret -> "请填写密钥"
        NoticeStatus.Error -> "请查看出错原因"
        NoticeStatus.Done -> "查看任务结果"
        NoticeStatus.Reply -> "查看最新回复"
    }
    return when (val line = sanitizeNotificationLine(text, fallback, 150)) {
        "有一项操作待你批准" -> "请确认是否允许这项操作"
        "发来新消息" -> "查看最新回复"
        else -> line
    }
}

internal fun notificationColor(agent: Boolean, night: Boolean): Int = when {
    agent && night -> 0xFF68DDB4
    agent -> 0xFF087653
    night -> 0xFF9AB9FF
    else -> 0xFF285AC7
}.toInt()

private val CONTROL_CHARS = Regex("[\\p{Cc}\\p{Cf}]")
private val MULTI_WHITESPACE = Regex("\\s+")

internal fun sanitizeNotificationLine(raw: String?, fallback: String, maxChars: Int): String {
    val clean = raw.orEmpty()
        .replace(CONTROL_CHARS, " ")
        .replace(MULTI_WHITESPACE, " ")
        .trim()
    if (clean.isEmpty()) return fallback
    if (clean.codePointCount(0, clean.length) <= maxChars) return clean
    return clean.take(clean.offsetByCodePoints(0, (maxChars - 1).coerceAtLeast(0))) + "…"
}

internal fun notificationAccountDigest(origin: String, publicCoreId: String, sessionId: String): String? {
    if (origin.isBlank() || sessionId.isBlank()) return null
    val digest = MessageDigest.getInstance("SHA-256")
        .digest("$origin\n$publicCoreId\n$sessionId".toByteArray())
    return digest.take(16).joinToString("") { "%02x".format(it) }
}
