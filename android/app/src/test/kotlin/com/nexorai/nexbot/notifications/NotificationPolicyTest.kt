package com.nexorai.nexbot.notifications

import android.app.NotificationManager
import kotlin.test.Test
import kotlin.test.assertEquals

class NotificationPolicyTest {
    @Test
    fun `only a blocked legacy channel overrides both defaults`() {
        for (channel in listOf(ACTION_CHANNEL, QUIET_CHANNEL)) {
            assertEquals(NotificationManager.IMPORTANCE_NONE, initialImportance(channel, NotificationManager.IMPORTANCE_NONE))
        }
        for (legacy in listOf(null, NotificationManager.IMPORTANCE_DEFAULT)) {
            assertEquals(NotificationManager.IMPORTANCE_HIGH, initialImportance(ACTION_CHANNEL, legacy))
            assertEquals(NotificationManager.IMPORTANCE_LOW, initialImportance(QUIET_CHANNEL, legacy))
        }
    }

    @Test
    fun `questions and errors alert while reports and ordinary replies stay quiet`() {
        assertEquals(ACTION_CHANNEL, NoticeStatus.Waiting.channel)
        assertEquals(ACTION_CHANNEL, NoticeStatus.Error.channel)
        assertEquals(QUIET_CHANNEL, NoticeStatus.Done.channel)
        assertEquals(QUIET_CHANNEL, NoticeStatus.Reply.channel)
        assertEquals(NoticeStatus.Error, replyStatus(true, true, "任务暂时受阻"))
        assertEquals(NoticeStatus.Waiting, replyStatus(true, true, "使用哪个文件？"))
        assertEquals(NoticeStatus.Waiting, replyStatus(true, true, "超时后重试吗？"))
        assertEquals(NoticeStatus.Done, replyStatus(false, true, "已完成"))
        assertEquals(NoticeStatus.Reply, replyStatus(false, false, "已解决超时问题"))
        val key = "device:error:session"
        assertEquals(NoticeStatus.Error, cliStatus(key, "att:$key:error:1", false))
        assertEquals(NoticeStatus.Waiting, cliStatus(key, "att:$key:asked:2", false))
        assertEquals(NoticeStatus.Waiting, cliStatus(key, "card:error:1", false))
        assertEquals(NoticeStatus.Done, cliStatus(key, "att:$key:done:3", true))
    }

    @Test
    fun `action copy preserves the safe preview and replaces generic prompts`() {
        assertEquals("需要执行终端命令，允许吗？", notificationBody(" 需要执行终端命令，允许吗？\n", NoticeStatus.Waiting))
        assertEquals("请确认是否允许这项操作", notificationBody("有一项操作待你批准", NoticeStatus.Waiting))
        assertEquals("查看最新回复", notificationBody("发来新消息", NoticeStatus.Reply))
        assertEquals("查看任务结果", notificationBody(null, NoticeStatus.Done))
    }

    @Test
    fun `notification accents follow night mode for both subjects`() {
        assertEquals(0xFF285AC7.toInt(), notificationColor(agent = false, night = false))
        assertEquals(0xFF9AB9FF.toInt(), notificationColor(agent = false, night = true))
        assertEquals(0xFF087653.toInt(), notificationColor(agent = true, night = false))
        assertEquals(0xFF68DDB4.toInt(), notificationColor(agent = true, night = true))
    }
}
