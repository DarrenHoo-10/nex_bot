package com.nexorai.nexbot.notifications

import org.junit.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotEquals
import kotlin.test.assertNotNull
import kotlin.test.assertTrue

class CliNotificationTrackerTest {
    private fun session(
        key: String = "dev1:claude:s1",
        title: String = "主会话",
        state: String = "running",
        online: Boolean = true,
        hidden: Boolean = false,
        archived: Boolean = false,
        forkOf: String? = null,
        sideOf: String? = null,
        mobileNotify: Boolean? = true,
        lastActivityAt: Long = 1_000L,
    ) = CliSessionSnapshot(
        key = key,
        title = title,
        state = state,
        online = online,
        hidden = hidden,
        archived = archived,
        forkOf = forkOf,
        sideOf = sideOf,
        mobileNotify = mobileNotify,
        lastActivityAt = lastActivityAt,
    )

    @Test
    fun `only explicit mobileNotify true non-child visible sessions are eligible`() {
        assertTrue(CliNotificationTracker.isMobileNotifyEligible(session(mobileNotify = true)))
        assertFalse(CliNotificationTracker.isMobileNotifyEligible(session(mobileNotify = false)))
        assertFalse(CliNotificationTracker.isMobileNotifyEligible(session(mobileNotify = null)))
        assertFalse(CliNotificationTracker.isMobileNotifyEligible(session(forkOf = "parent")))
        assertFalse(CliNotificationTracker.isMobileNotifyEligible(session(sideOf = "parent")))
        assertFalse(CliNotificationTracker.isMobileNotifyEligible(session(hidden = true)))
        assertFalse(CliNotificationTracker.isMobileNotifyEligible(session(archived = true)))
        assertFalse(CliNotificationTracker.isMobileNotifyEligible(null))
    }

    @Test
    fun `initial seed before pong never emits notifications`() {
        val tracker = CliNotificationTracker(clock = { 10_000L })
        assertTrue(tracker.onList(listOf(session(state = "waiting"))).isEmpty())
        assertTrue(tracker.onAttention(listOf(CliAttentionSnapshot("dev1:claude:s1", "done", 9_000L))).isEmpty())
        assertTrue(tracker.onRequests("dev1:claude:s1", listOf(CliRequestSnapshot("req-old", "dev1:claude:s1", "permission", expiresAt = 60_000L))).isEmpty())
        tracker.onSeedComplete()
        // Same attention phase/since and same request after seed still do not emit.
        assertTrue(tracker.onAttention(listOf(CliAttentionSnapshot("dev1:claude:s1", "done", 9_000L))).isEmpty())
        assertTrue(tracker.onRequests("dev1:claude:s1", listOf(CliRequestSnapshot("req-old", "dev1:claude:s1", "permission", expiresAt = 60_000L))).isEmpty())
    }

    @Test
    fun `announces approval question error and unread done for main session while silencing workers`() {
        val tracker = CliNotificationTracker(clock = { 10_000L })
        val main = session(key = "dev1:claude:main", title = "主任务", mobileNotify = true)
        val worker = session(key = "dev1:codex:worker", title = "协作工人", mobileNotify = false)
        tracker.onList(listOf(main, worker))
        tracker.onSeedComplete()

        // Worker request & attention are completely silent.
        assertTrue(tracker.onRequests(worker.key, listOf(CliRequestSnapshot("r-w", worker.key, "permission", expiresAt = 60_000L))).isEmpty())
        assertTrue(tracker.onAttention(listOf(CliAttentionSnapshot(worker.key, "error", 11_000L))).isEmpty())

        // Main session permission request.
        val perm = tracker.onRequests(main.key, listOf(CliRequestSnapshot("r-1", main.key, "permission", expiresAt = 60_000L)))
        assertEquals(1, perm.size)
        assertEquals("有一项操作待你批准", perm[0].body)
        assertEquals("card:r-1", perm[0].eventId)

        // Question request.
        val ask = tracker.onRequests(main.key, listOf(CliRequestSnapshot("r-2", main.key, "question", expiresAt = 60_000L)))
        assertEquals(1, ask.size)
        assertEquals("有个问题等你确认", ask[0].body)

        // Error and unread done via attention.
        val err = tracker.onAttention(listOf(CliAttentionSnapshot(main.key, "error", 12_000L)))
        assertEquals(1, err.size)
        assertEquals("运行出错", err[0].body)

        val done = tracker.onAttention(listOf(CliAttentionSnapshot(main.key, "done", 13_000L)))
        assertEquals(1, done.size)
        assertEquals("查看最新回复", done[0].body)

        // Dispatched attention is ignored.
        assertTrue(tracker.onAttention(listOf(CliAttentionSnapshot(main.key, "done", 14_000L, hasDispatch = true))).isEmpty())
    }

    @Test
    fun `completion previews are silent and secret cards never expose content`() {
        val tracker = CliNotificationTracker()
        val main = session()
        tracker.onList(listOf(main))
        tracker.onSeedComplete()
        val done = CliAttentionSnapshot(main.key, "done", 1L, mobilePreview = "已修复重复提醒")
        val event = tracker.onAttention(listOf(done)).single()
        assertTrue(event.passive)
        assertEquals("已修复重复提醒", event.body)
        assertTrue(tracker.onAttention(listOf(done.copy(mobilePreview = "补充说明"))).isEmpty())
        val secret = CliRequestSnapshot("r", main.key, "secret-fill", mobilePreview = "hidden")
        assertEquals("请填写密钥", tracker.onRequests(main.key, listOf(secret)).single().body)
        val errPreview = CliAttentionSnapshot(main.key, "error", 2L, mobilePreview = "云盘空间不足，备份未完成。")
        assertEquals("云盘空间不足，备份未完成。", tracker.onAttention(listOf(errPreview)).single().body)
        val errCryptic = CliAttentionSnapshot(main.key, "error", 3L, mobilePreview = "HTTP 502")
        assertEquals("出错：HTTP 502", tracker.onAttention(listOf(errCryptic)).single().body)
    }

    @Test
    fun `distinct waits notify once each and list changes alone never notify`() {
        val tracker = CliNotificationTracker()
        val main = session()
        tracker.onList(listOf(main))
        tracker.onSeedComplete()
        assertTrue(tracker.onListDelta(listOf(main.copy(state = "waiting")), emptyList()).isEmpty())
        val first = CliAttentionSnapshot(main.key, "needs_you", 10L)
        val event = tracker.onAttention(listOf(first)).single()
        assertTrue(tracker.onAttention(listOf(first)).isEmpty())
        tracker.onAttention(emptyList())
        val next = tracker.onAttention(listOf(first.copy(since = 20L))).single()
        assertNotEquals(event.eventId, next.eventId)
    }

    @Test
    fun `sanitizes titles, isolates accounts, and avoids leaking sensitive body text`() {
        assertEquals("主 会话", sanitizeNotificationLine("  主\n\t会话\u0007 ", "Agent 会话", 60))
        assertEquals("Agent 会话", sanitizeNotificationLine("   \n ", "Agent 会话", 60))

        val a = notificationAccountDigest("https://core.example", "c1", "s1")
        val b = notificationAccountDigest("https://core.example", "c1", "s2")
        assertNotNull(a)
        assertNotNull(b)
        assertNotEquals(a, b)
        assertNotEquals(NotificationNotifier.botTag("b1"), NotificationNotifier.botTag("b2"))
        assertNotEquals(NotificationNotifier.cliTag("dev:claude:s1"), NotificationNotifier.cliTag("dev:claude:s2"))
    }
}
