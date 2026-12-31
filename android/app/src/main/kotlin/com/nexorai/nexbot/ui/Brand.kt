package com.nexorai.nexbot.ui

import android.graphics.BitmapFactory
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.Image
import androidx.compose.runtime.remember
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalContext
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.size
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import com.nexorai.nexbot.core.BotRow
import com.nexorai.nexbot.sync.Repository
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import org.json.JSONObject

// The old Compose reference screens share the workspace artwork and default ID order.
// Production selection, motion and custom images are handled by WorkspaceScreen's WebView.
enum class CompanionLook(
    val file: String,
    val x: Float = 0f,
    val y: Float = 0f,
    val width: Float = 0f,
    val tilt: Float = 0f,
    val externalAsset: String? = null,
) {
    Blue("blue", .414f, .542f, .42f, -9.4f),
    Green("green", .4553f, .5027f, .421f, 8.6f),
    Apricot("apricot", .53f, .55f, .41f, -5.7f),
    Iris("iris", .46f, .56f, .41f, 4.9f),
    Petal("petal", .52f, .62f, .38f, 6.6f),
    Slate("slate", .54f, .56f, .41f, -2f),
    Gold("gold", .524f, .509f, .394f, -6.5f),
    Lagoon("lagoon", .377f, .584f, .385f, 5f),
    Berry("berry", .521f, .458f, .41f, -4.1f),
    Grok("grok", externalAsset = "grok-bot.png"),
    Muse("muse", externalAsset = "muse-jolly.png"),
    Dot("dot", externalAsset = "openai-dot.png");

    companion object {
        private val plush = entries.filter { it.externalAsset == null }
        // Unselected bots keep their original hash slots as the catalog grows.
        private val defaults = listOf(Blue, Green, Apricot, Iris, Petal, Slate)

        fun appearanceOf(bot: BotRow?, firstId: String?): CompanionLook {
            if (bot == null || bot.id.isEmpty() || bot.id == firstId) return Blue
            return defaults[(bot.id.hashCode().toUInt() % defaults.size.toUInt()).toInt()]
        }

        /** Match the workspace avatar. Uploaded and unknown external images have no bundled artwork. */
        fun chosen(bot: BotRow?, bots: List<BotRow>): CompanionLook? {
            val saved = bot?.appearanceJson?.let { runCatching { JSONObject(it) }.getOrNull() }
            if (saved != null) {
                val id = saved.optString("id")
                when (saved.optString("kind")) {
                    "external" -> return entries.firstOrNull { it.externalAsset != null && it.file == id }
                    "plush" -> plush.firstOrNull { it.file == id }?.let { return it }
                    else -> return null
                }
            }
            val first = bots.filter { it.createdAt != null }.minWithOrNull(compareBy<BotRow>({ it.createdAt }, { it.id }))
            return appearanceOf(bot, (first ?: bots.firstOrNull())?.id)
        }
    }
}

enum class CompanionState { Idle, Thinking, Working, Approval, Done, Failed, Paused, Offline }

fun companionState(state: Repository.UiState, bot: BotRow): CompanionState {
    if (!state.connected) return CompanionState.Offline
    if (state.approvals.any { it.botId == bot.id }) return CompanionState.Approval
    val task = state.tasks.firstOrNull { it.botId == bot.id }
    return when (task?.status) {
        "failed", "needs_reconciliation" -> CompanionState.Failed
        "paused", "cancelled", "rejected" -> CompanionState.Paused
        "succeeded" -> CompanionState.Done
        "queued" -> CompanionState.Thinking
        "running" -> if (task?.activeTool != null) CompanionState.Working else CompanionState.Thinking
        null -> CompanionState.Idle
        else -> CompanionState.Working
    }
}

fun companionLabel(state: CompanionState): String = when (state) {
    CompanionState.Idle -> "准备好了"
    CompanionState.Thinking -> "正在思考"
    CompanionState.Working -> "正在执行"
    CompanionState.Approval -> "等你批准"
    CompanionState.Done -> "已完成"
    CompanionState.Failed -> "执行未完成"
    CompanionState.Paused -> "已暂停"
    CompanionState.Offline -> "正在重新连接"
}

fun companionBadge(state: CompanionState, extra: NexExtraColors): Color? = when (state) {
    CompanionState.Approval -> extra.statusApproval
    CompanionState.Failed -> extra.statusFailed
    CompanionState.Offline, CompanionState.Paused -> extra.statusOffline
    CompanionState.Thinking, CompanionState.Working -> Color(0xFF398B76)
    CompanionState.Idle, CompanionState.Done -> null
}

@Composable
fun NexMark(size: Dp, modifier: Modifier = Modifier) {
    val assets = LocalContext.current.assets
    val icon = remember(assets) {
        assets.open("workspace/brand/nexbot-mark.webp").use { stream ->
            requireNotNull(BitmapFactory.decodeStream(stream)).asImageBitmap()
        }
    }
    Image(icon, null, modifier.size(size))
}

