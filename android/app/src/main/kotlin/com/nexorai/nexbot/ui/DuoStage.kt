package com.nexorai.nexbot.ui

import android.graphics.BitmapFactory
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.CubicBezierEasing
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.animateOffset
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.snap
import androidx.compose.animation.core.tween
import androidx.compose.animation.core.updateTransition
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.requiredSize
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.State
import androidx.compose.runtime.getValue
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.MotionDurationScale
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.graphics.ColorFilter
import androidx.compose.ui.graphics.ColorMatrix
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.TransformOrigin
import androidx.compose.ui.graphics.drawscope.scale
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.zIndex
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.currentStateAsState
import kotlinx.coroutines.launch
import kotlin.math.PI
import kotlin.math.cos

internal enum class AuthStep { Launch, Entry, Email, Password, Register, Phone, Wait, Identity, Bind, Nickname }

internal data class AuthScene(
    val step: AuthStep,
    val top: Dp,
    val compact: Boolean = false,
    val busy: Boolean = false,
    val error: Boolean = false,
    val shy: Boolean = false,
)

// Only decoration survives a change of phase. No field, credential or request is held here.
internal class DuoStageState {
    var scene by mutableStateOf<AuthScene?>(null)
    val sheet = Animatable(0f)
    var handingOff by mutableStateOf(true)
    var landing by mutableStateOf<DuoLanding?>(null)
}

internal val LocalDuoIntro = staticCompositionLocalOf { false }
internal val LocalDuoStage = staticCompositionLocalOf<DuoStageState?> { null }
internal val DuoMove = CubicBezierEasing(.16f, 1f, .3f, 1f)
internal val DuoEase = CubicBezierEasing(.23f, 1f, .32f, 1f)
private val Spring = CubicBezierEasing(.22f, 1.08f, .36f, 1f)

@Composable
internal fun animationsAllowed(): Boolean =
    rememberCoroutineScope().coroutineContext[MotionDurationScale]?.scaleFactor != 0f

@Composable
internal fun motionEnabled(): Boolean {
    val lifecycle by LocalLifecycleOwner.current.lifecycle.currentStateAsState()
    return lifecycle.isAtLeast(Lifecycle.State.RESUMED) && animationsAllowed()
}

private enum class Art(val width: Int, val height: Int, val asset: String) {
    Enter(200, 100, "enter-light"),
    Command(56, 51, "home-command"),
    Prompt(64, 59, "home-prompt"),
    Green(152, 144, "green"),
    Blue(160, 160, "blue"),
}

private data class Pose(
    val center: Offset, val scale: Float, val tilt: Float = 0f, val opacity: Float = 1f,
    val gaze: Offset = Offset.Zero,
)

