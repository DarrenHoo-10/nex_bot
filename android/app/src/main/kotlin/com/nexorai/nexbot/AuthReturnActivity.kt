package com.nexorai.nexbot

import android.app.Activity
import android.os.Bundle

/**
 * Target of `nexbot://auth/complete`, where Core's last browser-login page
 * sends the browser. The link carries no credential: it only makes the login
 * poll run now and brings NexBot back.
 *
 * A separate, invisible activity keeps [MainActivity]'s launch mode and its
 * login screen untouched. Browsers start the link in a new task, so this lands
 * on top of the existing NexBot task and finishing reveals the screen as it
 * was. When no NexBot task exists any more, it opens the app first.
 */
class AuthReturnActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        (application as NexBotApp).repository.wakeBrowserLogin()
        if (isTaskRoot) {
            packageManager.getLaunchIntentForPackage(packageName)?.let { launch ->
                runCatching { startActivity(launch) }
            }
        }
        finish()
    }
}
