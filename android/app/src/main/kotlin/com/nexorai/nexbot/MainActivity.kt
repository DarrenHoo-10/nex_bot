package com.nexorai.nexbot

import android.Manifest
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.content.ContextCompat
import androidx.lifecycle.lifecycleScope
import com.nexorai.nexbot.notifications.NotificationNotifier
import com.nexorai.nexbot.sync.Repository
import com.nexorai.nexbot.ui.CLI_SESSION_KEY_PATTERN
import com.nexorai.nexbot.ui.NexBotRoot
import kotlinx.coroutines.launch

class MainActivity : ComponentActivity() {
    private val repository get() = (application as NexBotApp).repository

    private val requestNotifications =
        registerForActivityResult(ActivityResultContracts.RequestPermission()) { }

    /**
     * Restore the live stream on screen wake so a phone can catch up right away.
     */
    private val screenOn = object : BroadcastReceiver() {
        override fun onReceive(context: Context?, intent: Intent?) {
            when (intent?.action) {
                Intent.ACTION_SCREEN_ON, Intent.ACTION_USER_PRESENT -> repository.setForeground(true)
            }
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContent { NexBotRoot(repository) }
        lifecycleScope.launch { repository.start() }
        askForNotifications()
        handleIntent(intent)
    }

    override fun onStart() {
        super.onStart()
        registerReceiver(
            screenOn,
            IntentFilter().apply {
                addAction(Intent.ACTION_SCREEN_ON)
                addAction(Intent.ACTION_USER_PRESENT)
            },
        )
        repository.setForeground(true)
    }

    override fun onStop() {
        unregisterReceiver(screenOn)
        super.onStop()
        repository.setForeground(false)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        handleIntent(intent)
    }

    private fun handleIntent(intent: Intent?) {
        if (intent == null) return
        val kind = intent.getStringExtra(NotificationNotifier.EXTRA_TARGET_KIND)
        val botId = intent.getStringExtra(NotificationNotifier.EXTRA_BOT)
        val cliKey = intent.getStringExtra(NotificationNotifier.EXTRA_CLI_SESSION)
        val accountDigest = intent.getStringExtra(NotificationNotifier.EXTRA_ACCOUNT_DIGEST)
        intent.removeExtra(NotificationNotifier.EXTRA_TARGET_KIND)
        intent.removeExtra(NotificationNotifier.EXTRA_BOT)
        intent.removeExtra(NotificationNotifier.EXTRA_CLI_SESSION)
        intent.removeExtra(NotificationNotifier.EXTRA_ACCOUNT_DIGEST)
        if (kind != null && accountDigest.isNullOrBlank()) return
        val target = when {
            kind == NotificationNotifier.TARGET_CLI && cliKey != null && CLI_SESSION_KEY_PATTERN.matches(cliKey) ->
                Repository.NotificationTarget.CliSession(cliKey)
            (kind == null || kind == NotificationNotifier.TARGET_BOT) && !botId.isNullOrBlank() ->
                Repository.NotificationTarget.Bot(botId)
            else -> return
        }
        repository.openNotificationTarget(target, expectedAccountDigest = accountDigest)
    }

    private fun askForNotifications() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return
        val granted = ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS) ==
            PackageManager.PERMISSION_GRANTED
        if (!granted) requestNotifications.launch(Manifest.permission.POST_NOTIFICATIONS)
    }
}