// All five centres share the measured sheet edge. Dimensions below are dp in the 390-wide artwork.
private fun poster(scene: AuthScene, w: Float, height: Float, safe: Float): Map<Art, Pose> {
    val h = scene.top.value
    val room = (h - safe).coerceAtLeast(0f)
    fun at(x: Float, y: Float, scale: Float, tilt: Float = 0f, opacity: Float = 1f, gx: Int = 0, gy: Int = 0) =
        Pose(Offset(w * x, y), scale, tilt, opacity, Offset(gx * .01f, gy * .01f))
    if (scene.step == AuthStep.Launch) {
        val s = minOf(w / 390, height / 844)
        val y = height * .43f
        return mapOf(
            Art.Blue to at(.5f - 2 * s / w, y - 2 * s, .98f * s, -1f),
            Art.Green to at(.62f, y - 26 * s, .52f * s, 8f, 0f),
            Art.Enter to at(.5f, y + 88 * s, .94f * s),
            Art.Command to at(.18f, height * .255f, .86f * s, -12f, .95f),
            Art.Prompt to at(.83f, height * .525f, .86f * s, 10f, .95f),
        )
    }
    val shy = scene.shy && !scene.error
    if (scene.compact) {
        val s = minOf(w / 390, (room + 8) / 86)
        val b = if (scene.step == AuthStep.Register) minOf(.35f, .37f * s) else .39f * s
        val y = h - 30 * s
        val visible = if (room < 20) 0f else 1f
        return mapOf(
            Art.Blue to at(.425f, y, b, -2f, visible, if (shy) 14 else 2, if (shy) -14 else 14),
            Art.Green to at(.585f, y - 2 * s, b * .92f, 5f, visible, if (shy) -12 else -6, if (shy) -10 else 14),
            Art.Enter to at(.43f, h + 14, .42f, 0f, 0f),
            Art.Command to at(.16f, safe + 16, .42f, -14f, 0f),
            Art.Prompt to at(.84f, safe + 18, .42f, 14f, 0f),
        )
    }

    val s = if (scene.step == AuthStep.Register) minOf(w / 390, room / 190, .84f)
            else minOf(w / 390, room / 260, 1.06f)
    fun center(b: Float, drop: Int, bias: Float = .5f) =
        minOf(safe + room * bias, h - 18 - (drop + 46) * b)

    return when (scene.step) {
        AuthStep.Entry, AuthStep.Email -> {
            val single = scene.step == AuthStep.Email
            val b = (if (single) .94f else .89f) * s
            val y = center(b, 56, if (single) .52f else .51f)
            mapOf(
                Art.Blue to at(.42f, y, b, -2f, gx = 2, gy = 10),
                Art.Green to at(.655f, y - 30 * b, (if (single) .78f else .74f) * s, 5.5f, gx = -9, gy = 10),
                Art.Enter to at(.435f, y + 56 * b, .98f * b),
                Art.Command to at(.16f, y - 80 * b, .76f * b, -11f, .96f),
                Art.Prompt to at(.86f, y + 28 * b, .78f * b, 9f, .96f),
            )
        }
        AuthStep.Password -> {
            val b = .94f * s
            val y = center(b, 56)
            mapOf(
                Art.Blue to at(.455f, y, b, if (shy) -4.5f else 1.5f, gx = if (shy) 14 else 0, gy = if (shy) -15 else 13),
                Art.Green to at(.745f, y - 42 * b, .62f * s, 7f, .95f, if (shy) -10 else -14, if (shy) -10 else 4),
                Art.Enter to at(.47f, y + 56 * b, .96f * b),
                Art.Command to at(.15f, y - 62 * b, .72f * b, -15f, .92f),
                Art.Prompt to at(.86f, y + 22 * b, .62f * b, 14f, .82f),
            )
        }
        AuthStep.Register -> {
            val b = .82f * s
            val y = center(b, 52, .46f)
            mapOf(
                Art.Blue to at(.38f, y, b, -1.5f, gx = 8, gy = 10),
                Art.Green to at(.635f, y - 10 * b, .74f * s, 4f, gx = -10, gy = 10),
                Art.Enter to at(.395f, y + 52 * b, .94f * b),
                Art.Command to at(.135f, y - 44 * b, .66f * b, -12f, .9f),
                Art.Prompt to at(.87f, y + 16 * b, .66f * b, 10f, .9f),
            )
        }
        AuthStep.Phone -> {
            val b = .84f * s
            val y = center(b, 55)
            mapOf(
                Art.Blue to at(.36f, y, b, -3f, gx = 10, gy = 11),
                Art.Green to at(.665f, y - 12 * b, b, -3.5f, gx = -10, gy = 12),
                Art.Enter to at(.375f, y + 55 * b, .96f * b),
                Art.Command to at(.14f, y - 66 * b, .70f * b, -12f, .86f),
                Art.Prompt to at(.865f, y - 58 * b, .82f * b, 11f, .96f),
            )
        }
        AuthStep.Wait -> {
            val b = .88f * s
            val y = center(b, 56)
            mapOf(
                Art.Blue to at(.35f, y, b, -3f, gx = 13, gy = -10),
                Art.Green to at(.68f, y - 28 * b, .86f * s, 4f, gx = 12, gy = -12),
                Art.Enter to at(.365f, y + 56 * b, .98f * b),
                Art.Command to at(.16f, y - 82 * b, .80f * b, -10f, .94f),
                Art.Prompt to at(.86f, y + 32 * b, .78f * b, 10f, .94f),
            )
        }
        AuthStep.Identity, AuthStep.Bind -> {
            val b = .86f * s
            val y = center(b, 55)
            mapOf(
                Art.Blue to at(.355f, y, b, 3f, gx = 15, gy = -3),
                Art.Green to at(.67f, y - 12 * b, .80f * s, -5f, gx = -15, gy = 4),
                Art.Enter to at(.37f, y + 55 * b, .96f * b),
                Art.Command to at(.145f, y - 76 * b, .74f * b, -12f, .92f),
                Art.Prompt to at(.855f, y - 72 * b, .74f * b, 12f, .92f),
            )
        }
        AuthStep.Nickname -> {
            val b = .95f * s
            val y = center(b, 56, .51f)
            mapOf(
                Art.Blue to at(.415f, y, b, -1f, gx = 3, gy = 12),
                Art.Green to at(.675f, y - 28 * b, .80f * s, -4f, gx = -10, gy = 11),
                Art.Enter to at(.435f, y + 56 * b, .98f * b),
                Art.Command to at(.15f, y - 78 * b, .76f * b, -11f, .94f),
                Art.Prompt to at(.865f, y + 30 * b, .76f * b, 9f, .94f),
            )
        }
        AuthStep.Launch -> error("Launch is positioned independently of the sheet")
    }
}

