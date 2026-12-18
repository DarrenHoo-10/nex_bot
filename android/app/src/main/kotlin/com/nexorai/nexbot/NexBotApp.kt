package com.nexorai.nexbot

import android.app.Application
import android.content.Intent
import android.net.Uri
import android.os.Build
import com.nexorai.nexbot.data.KeystoreSecretBox
import com.nexorai.nexbot.data.PrefsConnectionStore
import com.nexorai.nexbot.notifications.NotificationNotifier
import com.nexorai.nexbot.sync.Repository
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob

class NexBotApp : Application() {
    internal val phoneAccess by lazy { com.nexorai.nexbot.phone.PhoneAccess(this, repository) }
    lateinit var repository: Repository
        private set

    override fun onCreate() {
        super.onCreate()
        CrashLog.install(this)
        NotificationNotifier.createChannel(this)
        repository = Repository(
            store = PrefsConnectionStore(this, KeystoreSecretBox()),
            notifier = NotificationNotifier(this),
            onSessionEnd = { phoneAccess.revoke() },
            scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate + CrashLog.handler(this, "repository")),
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
    }
}
