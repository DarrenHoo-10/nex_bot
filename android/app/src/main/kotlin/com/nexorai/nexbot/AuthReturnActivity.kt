package com.nexorai.nexbot

import android.app.Activity
import android.content.Intent
import android.os.Bundle

/**
 * Target of `nexbot://auth/complete`, where Core's last browser-login page
 * sends the browser. The link carries no credential: it only makes the login
 * poll run now and brings NexBot back.
 *
 * A separate, invisible activity keeps [MainActivity]'s launch mode and its
 * login screen untouched. Explicitly surfacing [MainActivity] ensures that
 * even when the browser launched this link in its own task, finishing never
 * drops the user back into the browser.
 */
class AuthReturnActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        (application as NexBotApp).repository.wakeBrowserLogin()
        val intent = Intent(this, MainActivity::class.java).addFlags(
            Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP,
        )
        runCatching { startActivity(intent) }
        finish()
    }
}
