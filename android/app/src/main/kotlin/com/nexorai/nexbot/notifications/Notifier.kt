package com.nexorai.nexbot.notifications

import com.nexorai.nexbot.ui.CompanionLook

/** Local notifications a connected phone can announce while the process is alive. */
interface Notifier {
    fun approval(botId: String, botName: String)

    fun reply(botId: String, botName: String)

    fun approval(
        botId: String,
        botName: String,
        accountDigest: String?,
        eventId: String? = null,
        preview: String? = null,
        look: CompanionLook? = CompanionLook.Blue,
    ) = approval(botId, botName)

    fun reply(
        botId: String,
        botName: String,
        accountDigest: String?,
        eventId: String? = null,
        preview: String? = null,
        urgent: Boolean = false,
        look: CompanionLook? = CompanionLook.Blue,
        report: Boolean = false,
    ) = reply(botId, botName)

    fun cliSession(
        sessionKey: String,
        title: String,
        body: String,
        accountDigest: String?,
        eventId: String? = null,
        passive: Boolean = false,
    ) = Unit

    fun cancelBot(botId: String) = Unit

    fun cancelCliSession(sessionKey: String) = Unit

    fun cancelAllMessageNotifications() = Unit

    fun isSystemEnabled(): Boolean = true

    object None : Notifier {
        override fun approval(botId: String, botName: String) = Unit

        override fun reply(botId: String, botName: String) = Unit
    }
}
