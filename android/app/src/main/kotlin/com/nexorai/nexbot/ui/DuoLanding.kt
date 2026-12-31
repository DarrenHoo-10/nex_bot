package com.nexorai.nexbot.ui

import android.webkit.WebView
import androidx.compose.ui.geometry.Offset
import kotlinx.coroutines.delay
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONArray
import kotlin.coroutines.resume

internal data class DuoTarget(val center: Offset, val width: Float)

internal data class DuoLanding(
    val nickname: Boolean = false,
    val dark: Boolean? = null,
    val compact: Boolean = false,
    val sheetY: Float = 0f,
    val safeTop: Float = 0f,
    val left: Float = 0f,
    val width: Float = 0f,
    val blue: DuoTarget? = null,
    val green: DuoTarget? = null,
)

// Mirrors components/auth-handoff.ts. Read geometry only, once React has a destination.
// A missing directory row is final for this animation: never wait for assistant data.
private const val LandingGeometry = """
(() => {
  const root = document.getElementById('root');
  if (!root || !root.firstChild || root.querySelector('.boot[aria-busy=true]')) return null;
  const scene = root.querySelector('.duo-scene[data-step=nickname]');
  if (scene) {
    const rect = scene.getBoundingClientRect();
    if (!rect.height) return null;
    return [1, scene.hasAttribute('data-compact'), rect.bottom,
      rect.top + parseFloat(getComputedStyle(scene).paddingTop), innerWidth];
  }
  const visible = selector => {
    const r = root.querySelector(selector)?.getBoundingClientRect();
    return r && r.width && r.height && r.right > 0 && r.left < innerWidth &&
      r.bottom > 0 && r.top < innerHeight ? [r.left+r.width/2, r.top+r.height/2, r.width] : null;
  };
  return [0, visible('.assistant-contact-row .contact-item > .agent-glyph'),
    visible('.workspace-tab[data-tab="agent"] .workspace-tab-plush'), 0, innerWidth];
})()
"""

internal suspend fun WebView.firstDuoFrame(origin: String): DuoLanding {
    // Don't obscure a boot error or a renderer recovery if Chromium stops replying.
    return withTimeoutOrNull(5_000) {
        var geometry: JSONArray? = null
        while (geometry == null) {
            if (isAttachedToWindow && width > 0 && isEligibleWorkspaceUrl(url, origin)) {
                val result = suspendCancellableCoroutine<String?> { cont ->
                    evaluateJavascript(LandingGeometry) { if (cont.isActive) cont.resume(it) }
                }
                geometry = result?.takeIf { it.startsWith("[") }?.let { runCatching { JSONArray(it) }.getOrNull() }
            }
            if (geometry == null) delay(48)
        }
        val density = resources.displayMetrics.density
        val location = IntArray(2)
        getLocationInWindow(location)
        val x = location[0] / density
        val y = location[1] / density
        val scale = width / density / geometry.optInt(4).coerceAtLeast(1)
        fun target(rect: JSONArray?): DuoTarget? = rect?.let {
            DuoTarget(Offset(x + it.optInt(0) * scale, y + it.optInt(1) * scale), it.optInt(2) * scale)
        }
        val landing = if (geometry.optInt(0) == 1) DuoLanding(
            nickname = true, compact = geometry.optBoolean(1), left = x, width = width / density,
            sheetY = y + geometry.optInt(2) * scale, safeTop = y + geometry.optInt(3) * scale,
        ) else DuoLanding(blue = target(geometry.optJSONArray(1)), green = target(geometry.optJSONArray(2)))
        // onPageFinished alone can precede both the React commit and its first draw.
        suspendCancellableCoroutine { cont ->
            postVisualStateCallback(0, object : WebView.VisualStateCallback() {
                override fun onComplete(requestId: Long) {
                    if (cont.isActive) cont.resume(landing)
                }
            })
        }
    } ?: DuoLanding()
}
