package com.nexorai.nexbot.phone

import android.accessibilityservice.AccessibilityService
import android.content.Intent
import android.os.Build
import android.view.accessibility.AccessibilityEvent
import com.nexorai.nexbot.CrashLog
import com.nexorai.nexbot.NexBotApp
import com.nexorai.nexbot.core.CoreException
import com.nexorai.nexbot.core.PhoneLink
import com.nexorai.nexbot.sync.Repository
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.add
import kotlinx.serialization.json.put

/** System-bound service. Only pulls a snapshot in response to an authenticated call;
 * it never records accessibility events or depends on a foreground chat Activity. */
class PhoneService : AccessibilityService() {
    private val scope by lazy { CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate + CrashLog.handler(this, "phone-service")) }
    private val app get() = application as NexBotApp
    private val access get() = app.phoneAccess
    private var binding: Job? = null

    override fun onServiceConnected() {
        super.onServiceConnected()
        access.bound = true
        if (access.selection.value != null) app.repository.start(background = true)
        binding?.cancel()
        binding = scope.launch {
            combine(app.repository.state, access.selection) { state, _ ->
                if (state.phase != Repository.Phase.Ready) null else access.current()?.let { it to state.connection?.expiresAt }
            }.distinctUntilChanged().collectLatest { authorization ->
                if (authorization == null) return@collectLatest
                val (grant, expiry) = authorization
                val login = app.repository.state.value.connection ?: return@collectLatest
                try {
                    withTimeoutOrNull((expiry ?: 0) - System.currentTimeMillis()) {
                        if (!login.origin.startsWith("https://") && java.net.URI(login.origin).host !in setOf("127.0.0.1", "localhost", "[::1]")) {
                            access.status = "手机控制需要 HTTPS"
                            return@withTimeoutOrNull
                        }
                        val identity = buildJsonObject {
                            put("hostname", Build.MODEL); put("os", "Android"); put("release", Build.VERSION.RELEASE)
                            put("supported", buildJsonArray { add("device.info"); add("device.phone") })
                        }
                        val screen = PhoneScreen(this@PhoneService, access, grant)
                        val link = PhoneLink(login.origin, grant.version, identity, screen::execute, access::review)
                        var retry = 1_000L
                        while (isActive && access.current() == grant) {
                            if (!access.notificationsEnabled()) {
                                access.hide()
                                delay(2_000)
                                continue
                            }
                            try {
                                access.show("连接中")
                                val ticket = app.repository.phoneTicket(login.sessionId)
                                if (access.current() != grant) break
                                coroutineScope {
                                    val session = this
                                    val watch = launch {
                                        while (isActive) {
                                            delay(5_000)
                                            if (!access.notificationsEnabled()) session.cancel()
                                        }
                                    }
                                    try {
                                        screen.invalidate()
                                        link.connect(ticket) {
                                            retry = 1_000L
                                            access.show("已连接 · ${grant.packages.size} 个应用")
                                        }
                                    } finally {
                                        watch.cancel()
                                    }
                                }
                            } catch (_: CancellationException) {
                                // Socket cancellation is recoverable. Grant or login cancellation is terminal.
                                ensureActive()
                            } catch (failure: CoreException) {
                                if (failure.status == 401 || failure.status == 403) {
                                    access.revoke()
                                    break
                                }
                                if (failure.status == 404) {
                                    access.show("请更新 Core")
                                    delay(60_000)
                                    continue
                                }
                            } catch (_: Exception) {
                                // Retry a lost connection, never an operation.
                            }
                            access.show("离线，正在重连")
                            delay(retry)
                            retry = (retry * 2).coerceAtMost(30_000)
                        }
                    }
                } finally {
                    access.hide()
                }
            }
        }
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) = Unit
    override fun onInterrupt() = Unit

    override fun onUnbind(intent: Intent?): Boolean {
        binding?.cancel()
        access.bound = false
        access.hide()
        return super.onUnbind(intent)
    }

    override fun onDestroy() {
        scope.cancel()
        access.bound = false
        access.hide()
        super.onDestroy()
    }
}
