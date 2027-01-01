package com.nexorai.nexbot.notifications

import android.app.NotificationManager
import android.os.Build
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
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
        assertEquals(ACTION_CHANNEL, NoticeStatus.Approval.channel)
        assertEquals(ACTION_CHANNEL, NoticeStatus.Question.channel)
        assertEquals(ACTION_CHANNEL, NoticeStatus.Secret.channel)
        assertEquals(ACTION_CHANNEL, NoticeStatus.Decide.channel)
        assertEquals(ACTION_CHANNEL, NoticeStatus.Waiting.channel)
        assertEquals(ACTION_CHANNEL, NoticeStatus.Error.channel)
        assertEquals(QUIET_CHANNEL, NoticeStatus.Done.channel)
        assertEquals(QUIET_CHANNEL, NoticeStatus.Reply.channel)
        assertEquals("等你批准", NoticeStatus.Approval.label)
        assertEquals("等你回答", NoticeStatus.Question.label)
        assertEquals("等你填密钥", NoticeStatus.Secret.label)
        assertEquals("等你定", NoticeStatus.Decide.label)
        assertEquals("出错了", NoticeStatus.Error.label)
        assertEquals("有结果了", NoticeStatus.Done.label)
        assertNull(NoticeStatus.Reply.label)
        assertEquals(NoticeStatus.Error, replyStatus(true, true, "任务暂时受阻"))
        assertEquals(NoticeStatus.Question, replyStatus(true, true, "使用哪个文件？"))
        assertEquals(NoticeStatus.Question, replyStatus(true, true, "超时后重试吗？"))
        assertEquals(NoticeStatus.Done, replyStatus(false, true, "已完成"))
        assertEquals(NoticeStatus.Reply, replyStatus(false, false, "已解决超时问题"))
        val key = "device:error:session"
        assertEquals(NoticeStatus.Error, cliStatus(key, "att:$key:error:1", false))
        assertEquals(NoticeStatus.Question, cliStatus(key, "att:$key:asked:2", false))
        assertEquals(NoticeStatus.Waiting, cliStatus(key, "card:error:1", false))
        assertEquals(NoticeStatus.Done, cliStatus(key, "att:$key:done:3", true))
    }

    @Test
    fun `quick approve gate requires explicit quick true and Android 12+ for approve button`() {
        val quickPerm = NotificationRequestMeta(id = "r1", kind = "permission", quick = true)
        assertTrue(quickPerm.canQuickApprove("needs_you"))
        assertTrue(quickPerm.canShowApproveButton(Build.VERSION_CODES.S, "needs_you"))
        assertFalse(quickPerm.canShowApproveButton(Build.VERSION_CODES.R, "needs_you"))

        assertFalse(NotificationRequestMeta(id = "r1", kind = "permission", quick = null).canQuickApprove("needs_you"))
        assertFalse(NotificationRequestMeta(id = "r1", kind = "permission", quick = false).canQuickApprove("needs_you"))
        assertFalse(NotificationRequestMeta(id = "r1", kind = "question", quick = true).canQuickApprove("needs_you"))
        assertFalse(NotificationRequestMeta(id = "r1", kind = "secret", quick = true).canQuickApprove("needs_you"))
        assertFalse(quickPerm.canQuickApprove("done"))

        assertTrue(canShowReplyButton(NoticeStatus.Done, null))
        assertTrue(canShowReplyButton(NoticeStatus.Question, null))
        assertTrue(canShowReplyButton(NoticeStatus.Reply, null))
        assertFalse(canShowReplyButton(NoticeStatus.Approval, quickPerm))
        assertFalse(canShowReplyButton(NoticeStatus.Error, null))

        // Execution-side safety gate enforces quick=true, kind=permission, stage=needs_you (and API 31+ for allow).
        assertTrue(canExecuteDecisionAction(NotificationActionReceiver.ACTION_ALLOW, quickPerm, "needs_you", Build.VERSION_CODES.S))
        assertTrue(canExecuteDecisionAction(NotificationActionReceiver.ACTION_DENY, quickPerm, "needs_you", Build.VERSION_CODES.R))
        assertFalse(canExecuteDecisionAction(NotificationActionReceiver.ACTION_ALLOW, quickPerm, "needs_you", Build.VERSION_CODES.R))
        assertFalse(canExecuteDecisionAction(NotificationActionReceiver.ACTION_ALLOW, quickPerm, null, Build.VERSION_CODES.S))
        assertFalse(canExecuteDecisionAction(NotificationActionReceiver.ACTION_ALLOW, quickPerm, "done", Build.VERSION_CODES.S))
        assertFalse(canExecuteDecisionAction(NotificationActionReceiver.ACTION_DENY, quickPerm, "done", Build.VERSION_CODES.S))
        assertFalse(canExecuteDecisionAction(NotificationActionReceiver.ACTION_ALLOW, NotificationRequestMeta("r1", "permission", quick = false), "needs_you", Build.VERSION_CODES.S))
        assertFalse(canExecuteDecisionAction(NotificationActionReceiver.ACTION_DENY, NotificationRequestMeta("r1", "permission", quick = null), "needs_you", Build.VERSION_CODES.S))
        assertFalse(canExecuteDecisionAction(NotificationActionReceiver.ACTION_ALLOW, NotificationRequestMeta("r1", "question", quick = true), "needs_you", Build.VERSION_CODES.S))
        assertFalse(canExecuteDecisionAction(NotificationActionReceiver.ACTION_ALLOW, null, "needs_you", Build.VERSION_CODES.S))
    }

    @Test
    fun `notification rules quiet hours and failure classification behave truthfully`() {
        val rules = NotificationRules(
            attention = true,
            completion = NotificationRules.Completion.Long,
            replies = false,
            quiet = true,
            quietStart = 22 * 60,
            quietEnd = 8 * 60,
        )
        assertTrue(rules.isQuiet(23 * 60))
        assertTrue(rules.isQuiet(3 * 60))
        assertFalse(rules.isQuiet(12 * 60))
        assertEquals(rules, NotificationRules.fromJson(rules.toJson()))

        val stale = classifyActionFailure(404, "not_found", "不存在", isReply = false)
        assertTrue(stale.isStale)
        assertEquals("该请求已处理或已过期", stale.body)
        val replyErr = classifyActionFailure(503, null, "离线", isReply = true)
        assertFalse(replyErr.isStale)
        assertEquals("回复未发出", replyErr.body)
        assertEquals(
            "回复未发出\n请先合并测试分支",
            formatReplyFailureExpandedText(replyErr.body, "  请先合并测试分支  "),
        )
        assertEquals("回复未发出", formatReplyFailureExpandedText(replyErr.body, "   "))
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
