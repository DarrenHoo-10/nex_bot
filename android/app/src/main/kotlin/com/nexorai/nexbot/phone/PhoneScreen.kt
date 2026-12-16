package com.nexorai.nexbot.phone

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.GestureDescription
import android.app.AlertDialog
import android.app.KeyguardManager
import android.content.Intent
import android.graphics.Path
import android.graphics.Rect
import android.os.Build
import android.os.Bundle
import android.os.PowerManager
import android.os.SystemClock
import android.view.Display
import android.view.WindowManager
import android.view.accessibility.AccessibilityNodeInfo
import android.view.accessibility.AccessibilityWindowInfo
import com.nexorai.nexbot.core.PhoneRefusal
import com.nexorai.nexbot.core.phoneDigest
import java.util.UUID
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.int
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put

private fun refuse(reason: String): Nothing = throw PhoneRefusal(reason)
private val sensitive = Regex("密码|验证码|动态口令|付款码|收款码|银行卡号|确认支付|支付密码|password|passcode|verification code|one.time (?:code|password)|credit card|security code|\\botp\\b", RegexOption.IGNORE_CASE)
private val protectedAction = Regex("支付|付款|转账|汇款|授权登录|同意授权|pay now|transfer money|authorize", RegexOption.IGNORE_CASE)
private val unsafeText = Regex("[\\p{Cc}\\p{Cs}\\p{Zl}\\p{Zp}\\u202a-\\u202e\\u2066-\\u2069]")
internal val phoneActions = mapOf(
    "list_apps" to "查看授权应用", "open_app" to "打开应用", "get_state" to "读取页面",
    "tap" to "点击", "long_press" to "长按", "input_text" to "输入文字", "scroll" to "滚动",
    "swipe" to "滑动", "back" to "返回", "home" to "回到桌面", "screenshot" to "截取窗口并发送给模型",
)