@Composable
private fun keycaps(): Map<Art, ImageBitmap> {
    val assets = LocalContext.current.assets
    return remember(assets) {
        // build-android-ui copies companions verbatim. Only Vite imports carry a content hash.
        val files = assets.list("workspace/assets").orEmpty()
        buildMap {
            for (key in listOf(Art.Enter, Art.Command, Art.Prompt)) {
                val path = if (key == Art.Enter) "workspace/companions/plush/enter-light.webp" else {
                    val file = files.firstOrNull { it.startsWith("${key.asset}-") && it.endsWith(".webp") } ?: continue
                    "workspace/assets/$file"
                }
                assets.open(path).use { stream ->
                    BitmapFactory.decodeStream(stream)?.let { put(key, it.asImageBitmap()) }
                }
            }
        }
    }
}

@Composable
internal fun DuoBackdrop(stage: DuoStageState, ready: Boolean = false, onFinished: () -> Unit = {}) {
    val landing = stage.landing.takeIf { ready }
    val nickname = landing?.nickname == true
    val cover = remember { Animatable(1f) }
    val jump = remember { Animatable(1f) }
    val exit = remember { Animatable(0f) }
    val dark = landing?.dark ?: (MaterialTheme.colorScheme.background.luminance() < .5f)
    val sheetColor = if (dark) DarkColors.background else LightColors.background
    val sky = if (dark) Color(0xFF12192B) else Color(0xFFF1F5FE)
    val horizon = if (dark) Color(0xFF1C2C50) else Color(0xFFDCE9FC)
    val shade = if (dark) Color(0x8F030616) else Color(0x381E3B77)
    val dim = remember(dark) {
        if (!dark) null else ColorFilter.colorMatrix(ColorMatrix().apply { setToScale(.92f, .92f, .92f, 1f) })
    }
    val moving = motionEnabled()
    val caps = keycaps()
    LaunchedEffect(ready, moving) {
        if (!ready) {
            stage.handingOff = true
            stage.landing = null
            cover.snapTo(1f)
            exit.snapTo(0f)
            jump.snapTo(1f)
        } else if (moving && stage.scene != null) {
            jump.snapTo(0f)
            jump.animateTo(1f, tween(560, easing = LinearEasing))
        }
    }
    LaunchedEffect(landing != null, moving) {
        if (landing == null) return@LaunchedEffect
        val duration = when {
            !moving -> 150
            nickname -> 460
            landing.blue == null && landing.green == null -> 220
            else -> 360
        }
        launch {
            cover.animateTo(0f, tween(if (nickname && moving) 140 else 150,
                delayMillis = if (nickname && moving) 260 else 0, easing = DuoEase))
        }
        exit.animateTo(1f, tween(duration, easing = LinearEasing))
        stage.handingOff = false
        onFinished()
    }
    BoxWithConstraints(Modifier.fillMaxSize()) {
        val base = stage.scene ?: AuthScene(AuthStep.Launch, maxHeight + 28.dp)
        val scene = when {
            landing?.nickname == true -> AuthScene(AuthStep.Nickname, landing.sheetY.dp, landing.compact)
            // Reclaim the IME space as the native editor disappears, even on a slow WebView.
            ready && base.compact -> AuthScene(AuthStep.Nickname, maxHeight * .62f)
            ready -> base.copy(busy = false, error = false, shy = false)
            else -> base
        }
        val safe = if (landing?.nickname == true) landing.safeTop else with(LocalDensity.current) {
            maxOf(16f, WindowInsets.safeDrawing.getTop(this).toDp().value)
        }
        val positions = remember(scene, maxWidth, maxHeight, safe, landing) {
            if (landing?.nickname == true && landing.width > 0) {
                poster(scene, landing.width, maxHeight.value, safe).mapValues { (_, pose) ->
                    pose.copy(center = pose.center + Offset(landing.left, 0f))
                }
            } else poster(scene, maxWidth.value, maxHeight.value, safe)
        }
        val transition = updateTransition(positions, label = "Duo")
        // Only graphicsLayer blocks read the phase, so idle frames never trigger composition or measurement.
        val clock = if (moving) rememberInfiniteTransition(label = "Duo clock").animateFloat(
            0f, 820800f, infiniteRepeatable(tween(820800, easing = LinearEasing)), label = "Time",
        ) else remember { mutableStateOf(0f) }

        // Lend the third idle layer to one pair of eyes for a short blink, holding the keys still.
        val blink = remember(clock) {
            derivedStateOf {
                val t = clock.value % 14000
                when {
                    t in 1260f..1428f -> 1f - kotlin.math.abs(t - 1344f) / 84
                    t in 8250f..8448f -> kotlin.math.abs(t - 8349f) / 99 - 1f
                    else -> 0f
                }
            }
        }
        Canvas(Modifier.fillMaxSize().graphicsLayer { alpha = cover.value }) {
            drawRect(Brush.linearGradient(.16f to sky, .92f to horizon,
                start = Offset(size.width * .5f - size.height * .0175f, 0f),
                end = Offset(size.width * .5f + size.height * .0175f, size.height)))
        }
        val launch = scene.step == AuthStep.Launch
        LaunchedEffect(scene.top, moving) {
            if (!moving || launch) stage.sheet.snapTo(scene.top.value)
            else stage.sheet.animateTo(scene.top.value, tween(460, easing = DuoMove))
        }
        @Composable
        fun Layer(art: Art) {
            val actor = art == Art.Blue || art == Art.Green
            val front = art == Art.Green && (scene.step == AuthStep.Phone || scene.step == AuthStep.Wait)
            val curve = if (actor) Spring else DuoMove
            val center = transition.animateOffset({ if (moving) tween(460, easing = curve) else snap() }, label = "Position") {
                it.getValue(art).center
            }
            val scale = transition.animateFloat({ if (moving) tween(460, easing = curve) else snap() }, label = "Size") {
                it.getValue(art).scale
            }
            val tilt = transition.animateFloat({ if (moving) tween(460, easing = curve) else snap() }, label = "Tilt") {
                it.getValue(art).tilt
            }
            val opacity = transition.animateFloat({ tween(if (actor) 260 else 240, easing = DuoEase) }, label = "Opacity") {
                it.getValue(art).opacity
            }
            val target = when (art) {
                Art.Blue -> landing?.blue
                Art.Green -> landing?.green
                else -> null
            }
            val waveAway = art == Art.Green && target == null && !nickname
            Box(
                Modifier.requiredSize(art.width.dp, art.height.dp).zIndex(if (front) 1f else 0f)
                    .graphicsLayer {
                        val f = exit.value
                        val flight = if (moving && (target != null || waveAway)) DuoMove.transform(f) else 0f
                        val end = target?.center ?: Offset(maxWidth.value * .78f, safe + 10)
                        val xy = center.value + (end - center.value) * flight
                        translationX = xy.x * density - size.width / 2
                        translationY = xy.y * density - size.height / 2
                        val toScale = target?.width?.div(art.width) ?: .30f
                        scaleX = scale.value + (toScale - scale.value) * flight
                        scaleY = scaleX
                        rotationZ = tilt.value * (1f - flight) + if (waveAway) 14f * flight else 0f
                        if (moving && ready && jump.value < 1f && (actor || art == Art.Enter)) {
                            val t = jump.value
                            val peak = when {
                                t < .18f -> 0f
                                t < .46f -> Spring.transform((t - .18f) / .28f)
                                t < .72f -> 1f - Spring.transform((t - .46f) / .26f)
                                else -> 0f
                            }
                            val press = when {
                                t < .18f -> t / .18f
                                t < .46f -> 1 - (t - .18f) / .28f
                                t < .72f -> .65f * (t - .46f) / .26f
                                else -> .65f * (1 - t) / .28f
                            }
                            if (actor) {
                                translationY += (5 * press - (if (art == Art.Blue) 22 else 20) * peak) * density * scaleX
                                translationX += (if (art == Art.Blue) 9 else -11) * peak * density * scaleX
                                rotationZ += (if (art == Art.Blue) 8 else -10) * peak
                                scaleX *= 1 + .06f * press - .03f * peak
                                scaleY *= 1 - .09f * press + .04f * peak
                            } else {
                                translationY += (2 * press - peak) * density
                                scaleY *= 1 - .04f * press
                            }
                        }
                        val fade = when {
                            nickname || (target != null && moving) -> ((f - .56f) / .44f).coerceIn(0f, 1f)
                            else -> f
                        }
                        alpha = opacity.value * (1f - fade)
                    },
            ) {
                if (actor) {
                    val gaze = transition.animateOffset({ if (moving) tween(220, easing = DuoEase) else snap() }, label = "Gaze") {
                        it.getValue(art).gaze
                    }
                    PlushActor(art == Art.Blue, scene, moving, clock, gaze, blink)
                } else {
                    caps[art]?.let { image ->
                        Keycap(art, image, dim, shade)
                    }
                }
            }
        }
        // Both small keycaps share one idle layer. No keycap loop while typing or waiting.
        Box(Modifier.fillMaxSize().graphicsLayer {
            if (moving && !scene.compact && !scene.busy && scene.step != AuthStep.Wait) {
                val t = clock.value
                val phase = t % 14000
                val hold = when {
                    phase in 1260f..1428f -> phase - 1260f
                    phase in 8250f..8448f -> phase - 8250f
                    else -> 0f
                }
                translationY = -6 * density * wave(t - hold, 10800)
            }
        }) {
            Layer(Art.Command)
            Layer(Art.Prompt)
        }
        Layer(Art.Enter)
        Layer(Art.Green)
        Layer(Art.Blue)
        if (launch) {
            Text("NexBot", Modifier.align(Alignment.Center).graphicsLayer { alpha = cover.value; translationY = maxHeight.toPx() * .15f },
                fontSize = 22.sp, fontWeight = FontWeight.SemiBold, color = if (dark) Color(0xFFF4F7FF) else Color(0xFF101625))
        }
        val shape = RoundedCornerShape(topStart = 28.dp, topEnd = 28.dp)
        Box(Modifier.fillMaxSize().zIndex(2f).graphicsLayer {
            alpha = cover.value
            translationY = if (launch) size.height + 28.dp.toPx() else stage.sheet.value * density
        }.shadow(10.dp, shape).background(sheetColor))
    }
}

