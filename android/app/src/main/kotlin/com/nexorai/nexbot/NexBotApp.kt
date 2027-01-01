package com.nexorai.nexbot

import android.app.Application
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.webkit.CookieManager
import android.webkit.WebStorage
import com.nexorai.nexbot.data.KeystoreSecretBox
import com.nexorai.nexbot.data.PrefsConnectionStore
import com.nexorai.nexbot.notifications.CliNotificationMonitor
import com.nexorai.nexbot.notifications.NotificationNotifier
import com.nexorai.nexbot.sync.Repository
import java.io.File
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.coroutines.resume
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

class NexBotApp : Application() {
    internal val phoneAccess by lazy { com.nexorai.nexbot.phone.PhoneAccess(this, repository) }
    private lateinit var cliNotificationMonitor: CliNotificationMonitor
    internal lateinit var notifier: NotificationNotifier
        private set
    lateinit var repository: Repository
        private set

    override fun onCreate() {
        super.onCreate()
        CrashLog.install(this)
        NotificationNotifier.createChannel(this)
        val appScope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate + CrashLog.handler(this, "repository"))
        notifier = NotificationNotifier(this)
        repository = Repository(
            store = PrefsConnectionStore(this, KeystoreSecretBox()),
            notifier = notifier,
            onSessionEnd = { phoneAccess.revoke() },
            onClearWorkspaceData = { namespaces, webOrigins ->
                val dirsCleared = withContext(Dispatchers.IO) {
                    var ok = true
                    for (namespace in namespaces) {
                        val hostDir = File(cacheDir, "cli-images/$namespace.nexbot.invalid")
                        val plainDir = File(cacheDir, "cli-images/$namespace")
                        if (hostDir.exists() && !runCatching { hostDir.deleteRecursively() }.getOrDefault(false)) ok = false
                        if (plainDir.exists() && !runCatching { plainDir.deleteRecursively() }.getOrDefault(false)) ok = false
                    }
                    ok
                }
                val (webStorageCleared, cookiesCleared) = withContext(Dispatchers.Main.immediate) {
                    val storageOk = runCatching {
                        val storage = WebStorage.getInstance()
                        var originsOk = true
                        for (webOrigin in webOrigins) {
                            if (runCatching { storage.deleteOrigin(webOrigin) }.isFailure) {
                                originsOk = false
                            }
                        }
                        // All WebView pages run under synthetic *.nexbot.invalid origins; deleteAllData()
                        // purges localStorage and IndexedDB, while webStorageEpoch guarantees a fresh origin next login.
                        val allDataOk = if (webOrigins.isNotEmpty() && webOrigins.all { Uri.parse(it).host?.endsWith(".nexbot.invalid") == true }) {
                            runCatching { storage.deleteAllData() }.isSuccess
                        } else {
                            true
                        }
                        originsOk && allDataOk
                    }.getOrDefault(false)
                    val cookiesOk = if (::repository.isInitialized && repository.state.value.phase == Repository.Phase.Ready) {
                        false
                    } else {
                        val timedOut = AtomicBoolean(false)
                        val finished = withTimeoutOrNull(10_000L) {
                            suspendCancellableCoroutine<Boolean> { continuation ->
                                try {
                                    val cookies = CookieManager.getInstance()
                                    cookies.removeAllCookies {
                                        val flushed = if (!timedOut.get() && (!::repository.isInitialized || repository.state.value.phase != Repository.Phase.Ready)) {
                                            runCatching { cookies.flush() }.isSuccess
                                        } else {
                                            false
                                        }
                                        if (continuation.isActive) continuation.resume(flushed)
                                    }
                                } catch (_: Throwable) {
                                    if (continuation.isActive) continuation.resume(false)
                                }
                            }
                        }
                        if (finished == null) {
                            timedOut.set(true)
                            false
                        } else {
                            finished
                        }
                    }
                    storageOk to cookiesOk
                }
                dirsCleared && webStorageCleared && cookiesCleared
            },
            scope = appScope,
            deviceName = {
                val model = Build.MODEL?.takeIf { it.isNotBlank() } ?: "Android"
                "$model · Android"
            },
            // Google and Apple sign-in run in the system browser, never in a WebView.
            openBrowser = { url ->
                runCatching {
                    startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(url)).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
                }.isSuccess
            },
        )
        cliNotificationMonitor = CliNotificationMonitor(
            repository = repository,
            notifier = notifier,
            scope = appScope,
        ).also { it.start() }
    }
}