/** A node number is scoped to one observation by one task. Node handles live only for the scan. */
internal class PhoneScreen(
    private val service: PhoneService,
    private val access: PhoneAccess,
    private val grant: PhoneGrant,
) {
    private val power = requireNotNull(service.getSystemService(PowerManager::class.java))
    private val keyguard = requireNotNull(service.getSystemService(KeyguardManager::class.java))
    private data class Observation(val task: String, val digest: String, val at: Long = SystemClock.elapsedRealtime()) {
        val token = phoneDigest(UUID.randomUUID().toString()).take(16)
    }
    private var last: Observation? = null
    fun invalidate() { last = null }

    private fun checkAccess() {
        if (!access.bound || access.current() != grant || !access.notificationsEnabled()) refuse("手机授权已失效")
        if (!power.isInteractive || keyguard.isDeviceLocked || keyguard.isKeyguardLocked) {
            invalidate()
            refuse("请先在手机上解锁")
        }
    }

    suspend fun execute(taskId: String, args: JsonObject, dispatched: () -> Unit): JsonObject {
        checkAccess()
        val op = args.getValue("operation").jsonPrimitive.content
        val params = args["parameters"]?.jsonObject ?: JsonObject(emptyMap())
        val label = phoneActions[op] ?: refuse("不支持的手机操作")
        access.show(label)
        try {
            if (op == "list_apps" || op == "open_app") {
                val allowed = withContext(Dispatchers.IO) { access.apps().filterKeys { access.allowed(grant, it) } }
                checkAccess()
                if (op == "list_apps") return buildJsonObject {
                    put("apps", buildJsonArray {
                        for ((pkg, name) in allowed) add(buildJsonObject { put("packageName", pkg); put("name", name) })
                    })
                }
                val target = params.getValue("packageName").jsonPrimitive.content
                if (target !in allowed) refuse("应用未授权，请在手机上选择应用")
                val intent = service.packageManager.getLaunchIntentForPackage(target) ?: refuse("无法启动该应用")
                if (intent.component?.packageName != target) refuse("应用入口已变化")
                invalidate()
                checkAccess()
                dispatched()
                service.startActivity(intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
                return accepted()
            }
            if (op == "get_state") {
                invalidate()
                return withScreen { screen ->
                    val observed = Observation(taskId, screen.digest)
                    last = observed
                    buildJsonObject {
                        put("snapshot", observed.token); put("packageName", screen.pkg); put("nodes", screen.nodes)
                        put("truncated", screen.truncated); put("canScreenshot", !screen.truncated && Build.VERSION.SDK_INT >= 34)
                    }
                }
            }
            val snapshot = params.getValue("snapshot").jsonPrimitive.content
            val observed = last?.takeIf { it.token == snapshot && it.task == taskId } ?: refuse("请先重新读取当前页面")
            invalidate() // A refusal, timeout or cancellation also consumes this observation.
            val nodeId = params["node"]?.jsonPrimitive?.int
            val input = params["text"]?.jsonPrimitive?.content
            val direction = params["direction"]?.jsonPrimitive?.content
            if (op == "input_text" && (input == null || input.length > 500 || unsafeText.containsMatchIn(input) || sensitive.containsMatchIn(input))) refuse("仅允许输入普通单行文本")
            if (op == "screenshot" && Build.VERSION.SDK_INT < 34) refuse("仅 Android 14 及以上支持单窗口截图")
            // Never let a caller assert that a click is harmless. Confirm against the actual control.
            if (op != "scroll") {
                val description = withScreen { screen ->
                    screen.verify(observed)
                    val target = nodeId?.let { screen.target(it) }
                    val text = target?.let { node -> listOfNotNull(node.text, node.contentDescription, node.hintText, node.viewIdResourceName).joinToString(" · ") }
                    if (text != null && protectedAction.containsMatchIn(text)) refuse("请在手机上亲自完成此操作")
                    val control = text?.let { "控件 $nodeId  ${it.replace(unsafeText, " ").take(120)}" }
                    val value = input?.let { if (it.isEmpty()) "清空输入框" else "替换为「$it」" }
                    listOfNotNull(screen.pkg, label, control, direction, value).joinToString("\n")
                }
                confirm(description)
            }
            val window = withScreen { screen ->
                screen.verify(observed)
                val node = nodeId?.let { screen.target(it) }
                if (op != "screenshot") dispatched()
                val ok = when (op) {
                    "tap" -> node?.isClickable == true && node.performAction(AccessibilityNodeInfo.ACTION_CLICK)
                    "long_press" -> node?.isLongClickable == true && node.performAction(AccessibilityNodeInfo.ACTION_LONG_CLICK)
                    "input_text" -> node?.isEditable == true && node.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, Bundle().apply {
                        putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, input)
                    })
                    "scroll" -> node?.isScrollable == true && node.performAction(when (direction) {
                        "forward" -> AccessibilityNodeInfo.ACTION_SCROLL_FORWARD
                        "backward" -> AccessibilityNodeInfo.ACTION_SCROLL_BACKWARD
                        else -> refuse("滚动方向无效")
                    })
                    "back" -> service.performGlobalAction(AccessibilityService.GLOBAL_ACTION_BACK)
                    "home" -> service.performGlobalAction(AccessibilityService.GLOBAL_ACTION_HOME)
                    "swipe", "screenshot" -> true
                    else -> false
                }
                if (!ok) refuse("控件未接受操作，请重新读取页面")
                screen.windowId to screen.bounds
            }
            if (op == "swipe") swipe(window.first, window.second, direction)
            if (op == "screenshot" && Build.VERSION.SDK_INT >= 34) {
                val image = captureWindow(service, window.first)
                withScreen { it.verify(observed) }
                return image
            }
            return accepted()
        } finally {
            if (access.current() == grant && access.bound) access.show("已连接 · ${grant.packages.size} 个应用")
        }
    }

    private fun accepted() = buildJsonObject { put("accepted", true); put("next", "get_state") }

    private suspend fun confirm(description: String) {
        val decision = CompletableDeferred<Boolean>()
        val dialog = AlertDialog.Builder(service, android.R.style.Theme_DeviceDefault_Dialog_Alert)
            .setTitle("NexBot 请求操作手机").setMessage(description)
            .setNegativeButton("拒绝") { _, _ -> decision.complete(false) }
            .setPositiveButton("允许这一次") { _, _ -> decision.complete(true) }
            .setOnCancelListener { decision.complete(false) }.create()
        dialog.window?.setType(WindowManager.LayoutParams.TYPE_ACCESSIBILITY_OVERLAY)
        try {
            dialog.showProtected()
            val approved = withTimeoutOrNull(45_000) {
                while (!decision.isCompleted) {
                    checkAccess()
                    delay(200)
                }
                decision.await()
            }
            if (approved != true) refuse("手机端拒绝或未确认操作，请勿重试")
        } finally {
            dialog.dismiss()
        }
        delay(180) // Give focus back before resolving the original node again.
        checkAccess()
    }

    @Suppress("DEPRECATION")
    private suspend fun swipe(windowId: Int, bounds: Rect, direction: String?) {
        val cx = bounds.exactCenterX()
        val cy = bounds.exactCenterY()
        val dx = bounds.width() * 0.24f
        val dy = bounds.height() * 0.24f
        // Gestures target a display. Reject an overlapping keyboard, system sheet or other overlay.
        val windows = service.windows
        try {
            val app = windows.firstOrNull { it.id == windowId && it.isActive && it.isFocused } ?: refuse("窗口已变化")
            val pathBounds = Rect((cx - dx).toInt(), (cy - dy).toInt(), (cx + dx).toInt() + 1, (cy + dy).toInt() + 1)
            if (windows.any { it.layer > app.layer && Rect.intersects(pathBounds, Rect().also(it::getBoundsInScreen)) }) refuse("请先在手机上关闭遮挡窗口")
        } finally {
            if (Build.VERSION.SDK_INT < 33) windows.forEach { it.recycle() }
        }
        val path = Path().apply {
            when (direction) {
                "up" -> { moveTo(cx, cy + dy); lineTo(cx, cy - dy) }
                "down" -> { moveTo(cx, cy - dy); lineTo(cx, cy + dy) }
                "left" -> { moveTo(cx + dx, cy); lineTo(cx - dx, cy) }
                "right" -> { moveTo(cx - dx, cy); lineTo(cx + dx, cy) }
                else -> refuse("滑动方向无效")
            }
        }
        val done = CompletableDeferred<Boolean>()
        val gesture = GestureDescription.Builder().addStroke(GestureDescription.StrokeDescription(path, 0, 350)).build()
        checkAccess()
        val started = service.dispatchGesture(gesture, object : AccessibilityService.GestureResultCallback() {
            override fun onCompleted(gestureDescription: GestureDescription) { done.complete(true) }
            override fun onCancelled(gestureDescription: GestureDescription) { done.complete(false) }
        }, null)
        if (!started || withTimeoutOrNull(2_000) { done.await() } != true) refuse("滑动未完成，请重新读取页面")
    }

    private class Screen(root: AccessibilityNodeInfo) {
        val pkg = root.packageName?.toString() ?: refuse("无法读取当前应用")
        val windowId = root.windowId
        val bounds = Rect().also { root.getBoundsInScreen(it) }
        val targets = mutableListOf<AccessibilityNodeInfo>()
        val items = mutableListOf<JsonObject>()
        val nodes get() = JsonArray(items)
        val longTextHashes = mutableListOf<String>()
        var truncated = false
        val digest by lazy { phoneDigest("$pkg|$windowId|$bounds|$nodes|$longTextHashes") }

        fun target(node: Int): AccessibilityNodeInfo = targets.getOrNull(node - 1)?.takeIf { it.isEnabled && it.isVisibleToUser }
            ?: refuse("目标控件不可用")

        fun verify(observed: Observation) {
            if (truncated || items.isEmpty()) refuse("当前页面无法完整核对，请在手机上处理")
            if (observed.digest != digest || SystemClock.elapsedRealtime() - observed.at > 90_000) refuse("页面已变化或已过期，请重新读取")
        }
    }

    /** Bound the walk and move potentially slow cross-process child lookups off the UI thread. */
    @Suppress("DEPRECATION")
    private suspend fun <T> withScreen(block: (Screen) -> T): T {
        checkAccess()
        val root = service.rootInActiveWindow ?: refuse("无法读取当前窗口，请在手机上打开已授权的应用")
        val visited = mutableListOf(root)
        try {
            val screen = Screen(root)
            withContext(Dispatchers.IO) {
                if (screen.bounds.isEmpty || !access.allowed(grant, screen.pkg)) refuse("当前窗口不在授权范围内")
                fun visit(node: AccessibilityNodeInfo, depth: Int) {
                    ensureActive()
                    if (node.packageName?.toString() != screen.pkg || node.windowId != screen.windowId) refuse("页面包含其他应用，请在手机上处理")
                    if (node.isPassword || (Build.VERSION.SDK_INT >= 34 && node.isAccessibilityDataSensitive)) refuse("敏感页面，请在手机上亲自处理")
                    val text = listOfNotNull(node.text, node.contentDescription, node.hintText).map { it.toString() }.distinct().joinToString(" · ")
                    if (sensitive.containsMatchIn(text) || sensitive.containsMatchIn(node.viewIdResourceName.orEmpty())) refuse("敏感页面，请在手机上亲自处理")
                    if (node.isVisibleToUser && (text.isNotBlank() || node.isClickable || node.isLongClickable || node.isEditable || node.isScrollable)) {
                        val rect = Rect().also { node.getBoundsInScreen(it) }
                        screen.targets.add(node)
                        if (text.length > 180) screen.longTextHashes.add("${screen.targets.size}:${phoneDigest(text)}")
                        screen.items.add(buildJsonObject {
                            put("node", screen.targets.size); put("text", text.take(180).replace(unsafeText, " ")); put("bounds", rect.flattenToString())
                            node.viewIdResourceName?.let { put("id", it.take(120).replace(unsafeText, " ")) }
                            if (node.isClickable) put("clickable", true)
                            if (node.isLongClickable) put("longClickable", true)
                            if (node.isEditable) put("editable", true)
                            if (node.isScrollable) put("scrollable", true)
                            if (!node.isEnabled) put("disabled", true)
                            if (node.isCheckable) put("checked", node.isChecked)
                        })
                    }
                    for (index in 0 until node.childCount) {
                        if (depth >= 30 || visited.size >= 400 || screen.items.size >= 150) {
                            screen.truncated = true
                            return
                        }
                        val child = node.getChild(index)
                        if (child == null) { screen.truncated = true; continue }
                        visited.add(child)
                        visit(child, depth + 1)
                    }
                }
                visit(root, 0)
            }
            checkAccess()
            val window = root.window ?: refuse("无法确认前台窗口")
            try {
                if (!window.isActive || !window.isFocused || window.type != AccessibilityWindowInfo.TYPE_APPLICATION ||
                    (Build.VERSION.SDK_INT >= 30 && window.displayId != Display.DEFAULT_DISPLAY)) refuse("请将已授权应用切换到前台")
            } finally {
                if (Build.VERSION.SDK_INT < 33) window.recycle()
            }
            if (screen.items.isEmpty()) refuse("当前应用未提供可读控件，请在手机上处理")
            kotlin.coroutines.coroutineContext.ensureActive()
            return block(screen)
        } finally {
            if (Build.VERSION.SDK_INT < 33) visited.forEach { it.recycle() }
        }
    }
}