private fun wave(time: Float, period: Int): Float =
    (.5 - .5 * cos(2 * PI * (time % period) / period)).toFloat()

@Composable
private fun Keycap(art: Art, image: ImageBitmap, dim: ColorFilter?, shade: Color) {
    Box(Modifier.fillMaxSize()) {
        val enter = art == Art.Enter
        Canvas(Modifier.fillMaxSize()) {
            val center = Offset(size.width * .5f, size.height * .96f)
            val radius = size.width * .44f
            scale(1f, if (enter) .18f else .38f, center) {
                drawCircle(Brush.radialGradient(listOf(shade, Color.Transparent), center, radius), radius, center)
            }
        }
        Image(image, null, Modifier.fillMaxSize(), contentScale = ContentScale.FillBounds, colorFilter = dim)
        if (enter) Canvas(Modifier.fillMaxSize()) {
            val center = Offset(size.width * .47f, size.height * .18f)
            val radius = size.width * .23f
            scale(1f, .24f, center) {
                drawCircle(Brush.radialGradient(listOf(Color(0x5C102456), Color.Transparent), center, radius), radius, center)
            }
        }
    }
}

@Composable
private fun PlushActor(blue: Boolean, scene: AuthScene, moving: Boolean, clock: State<Float>, gaze: State<Offset>, blink: State<Float>) {
    val look = if (blue) CompanionLook.Blue else CompanionLook.Green
    val layers = companionLayers(look)
    val waiting = !blue && scene.step == AuthStep.Wait
    val bounce = remember { Animatable(1f) }
    val wobble = remember { Animatable(1f) }
    LaunchedEffect(scene.step, moving) {
        if (moving && blue && scene.step == AuthStep.Launch) {
            bounce.snapTo(0f)
            bounce.animateTo(1f, tween(760, easing = LinearEasing))
        } else bounce.snapTo(1f)
    }
    LaunchedEffect(scene.error, moving) {
        if (moving && blue && scene.error) {
            wobble.snapTo(0f)
            wobble.animateTo(1f, tween(520, easing = LinearEasing))
        } else wobble.snapTo(1f)
    }
    Box(Modifier.fillMaxSize().graphicsLayer {
        transformOrigin = TransformOrigin(.5f, .88f)
        if (moving) {
            val time = clock.value
            when {
                blue && wobble.value < 1f -> rotationZ = -6f * kotlin.math.sin(wobble.value * 5f * PI).toFloat() * (1f - wobble.value)
                blue && bounce.value < 1f -> {
                    val f = bounce.value
                    translationY = -18 * density * (1f - f) * cos(3 * PI * f).toFloat()
                    rotationZ = -3 * (1f - f)
                }
                waiting -> {
                    val f = wave(time, 3400)
                    translationX = (14 * f - 5) * density
                    translationY = (2 - 6 * f) * density
                    rotationZ = 17 * f - 6
                }
                scene.busy -> {
                    val f = wave(time, if (blue) 1350 else 1650)
                    translationY = -5 * density * f
                    rotationZ = if (blue) -1.5f + 4 * f else 5f - 11 * f
                    scaleY = 1f + .03f * f
                }
                blue -> {
                    val f = wave(time, 3800)
                    scaleX = 1f - .008f * f
                    scaleY = 1f + .018f * f
                    rotationZ = .7f * f
                }
                else -> {
                    val f = wave(time, 4800)
                    translationX = f * density
                    translationY = -3 * f * density
                    rotationZ = 1.8f * f
                }
            }
        }
    }) {
        Image(layers[0], null, Modifier.fillMaxSize(), contentScale = ContentScale.FillBounds)
        Image(layers[1], null, Modifier.fillMaxSize().graphicsLayer {
            val g = when {
                moving && waiting -> Offset(-.12f + .28f * wave(clock.value, 3400), -.1f)
                moving && blue && scene.busy -> {
                    val shift = wave(clock.value, 1350) * .16f
                    Offset(shift - .06f, .08f - shift)
                }
                else -> gaze.value
            }
            translationX = size.width * (look.x - .5f + look.width * g.x)
            translationY = size.height * (look.y - .5f) + size.width * look.width * .61f * g.y
            rotationZ = look.tilt
            scaleX = look.width
            val eyelid = when {
                blue && wobble.value < 1f -> .66f
                !moving || scene.busy || waiting -> 1f
                else -> 1f - .93f * (if (blue) blink.value else -blink.value).coerceAtLeast(0f)
            }
            scaleY = look.width * eyelid
        })
    }
}
