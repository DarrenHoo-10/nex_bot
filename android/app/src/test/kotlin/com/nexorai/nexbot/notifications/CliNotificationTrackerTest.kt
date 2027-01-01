package com.nexorai.nexbot.notifications

import android.Manifest
import android.app.Application
import android.app.Notification
import android.app.NotificationManager
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotEquals
import kotlin.test.assertNotNull
import kotlin.test.assertTrue

class CliNotificationTrackerTest {
    private fun session(
        key: String = "dev1:claude:s1",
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
    fun `worker cards notify once on the idle lead even when the worker frame arrived first`() {
        val tracker = CliNotificationTracker()
        val lead = session(state = "idle")
        val worker = session(key = "w", state = "waiting", mobileNotify = false)
        tracker.onList(listOf(lead, worker))
        val old = WorkerCard("seed", "旧卡片")
        val first = WorkerCard("1", "工人 api：需要你确认一下")
        val second = WorkerCard("2", "工人 api：请填写密钥")
        fun update(vararg cards: WorkerCard) = tracker.onAttention(listOf(
            CliAttentionSnapshot(lead.key, "needs_you", 3L, mobileTitle = "主会话", workerCards = cards.toList()),
        ))
        assertTrue(update(old).isEmpty())
        tracker.onSeedComplete()
        assertTrue(tracker.onRequests("w", listOf(CliRequestSnapshot("1", "w", "permission"))).isEmpty())
        val alert = update(old, first).single()
        assertEquals(lead.key, alert.sessionKey)
        assertEquals("主会话", alert.title)
        assertEquals(first.preview, alert.body)
        assertEquals("card:2", update(first, second).single().eventId)
        assertTrue(update(old, first).isEmpty())
    }

    @Test
    fun `a resumed worker or a restored snapshot cannot replay a lead result`() {
        val tracker = CliNotificationTracker()
        val lead = session(state = "idle")
        tracker.onList(listOf(lead))
        tracker.onSeedComplete()
        val done = CliAttentionSnapshot(lead.key, "done", 7L)
        assertTrue(tracker.onAttention(listOf(done.copy(since = 1L, mobileSilent = true))).isEmpty())
        assertEquals(1, tracker.onAttention(listOf(done)).size)
        tracker.onAttention(listOf(done.copy(phase = "working")))
        assertTrue(tracker.onAttention(listOf(done)).isEmpty())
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
    fun `only new cards wait for classification and repeated snapshots keep the latest open card`() {
        val tracker = CliNotificationTracker()
        val main = session(state = "waiting")
        val old = CliRequestSnapshot("seed", main.key, "permission")
        val card = CliRequestSnapshot("new", main.key, "question", mobilePreview = "确认日期？", mobileTitle = "日程")
        assertTrue(tracker.onRequests(main.key, listOf(old)).isEmpty())
        tracker.onSeedComplete()
        val cards = listOf(old, card, card.copy(id = "resolved"))
        repeat(2) { assertTrue(tracker.onRequests(main.key, cards).isEmpty()) }
        tracker.onRequestResolved(main.key, "resolved")
        val event = tracker.onListDelta(listOf(main), emptyList()).single()
        assertEquals(
            CliNotificationEvent(
                main.key,
                "日程",
                "确认日期？",
                "card:new",
                stage = "needs_you",
                request = NotificationRequestMeta(id = "new", kind = "question", quick = null, command = null),
            ),
            event,
        )
        assertTrue(tracker.onRequests(main.key, listOf(old, card)).isEmpty())
        assertTrue(tracker.onListDelta(listOf(main), emptyList()).isEmpty())
        assertTrue(tracker.onAttention(listOf(CliAttentionSnapshot(main.key, "needs_you", 1L))).isEmpty())
        tracker.onRequestResolved(main.key, "new")
        assertTrue(tracker.drainWithdrawnSessions().isEmpty()) // `old` still pending
        tracker.onRequestResolved(main.key, "seed")
        assertEquals(listOf(main.key), tracker.drainWithdrawnSessions())
    }

    @Test
    fun `seeded removed resolved expired and withdrawn cards never replay on a later session list`() {
        var now = 10L
        val tracker = CliNotificationTracker { now }
        val rows = listOf("seed", "removed", "resolved", "expired", "withdrawn").map { session(key = it, state = "waiting") }
        for (row in rows) {
            val expiresAt = if (row.key == "expired") 20L else 0L
            val card = CliRequestSnapshot(row.key, row.key, "permission", expiresAt = expiresAt)
            assertTrue(tracker.onRequests(row.key, listOf(card)).isEmpty())
            if (row.key == "seed") tracker.onSeedComplete()
        }
        tracker.onListDelta(emptyList(), listOf("removed"))
        tracker.onRequestResolved("resolved", "resolved")
        tracker.onRequests("withdrawn", emptyList())
        now = 20L
        assertTrue(tracker.onList(rows).isEmpty())
        // The seed is still open. An expired card must not suppress a new, unrelated wait.
        val waits = rows.map { CliAttentionSnapshot(it.key, "needs_you", 21L) }
        assertEquals(rows.drop(1).map { it.key }, tracker.onAttention(waits).map { it.sessionKey })
    }

    @Test
    fun `muted offline and dispatched cards are consumed even if the session becomes eligible later`() {
        val tracker = CliNotificationTracker()
        tracker.onSeedComplete()
        val rows = listOf(session(key = "worker", mobileNotify = false), session(key = "offline", online = false), session(key = "dispatch"))
        val cards = rows.map { CliRequestSnapshot(it.key, it.key, "permission") }
        for (card in cards) assertTrue(tracker.onRequests(card.key, listOf(card)).isEmpty())
        tracker.onAttention(listOf(CliAttentionSnapshot("dispatch", "needs_you", 1L, hasDispatch = true)))
        tracker.onAttention(emptyList())
        assertTrue(tracker.onListDelta(rows, emptyList()).isEmpty())
        val eligible = rows.map { it.copy(online = true, mobileNotify = true) }
        assertTrue(tracker.onListDelta(eligible, emptyList()).isEmpty())
        for (card in cards) assertTrue(tracker.onRequests(card.key, listOf(card)).isEmpty())
    }

    @Test
    fun `announces approval question error and unread done for main session while silencing workers`() {
        val tracker = CliNotificationTracker(clock = { 10_000L })
        val main = session(key = "dev1:claude:main", mobileNotify = true)
        val worker = session(key = "dev1:codex:worker", mobileNotify = false)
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

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34], application = Application::class)
class AndroidNotificationTest {
    @Test
    fun `ordinary replies are silent without consuming the urgent reply cooldown`() {
        val app = RuntimeEnvironment.getApplication()
        shadowOf(app).grantPermissions(Manifest.permission.POST_NOTIFICATIONS)
        NotificationNotifier.createChannel(app)
        val notifier = NotificationNotifier(app)
        val manager = requireNotNull(app.getSystemService(NotificationManager::class.java))
        // On API 26+ NotificationCompat silences a non-summary notification with GROUP_ALERT_SUMMARY.
        fun alertBehavior() = manager.activeNotifications.single { it.tag == NotificationNotifier.botTag("b") }
            .notification.groupAlertBehavior

        notifier.reply("b", "NexBot")
        assertEquals(Notification.GROUP_ALERT_SUMMARY, alertBehavior())
        notifier.reply("b", "NexBot", accountDigest = "a", eventId = "1", urgent = true)
        assertEquals(Notification.GROUP_ALERT_ALL, alertBehavior())
        notifier.reply("b", "NexBot", accountDigest = "a", eventId = "2", urgent = true)
        assertEquals(Notification.GROUP_ALERT_SUMMARY, alertBehavior())
    }

    @Test
    fun `cards and attention use only mobile titles even when the workbench and session expose raw names`() {
        val tracker = CliNotificationTracker()
        tracker.onFrame("""{"type":"list","sessions":[]}""")
        tracker.onFrame("""{"type":"pong"}""")
        tracker.onFrame("""{"type":"workbench","sessions":[{"sessionKey":"s","title":"private workbench"}]}""")
        tracker.onFrame("""{"type":"requests","key":"s","requests":[{"id":"1","kind":"permission","mobileTitle":"旅行预算"}]}""")
        tracker.onFrame("""{"type":"attention","sessions":[{"key":"s","phase":"needs_you","since":1}]}""")
        val event = tracker.onFrame(
            """{"type":"list.delta","upserts":[{"key":"s","title":"private session","state":"waiting","online":true,"mobileNotify":true}]}""",
        ).single()
        assertEquals("旅行预算", event.title)
        assertEquals("card:1", event.eventId)
        assertTrue(tracker.onFrame("""{"type":"attention","sessions":[{"key":"s","phase":"needs_you","since":2}]}""").isEmpty())
        val card = tracker.onFrame("""{"type":"requests","key":"s","requests":[{"id":"2","kind":"permission"}]}""").single()
        assertEquals("Agent 会话", card.title)
        val done = tracker.onFrame("""{"type":"attention","sessions":[{"key":"s","phase":"done","since":3}]}""").single()
        assertEquals("Agent 会话", done.title)
        val error = tracker.onFrame("""{"type":"attention","sessions":[{"key":"s","phase":"error","since":4,"mobileTitle":"行程"}]}""").single()
        assertEquals("行程", error.title)
    }
}
