package com.nexorai.nexbot.phone

import android.accessibilityservice.AccessibilityService
import android.graphics.Bitmap
import android.util.Base64
import androidx.annotation.RequiresApi
import com.nexorai.nexbot.core.PhoneRefusal
import java.io.ByteArrayOutputStream
import kotlin.math.roundToInt
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/** A whole-display fallback would also capture other apps, keyboards and notifications. */
@RequiresApi(34)
internal suspend fun captureWindow(service: PhoneService, windowId: Int): JsonObject {
    val result = CompletableDeferred<Bitmap?>()
    service.takeScreenshotOfWindow(windowId, service.mainExecutor, object : AccessibilityService.TakeScreenshotCallback {
        override fun onFailure(errorCode: Int) { result.complete(null) }
        override fun onSuccess(screenshot: AccessibilityService.ScreenshotResult) {
            val bitmap = screenshot.hardwareBuffer.use { buffer ->
                runCatching { Bitmap.wrapHardwareBuffer(buffer, screenshot.colorSpace) }.getOrNull()
            }
            if (!result.complete(bitmap)) bitmap?.recycle()
        }
    })
    try {
        val source = withTimeoutOrNull(5_000) { result.await() } ?: throw PhoneRefusal("无法截取此窗口，请在手机上处理")
        return withContext(Dispatchers.Default) {
            val pixels = requireNotNull(source.copy(Bitmap.Config.ARGB_8888, false))
            val scale = minOf(1.0, 1280.0 / maxOf(pixels.width, pixels.height))
            val image = Bitmap.createScaledBitmap(pixels, (pixels.width * scale).roundToInt().coerceAtLeast(1),
                (pixels.height * scale).roundToInt().coerceAtLeast(1), true)
            try {
                val out = ByteArrayOutputStream()
                check(image.compress(Bitmap.CompressFormat.JPEG, 80, out) && out.size() <= 2_000_000)
                buildJsonObject {
                    put("images", buildJsonArray {
                        add(buildJsonObject {
                            put("type", "image"); put("mimeType", "image/jpeg")
                            put("data", Base64.encodeToString(out.toByteArray(), Base64.NO_WRAP))
                        })
                    })
                }
            } finally {
                if (image !== pixels) image.recycle()
                pixels.recycle()
            }
        }
    } finally {
        if (!result.complete(null)) result.await()?.recycle()
    }
}
