package com.nexorai.nexbot.notifications

import android.Manifest
import android.annotation.SuppressLint
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.RectF
import android.net.Uri
import android.os.Build
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import com.nexorai.nexbot.MainActivity
import com.nexorai.nexbot.R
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
    private val recentLock = Any()
    private val lastSound = mutableMapOf<String, Long>()
    private val recentEvents = LinkedHashSet<String>()
    private val avatarLock = Any()
    private var botAvatarLoaded = false
    private var botAvatar: Bitmap? = null
    private var agentAvatarLoaded = false
    private var agentAvatar: Bitmap? = null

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
    ) {
        if (botId.isBlank()) return
        val safeName = sanitizeNotificationLine(botName, context.getString(R.string.app_name), MAX_TITLE_CHARS)
        post(
            tag = botTag(botId),
            id = BOT_NOTIFICATION_ID,
            kind = TARGET_BOT,
            targetId = botId,
            title = context.getString(R.string.notification_approval, safeName),
            text = sanitizeNotificationLine(preview, context.getString(R.string.notification_approval_body), MAX_BODY_CHARS),
            accountDigest = accountDigest,
            eventId = eventId,
        )
    }

    override fun reply(
        botId: String,
        botName: String,
        accountDigest: String?,
        eventId: String?,
        preview: String?,
        urgent: Boolean,
    ) {
        if (botId.isBlank()) return
        val safeName = sanitizeNotificationLine(botName, context.getString(R.string.app_name), MAX_TITLE_CHARS)
        post(
            tag = botTag(botId),
            id = BOT_NOTIFICATION_ID,
            kind = TARGET_BOT,
            targetId = botId,
            title = context.getString(R.string.notification_reply, safeName),
            text = sanitizeNotificationLine(preview, context.getString(R.string.notification_reply_body), MAX_BODY_CHARS),
            passive = !urgent,
            accountDigest = accountDigest,
            eventId = eventId,
        )
    }

    override fun cliSession(
        sessionKey: String,
        title: String,
        body: String,
        accountDigest: String?,
        eventId: String?,
        passive: Boolean,
    ) {
        if (sessionKey.isBlank()) return
        val safeTitle = sanitizeNotificationLine(
            title,
            context.getString(R.string.notification_cli_default_title),
            MAX_TITLE_CHARS,
        )
        val safeBody = sanitizeNotificationLine(
            body,
            context.getString(R.string.notification_cli_waiting),
            MAX_BODY_CHARS,
        )
        post(
            tag = cliTag(sessionKey),
            id = CLI_NOTIFICATION_ID,
            kind = TARGET_CLI,
            targetId = sessionKey,
            title = safeTitle,
            text = safeBody,
            passive = passive,
            accountDigest = accountDigest,
            eventId = eventId,
        )
    }

    override fun cancelBot(botId: String) {
        if (botId.isBlank()) return
        runCatching { NotificationManagerCompat.from(context).cancel(botTag(botId), BOT_NOTIFICATION_ID) }
    }

    override fun cancelCliSession(sessionKey: String) {
        if (sessionKey.isBlank()) return
        runCatching { NotificationManagerCompat.from(context).cancel(cliTag(sessionKey), CLI_NOTIFICATION_ID) }
    }

    override fun cancelAllMessageNotifications() {
        synchronized(recentLock) {
            recentEvents.clear()
            lastSound.clear()
        }
        val systemManager = context.getSystemService(NotificationManager::class.java)
        runCatching {
            systemManager?.activeNotifications?.forEach { active ->
                if (active.tag?.startsWith(TAG_PREFIX) == true) {
                    systemManager.cancel(active.tag, active.id)
                }
            }
            // Also clear legacy untagged notifications from older versions without touching PhoneAccess.
            NotificationManagerCompat.from(context).apply {
                cancel(BOT_NOTIFICATION_ID)
                cancel(CLI_NOTIFICATION_ID)
            }
        }
    }

    override fun isSystemEnabled(): Boolean {
        val compat = NotificationManagerCompat.from(context)
        if (!compat.areNotificationsEnabled()) return false
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            val granted = ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) ==
                PackageManager.PERMISSION_GRANTED
            if (!granted) return false
        }
        val systemManager = context.getSystemService(NotificationManager::class.java)
        val channel = systemManager?.getNotificationChannel(CHANNEL_ID)
        if (channel != null && channel.importance == NotificationManager.IMPORTANCE_NONE) return false
        return true
    }

    private fun rememberEvent(accountDigest: String?, eventId: String?): Boolean {
        val cleanId = eventId?.trim()?.takeIf { it.isNotEmpty() } ?: return true
        val key = "${accountDigest.orEmpty()}|$cleanId"
        synchronized(recentLock) {
            if (!recentEvents.add(key)) return false
            if (recentEvents.size > MAX_RECENT_EVENTS) {
                val oldest = recentEvents.iterator().next()
                recentEvents.remove(oldest)
            }
            return true
        }
    }

    @SuppressLint("MissingPermission")
    private fun post(
        tag: String,
        id: Int,
        kind: String,
        targetId: String,
        title: String,
        text: String,
        accountDigest: String?,
        eventId: String?,
        passive: Boolean = false,
    ) {
        if (!isSystemEnabled()) return
        if (!rememberEvent(accountDigest, eventId)) return
        val intent = buildNotificationIntent(context, kind, targetId, accountDigest)
        val pending = PendingIntent.getActivity(
            context,
            requestCodeFor(kind, targetId),
            intent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val quiet = passive || synchronized(recentLock) {
            val now = android.os.SystemClock.elapsedRealtime()
            lastSound.entries.removeAll { now - it.value >= 30_000L }
            if (tag in lastSound) true else {
                lastSound[tag] = now
                false
            }
        }
        val isAgent = kind == TARGET_CLI
        val builder = NotificationCompat.Builder(context, CHANNEL_ID)
            // Keep the monochrome companion silhouette required by Android for the status bar,
            // and tint its badge with the matching NexAgent / NexBot companion colour.
            .setSmallIcon(R.drawable.ic_notification)
            .setColor(if (isAgent) COLOR_AGENT else COLOR_BOT)
            .setContentTitle(title)
            .setContentText(text)
            .setStyle(NotificationCompat.BigTextStyle().bigText(text))
            .setSilent(quiet)
            .setPriority(NotificationCompat.PRIORITY_DEFAULT)
            .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
            .setAutoCancel(true)
            .setContentIntent(pending)
        plushAvatar(isAgent)?.let { builder.setLargeIcon(it) }
        val notification = builder.build()
        runCatching { NotificationManagerCompat.from(context).notify(tag, id, notification) }
    }

    private fun plushAvatar(isAgent: Boolean): Bitmap? = synchronized(avatarLock) {
        if (isAgent) {
            if (!agentAvatarLoaded) {
                agentAvatar = buildPlushAvatar(isAgent = true)
                agentAvatarLoaded = true
            }
            agentAvatar
        } else {
            if (!botAvatarLoaded) {
                botAvatar = buildPlushAvatar(isAgent = false)
                botAvatarLoaded = true
            }
            botAvatar
        }
    }

    /**
     * Composites the bundled WebP plush body + eyes with the exact placement and tilt from
     * `PlushTabIcon.swift` onto a soft circular backdrop so Android's circular large-icon
     * mask never clips the plush silhouette.
     */
    private fun buildPlushAvatar(isAgent: Boolean): Bitmap? = runCatching {
        val rawSize = runCatching {
            context.resources.getDimensionPixelSize(android.R.dimen.notification_large_icon_width)
        }.getOrDefault(128)
        val size = rawSize.coerceIn(128, 192)
        val bodyName = if (isAgent) "green" else "blue"
        val eyesName = if (isAgent) "green-eyes" else "blue-eyes"
        val faceX = if (isAgent) 0.4553f else 0.414f
        val faceY = if (isAgent) 0.5027f else 0.542f
        val faceWidth = if (isAgent) 0.467f else 0.466f
        val faceTilt = if (isAgent) 8.6f else -9.4f
        val backdrop = if (isAgent) BACKDROP_AGENT else BACKDROP_BOT

        val body = decodePlushAsset(bodyName)
        val eyes = if (body != null) decodePlushAsset(eyesName) else null
        if (body == null || eyes == null) {
            body?.recycle()
            eyes?.recycle()
            if (isAgent) return@runCatching null
            val fallback = BitmapFactory.decodeResource(context.resources, R.drawable.ic_launcher_plush)
                ?: return@runCatching null
            return@runCatching try {
                renderBackdropIcon(size, backdrop) { canvas, paint, ox, oy, plushSize ->
                    drawScaledFit(canvas, fallback, ox, oy, plushSize, paint)
                }
            } finally {
                fallback.recycle()
            }
        }
        try {
            renderBackdropIcon(size, backdrop) { canvas, paint, ox, oy, plushSize ->
                drawScaledFit(canvas, body, ox, oy, plushSize, paint)
                val eyesW = plushSize * faceWidth
                val eyesH = eyesW * (eyes.height.toFloat() / eyes.width.toFloat().coerceAtLeast(1f))
                val eyeCx = ox + plushSize * faceX
                val eyeCy = oy + plushSize * faceY
                canvas.save()
                try {
                    canvas.translate(eyeCx, eyeCy)
                    canvas.rotate(faceTilt)
                    canvas.drawBitmap(eyes, null, RectF(-eyesW / 2f, -eyesH / 2f, eyesW / 2f, eyesH / 2f), paint)
                } finally {
                    canvas.restore()
                }
            }
        } finally {
            body.recycle()
            eyes.recycle()
        }
    }.getOrNull()

    private fun decodePlushAsset(name: String): Bitmap? = runCatching {
        context.assets.open("$PLUSH_ASSET_DIR/$name.webp").use { BitmapFactory.decodeStream(it) }
    }.getOrNull()

    private fun renderBackdropIcon(
        size: Int,
        backdropColor: Int,
        drawPlush: (canvas: Canvas, paint: Paint, ox: Float, oy: Float, plushSize: Float) -> Unit,
    ): Bitmap {
        val output = Bitmap.createBitmap(size, size, Bitmap.Config.ARGB_8888)
        val canvas = Canvas(output)
        val bgPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = backdropColor }
        val half = size / 2f
        canvas.drawCircle(half, half, half, bgPaint)
        val plushSize = size * 0.78f
        val offset = (size - plushSize) / 2f
        val bitmapPaint = Paint(Paint.ANTI_ALIAS_FLAG or Paint.FILTER_BITMAP_FLAG)
        drawPlush(canvas, bitmapPaint, offset, offset, plushSize)
        return output
    }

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
        const val CHANNEL_ID = "nexbot"
        const val EXTRA_TARGET_KIND = "com.nexorai.nexbot.TARGET_KIND"
        const val EXTRA_BOT = "com.nexorai.nexbot.BOT_ID"
        const val EXTRA_CLI_SESSION = "com.nexorai.nexbot.CLI_SESSION_KEY"
        const val EXTRA_ACCOUNT_DIGEST = "com.nexorai.nexbot.ACCOUNT_DIGEST"
        const val TARGET_BOT = "bot"
        const val TARGET_CLI = "cli"
        private const val TAG_PREFIX = "nexbot-msg:"
        private const val BOT_NOTIFICATION_ID = 2101
        private const val CLI_NOTIFICATION_ID = 2102
        private const val MAX_RECENT_EVENTS = 512
        private const val MAX_TITLE_CHARS = 60
        private const val MAX_BODY_CHARS = 150
        private const val PLUSH_ASSET_DIR = "workspace/companions/plush"
        private const val COLOR_AGENT = 0xFF1B9E73.toInt()
        private const val COLOR_BOT = 0xFF3569E8.toInt()
        private const val BACKDROP_AGENT = 0xFFE8F6F0.toInt()
        private const val BACKDROP_BOT = 0xFFECF2FF.toInt()

        internal fun botTag(botId: String): String = "${TAG_PREFIX}bot:$botId"

        internal fun cliTag(sessionKey: String): String = "${TAG_PREFIX}cli:$sessionKey"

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
            val channel = NotificationChannel(
                CHANNEL_ID,
                context.getString(R.string.notification_channel),
                NotificationManager.IMPORTANCE_DEFAULT,
            ).apply {
                description = context.getString(R.string.notification_channel_description)
            }
            manager.createNotificationChannel(channel)
        }
    }
}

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