@Composable
private fun companionLayers(appearance: CompanionLook): List<androidx.compose.ui.graphics.ImageBitmap> {
    val assets = LocalContext.current.assets
    return remember(appearance, assets) {
        val eyes = if (appearance == CompanionLook.Green) "green-eyes" else "blue-eyes"
        listOf(appearance.file, eyes).map { file ->
            assets.open("workspace/companions/plush/$file.webp").use { stream ->
                requireNotNull(BitmapFactory.decodeStream(stream)).asImageBitmap()
            }
        }
    }
}

@Composable
fun LaunchMascot() {
    val look = CompanionLook.Blue
    val layers = companionLayers(look)
    val phase = rememberInfiniteTransition(label = "launch").animateFloat(
        initialValue = 0f,
        targetValue = 1f,
        animationSpec = infiniteRepeatable(tween(2800, easing = LinearEasing)),
        label = "glance",
    )
    fun ease(start: Float, end: Float): Float {
        val t = ((phase.value - start) / (end - start)).coerceIn(0f, 1f)
        return t * t * (3f - 2f * t)
    }
    Box(Modifier.size(64.dp).semantics { contentDescription = "NexBot 正在启动" }.graphicsLayer {
        val tilt = ease(0f, .21f) - ease(.27f, .53f)
        val turn = ease(.31f, .54f) - ease(.59f, .84f)
        rotationZ = 10f * tilt - 8f * turn
        translationY = -size.height * (.035f * tilt + .015f * turn)
    }) {
        Image(layers[0], null, Modifier.fillMaxSize())
        Image(layers[1], null, Modifier.fillMaxSize().graphicsLayer {
            val right = ease(0f, .13f) - ease(.26f, .42f)
            val left = ease(.31f, .45f) - ease(.58f, .74f)
            val blink = ease(.29f, .32f) - ease(.32f, .36f)
            translationX = size.width * (look.x - .5f + look.width * (.24f * right - .13f * left))
            translationY = size.height * (look.y - .5f - look.width * .61f * (.24f * right + .05f * left))
            rotationZ = look.tilt
            scaleX = look.width
            scaleY = look.width * (1f - .9f * blink)
        })
    }
}

@Composable
fun CompanionAvatar(
    bot: BotRow?,
    allBots: List<BotRow>,
    size: Dp,
    state: CompanionState = CompanionState.Idle,
    modifier: Modifier = Modifier,
) {
    // This reference view can draw only bundled body and eye layers.
    val appearance = bot?.appearanceJson?.let { CompanionLook.chosen(bot, allBots) }
        ?.takeIf { it.externalAsset == null } ?: CompanionLook.appearanceOf(bot, allBots.firstOrNull()?.id)
    val extra = LocalNexExtra.current
    val badgePx = with(androidx.compose.ui.platform.LocalDensity.current) { size.toPx() }
    Box(
        modifier = modifier
            .size(size)
            .rotate(if (state == CompanionState.Approval) -6f else 0f),
    ) {
        val layers = companionLayers(appearance)
        Image(layers[0], null, Modifier.fillMaxSize())
        Image(layers[1], null, Modifier.fillMaxSize().graphicsLayer {
            translationX = (appearance.x - .5f) * badgePx
            translationY = (appearance.y - .5f) * badgePx
            rotationZ = appearance.tilt
            scaleX = appearance.width
            scaleY = appearance.width * when (state) {
                CompanionState.Offline -> .105f
                CompanionState.Paused -> .54f
                CompanionState.Failed -> .64f
                else -> 1f
            }
        })
        companionBadge(state, extra)?.let { color ->
            Canvas(Modifier.fillMaxSize()) {
                drawCircle(color, radius = badgePx * 0.11f, center = Offset(badgePx * 0.88f, badgePx * 0.88f))
                drawCircle(
                    color = extra.sidebar,
                    radius = badgePx * 0.15f,
                    center = Offset(badgePx * 0.88f, badgePx * 0.88f),
                    style = Stroke(width = badgePx * 0.045f),
                )
            }
        }
    }
}

fun timeLabel(epochMs: Long, zone: ZoneId = ZoneId.systemDefault()): String =
    DateTimeFormatter.ofPattern("HH:mm").withZone(zone).format(Instant.ofEpochMilli(epochMs))

fun dayLabel(epochMs: Long, now: Long = System.currentTimeMillis(), zone: ZoneId = ZoneId.systemDefault()): String {
    val day = Instant.ofEpochMilli(epochMs).atZone(zone).toLocalDate()
    val today = Instant.ofEpochMilli(now).atZone(zone).toLocalDate()
    return when {
        day == today -> "今天"
        day == today.minusDays(1) -> "昨天"
        day.year == today.year -> DateTimeFormatter.ofPattern("M月d日").format(day)
        else -> DateTimeFormatter.ofPattern("yyyy年M月d日").format(day)
    }
}
