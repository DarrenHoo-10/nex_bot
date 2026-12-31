package com.nexorai.nexbot.sync

import com.nexorai.nexbot.core.ApprovalRow
import com.nexorai.nexbot.core.CoreClient
import com.nexorai.nexbot.core.CoreException
import com.nexorai.nexbot.core.EmailContinueResult
import com.nexorai.nexbot.core.EmailRegisterResult
import com.nexorai.nexbot.core.LiveFrame
import com.nexorai.nexbot.core.WorkspaceTransport
import com.nexorai.nexbot.data.ConnectionStore
import com.nexorai.nexbot.data.StoredConnection
import com.nexorai.nexbot.notifications.Notifier
import com.nexorai.nexbot.ui.CompanionLook
import java.util.ArrayDeque
import java.util.Collections
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import kotlin.coroutines.CoroutineContext
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import okhttp3.mockwebserver.SocketPolicy
import org.junit.After
import org.junit.Before
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/**
 * The repository against a fake Core, with no Android runtime: every request
 * shape, every state transition and the retry key are asserted here.
 */
class RepositoryTest {
    private class FakeStore(var saved: StoredConnection? = null) : ConnectionStore {
        private val epoch = AtomicLong(0L)
        private val pendingCleanupLock = Any()
        private var pendingCleanup: Set<String> = emptySet()
        private val notificationPrefs = mutableMapOf<String, Boolean>()
        private val notificationRules = mutableMapOf<String, String>()
        @Volatile var failClearCommit = false
        @Volatile var failSave = false
        val atomicClearCalls = AtomicInteger(0)

        override fun loadNotificationPreference(scopeKey: String): Boolean? =
            synchronized(notificationPrefs) { notificationPrefs[scopeKey] }

        override fun saveNotificationPreference(scopeKey: String, enabled: Boolean) {
            synchronized(notificationPrefs) { notificationPrefs[scopeKey] = enabled }
        }

        override fun loadNotificationRules(scopeKey: String): String? =
            synchronized(notificationRules) { notificationRules[scopeKey] }

        override fun saveNotificationRules(scopeKey: String, json: String) {
            synchronized(notificationRules) { notificationRules[scopeKey] = json }
        }

        override fun webStorageEpoch(): Long = epoch.get()

        override fun bumpWebStorageEpoch(): Long = epoch.incrementAndGet()

        override fun loadPendingCleanupNamespaces(): Set<String> =
            synchronized(pendingCleanupLock) { pendingCleanup }

        override fun savePendingCleanupNamespaces(namespaces: Set<String>): Boolean {
            synchronized(pendingCleanupLock) { pendingCleanup = namespaces.toSet() }
            return true
        }

        override fun clearConnectionAndRecordCleanup(pendingNamespaces: Set<String>, nextEpoch: Long): Boolean {
            atomicClearCalls.incrementAndGet()
            if (failClearCommit) return false
            synchronized(pendingCleanupLock) {
                pendingCleanup = pendingNamespaces.toSet()
                if (epoch.get() < nextEpoch) epoch.set(nextEpoch)
                saved = null
            }
            return true
        }

        override fun load(): StoredConnection? = saved

        override fun save(connection: StoredConnection) {
            if (failSave) throw java.io.IOException("local credential storage failed")
            saved = connection
        }

        override fun clear() {
            saved = null
        }
    }

    private data class ReplyNotice(val id: String, val title: String, val preview: String?, val urgent: Boolean)

    private class RecordingNotifier : Notifier {
        val approvals = CopyOnWriteArrayList<Pair<String, String>>()
        val replies = CopyOnWriteArrayList<ReplyNotice>()
        val cancelledBots = CopyOnWriteArrayList<String>()

        override fun cancelBot(botId: String) {
            cancelledBots.add(botId)
        }

        override fun approval(botId: String, botName: String) {
            approvals.add(botId to botName)
        }

        override fun reply(botId: String, botName: String) {
            reply(botId, botName, accountDigest = null)
        }

        override fun reply(
            botId: String,
            botName: String,
            accountDigest: String?,
            eventId: String?,
            preview: String?,
            urgent: Boolean,
            look: CompanionLook?,
            report: Boolean,
            silent: Boolean,
            stage: String?,
        ) {
            replies.add(ReplyNotice(botId, botName, preview, urgent))
        }

        suspend fun awaitReplies(count: Int) = withTimeout(5_000) {
            while (replies.size < count) delay(5)
        }
    }

    /** Serves the live stream forever and everything else from an explicit queue. */
    private class Fixture : Dispatcher() {
        private val queued = ArrayDeque<MockResponse>()
        val stateCalls = AtomicInteger(0)
        @Volatile var onState: ((Int, RecordedRequest) -> MockResponse?)? = null
        @Volatile var onRequest: ((RecordedRequest) -> MockResponse?)? = null

        fun enqueue(response: MockResponse) {
            synchronized(queued) { queued.addLast(response) }
        }

        override fun dispatch(request: RecordedRequest): MockResponse {
            onRequest?.invoke(request)?.let { return it }
            val path = request.path.orEmpty()
            if (path.startsWith("/api/events")) {
                return MockResponse()
                    .setResponseCode(200)
                    .setHeader("Content-Type", "text/event-stream")
                    .setBody("")
            }
            if (path.startsWith("/api/state")) {
                val count = stateCalls.incrementAndGet()
                onState?.invoke(count, request)?.let { return it }
            }
            synchronized(queued) { if (queued.isNotEmpty()) return queued.removeFirst() }
            return MockResponse().setResponseCode(404).setBody("""{"error":"unexpected request"}""")
        }
    }

    private lateinit var server: MockWebServer
    private lateinit var fixture: Fixture
    private lateinit var scope: CoroutineScope
    private lateinit var store: FakeStore

    @Before
    fun setUp() {
        server = MockWebServer()
        fixture = Fixture()
        server.start()
        server.dispatcher = fixture
        scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        store = FakeStore()
    }

    @After
    fun tearDown() {
        scope.cancel()
        server.shutdown()
    }

    // ---- fixtures --------------------------------------------------------

    // MockWebServer advertises the machine's own host name; the phone's rule
    // only accepts loopback or a private address, so name the fixture by IP.
    private fun origin(): String = "http://127.0.0.1:${server.port}"

    private fun repository(
        notifier: Notifier = Notifier.None,
        openBrowser: (String) -> Boolean = { true },
        clock: () -> Long = System::currentTimeMillis,
        tailDelayMs: Long = 1,
        snapshotMinIntervalMs: Long = 1,
        tickMs: Long = 3_600_000,
        backgroundGraceMs: Long = 1,
        onClearWorkspaceData: suspend (List<String>, List<String>) -> Boolean = { _, _ -> true },
        persistDispatcher: CoroutineDispatcher = Dispatchers.IO,
        onStaleExpireIgnored: () -> Unit = {},
    ): Repository = Repository(
        store = store,
        notifier = notifier,
        clientFactory = { address -> CoreClient(address) },
        scope = scope,
        deviceName = { "Pixel Test · Android" },
        clock = clock,
        tailDelayMs = tailDelayMs,
        snapshotMinIntervalMs = snapshotMinIntervalMs,
        tickMs = tickMs,
        backgroundGraceMs = backgroundGraceMs,
        openBrowser = openBrowser,
        onClearWorkspaceData = onClearWorkspaceData,
        persistDispatcher = persistDispatcher,
        onStaleExpireIgnored = onStaleExpireIgnored,
    )

    private fun json(body: String): MockResponse = MockResponse()
        .setResponseCode(200)
        .setHeader("Content-Type", "application/json; charset=utf-8")
        .setBody(body)

    private fun identityBody(methods: String = """["password"]""") =
        """{"version":1,"coreId":"core-1","loginRequired":true,"initialized":true,"loginMethods":$methods}"""

    private fun choiceBody(provider: String, expiresAt: Long = System.currentTimeMillis() + 60_000) =
        """{"status":"choose_account","provider":"$provider","transactionId":"tx-c","bindingToken":"bind-c","stepId":"step-c","expiresAt":$expiresAt}"""

    private fun browserStartBody() =
        """{"transactionId":"tx-b","bindingToken":"bind-b","authorizeUrl":"https://user.example.test/nexbot/authorize?state=s","expiresAt":${System.currentTimeMillis() + 600_000},"pollIntervalSeconds":1}"""

    private fun resumeBody() = """{"authenticated":true,"protocol":"native-v1","sessionId":"s1","coreId":"core-1","expiresAt":${System.currentTimeMillis() + 3_600_000}}"""

    private fun sessionBody() = """{"token":"token-1","sessionId":"s1","coreId":"core-1","expiresAt":${System.currentTimeMillis() + 3_600_000},"protocol":"native-v1","version":1}"""

    private fun stateBody(
        bots: List<String> = emptyList(),
        approvals: List<String> = emptyList(),
        cursor: Long = 1,
        revision: Long? = null,
        coreId: String = "ws-1",
        bootId: String = "boot-1",
    ): String {
        val rev = revision?.let { ""","revision":$it""" }.orEmpty()
        return """{"view":"summary","sync":{"cursor":$cursor$rev,"privacyEpoch":1,"coreId":"$coreId","bootId":"$bootId"},"bots":[${bots.joinToString(",")}],"tasks":[],"approvals":[${approvals.joinToString(",")}],"routines":[],"occurrences":[],"memories":[],"devices":[],"onlineDevices":[],"delegations":[],"journal":[]}"""
    }

    private fun bot(id: String, name: String, unread: Int = 0) =
        """{"id":"$id","name":"$name","version":1,"read_seq":0,"unread_count":$unread,"last_message":"hi"}"""

    private fun approval(id: String, hash: String, botId: String = "bot-1", externalGroup: Int = 0) =
        """{"id":"$id","argument_hash":"$hash","external_group":$externalGroup,"expires_at":0,"tool_name":"device.exec","arguments_json":"{}","authorization_snapshot_json":"{}","bot_id":"$botId","conversation_id":"c1","task_id":"t1","call_id":"call-1"}"""

    private fun message(id: String, seq: Long, role: String, content: String) =
        """{"id":"$id","bot_id":"bot-1","seq":$seq,"role":"$role","kind":"message","content":"$content"}"""

    private fun messagesBody(messages: List<String>, hasMore: Boolean = false) =
        """{"sync":{"cursor":1,"privacyEpoch":1,"coreId":"ws-1","bootId":"boot-1"},"messages":[${messages.joinToString(",")}],"hasMore":$hasMore,"streaming":[]}"""

    private suspend fun await(
        repo: Repository,
        timeout: Long = 5_000,
        predicate: (Repository.UiState) -> Boolean,
    ): Repository.UiState = withTimeout(timeout) { repo.state.first(predicate) }

    private suspend fun readyRepo(
        notifier: Notifier = Notifier.None,
        clock: () -> Long = System::currentTimeMillis,
        tailDelayMs: Long = 1,
        snapshotMinIntervalMs: Long = 1,
        backgroundGraceMs: Long = 1,
    ): Repository {
        store.saved = StoredConnection(
            origin = origin(),
            publicCoreId = "core-1",
            token = "token-old",
            sessionId = "s1",
            expiresAt = System.currentTimeMillis() + 3_600_000,
        )
        fixture.enqueue(json(resumeBody()))
        fixture.enqueue(json(stateBody(bots = listOf(bot("bot-1", "Ada")))))
        val repo = repository(
            notifier = notifier,
            clock = clock,
            tailDelayMs = tailDelayMs,
            snapshotMinIntervalMs = snapshotMinIntervalMs,
            backgroundGraceMs = backgroundGraceMs,
        )
        repo.start()
        await(repo) {
            it.phase == Repository.Phase.Ready && it.bots.any { bot -> bot.id == "bot-1" }
        }
        return repo
    }

    /** Drain recorded requests until [wanted] matching [prefix] are seen. */
    private fun requestsFor(prefix: String, wanted: Int = 1, timeoutMs: Long = 5_000): List<RecordedRequest> {
        val found = mutableListOf<RecordedRequest>()
        val deadline = System.currentTimeMillis() + timeoutMs
        while (found.size < wanted && System.currentTimeMillis() < deadline) {
            val request = server.takeRequest(50, TimeUnit.MILLISECONDS) ?: continue
            if (request.path.orEmpty().startsWith(prefix)) found.add(request)
        }
        return found
    }

    /** Drain everything recorded so far, in order. */
    private fun drainRequests(timeoutMs: Long = 200): List<RecordedRequest> {
        val found = mutableListOf<RecordedRequest>()
        val deadline = System.currentTimeMillis() + timeoutMs
        while (System.currentTimeMillis() < deadline) {
            val request = server.takeRequest(50, TimeUnit.MILLISECONDS) ?: break
            found.add(request)
        }
        return found
    }

    // ---- tests -----------------------------------------------------------

    @Test
    fun `email continue and registration validate Core and handle auto-login and fallback`() = runBlocking {
        val repo = repository()
        for (bad in listOf("http://public.example.test", origin() + "/workspace", origin() + "?token=bad")) {
            assertFailsWith<CoreException> { repo.continueEmail(bad, "new@example.test") }
            assertFailsWith<CoreException> { repo.requestRegistrationCode(bad, "new@example.test") }
            assertFailsWith<CoreException> {
                repo.registerEmail(bad, "new@example.test", "012345", "synthetic", "synthetic")
            }
        }
        assertEquals(0, server.requestCount)

        repo.start()
        await(repo) { it.phase == Repository.Phase.Login }

        fixture.enqueue(json("""{"status":"login","email":"old@example.test"}"""))
        assertEquals(
            EmailContinueResult.Login("old@example.test"),
            repo.continueEmail(origin(), " old@example.test "),
        )

        fixture.enqueue(json("""{"status":"register","email":"new@example.test","resendAfterSeconds":60}"""))
        assertEquals(
            EmailContinueResult.Register("new@example.test", 60),
            repo.continueEmail(origin() + "/", "new@example.test"),
        )

        fixture.enqueue(json("""{"status":"accepted"}""").setResponseCode(202))
        repo.requestRegistrationCode(origin(), "new@example.test")

        // Fallback when auto-login fails: stays on Login without persisting credentials.
        fixture.enqueue(json(identityBody()))
        fixture.enqueue(json("""{"status":"registered","autoLoginFailed":true}""").setResponseCode(201))
        val fallback = repo.registerEmail(origin(), "new@example.test", "012345", "synthetic", "synthetic")
        assertEquals(EmailRegisterResult.AutoLoginFailed, fallback)
        assertEquals(Repository.Phase.Login, repo.state.value.phase)
        assertFalse(repo.state.value.busy)
        assertNull(store.saved)

        // Normal registration with auto-login: saves connection and enters Ready.
        fixture.enqueue(json(identityBody()))
        fixture.enqueue(
            json("""{"status":"registered","token":"token-reg","sessionId":"s-reg","coreId":"core-1","expiresAt":${System.currentTimeMillis() + 3_600_000},"needsNickname":true}""")
                .setResponseCode(201),
        )
        fixture.enqueue(json(stateBody(bots = listOf(bot("bot-1", "Ada")))))
        val signedIn = repo.registerEmail(origin(), " new@example.test ", "654321", "synthetic", "synthetic")
        assertTrue(signedIn is EmailRegisterResult.SignedIn)
        signedIn as EmailRegisterResult.SignedIn
        assertTrue(signedIn.needsNickname)
        await(repo) { it.phase == Repository.Phase.Ready && it.bots.any { bot -> bot.id == "bot-1" } }
        assertEquals("token-reg", store.saved?.token)
        assertEquals("new@example.test", store.saved?.account)
        assertEquals("core-1", store.saved?.publicCoreId)
        repo.close()
    }

    @Test
    fun `registerEmail separates post-registration local failures from registration errors and keeps coreId check`() = runBlocking {
        // 1. Core identity mismatch still fails as a security error.
        val repo1 = repository()
        try {
            repo1.start()
            await(repo1) { it.phase == Repository.Phase.Login }
            fixture.enqueue(json(identityBody()))
            fixture.enqueue(
                json("""{"status":"registered","token":"token-reg","sessionId":"s-reg","coreId":"wrong-core","expiresAt":${System.currentTimeMillis() + 3_600_000},"needsNickname":true}""")
                    .setResponseCode(201),
            )
            val mismatch = assertFailsWith<CoreException> {
                repo1.registerEmail(origin(), "new@example.test", "123456", "synthetic", "synthetic")
            }
            assertEquals("Core 身份在登录期间发生变化", mismatch.message)
            assertFalse(repo1.state.value.busy)
            assertNull(store.saved)
        } finally {
            repo1.close()
        }

        // 2. Local credential save failure after 201 registered returns LocalLoginFailed (not raw exception).
        store.failSave = true
        val repo2 = repository()
        try {
            repo2.start()
            await(repo2) { it.phase == Repository.Phase.Login }
            fixture.enqueue(json(identityBody()))
            fixture.enqueue(
                json("""{"status":"registered","token":"token-reg","sessionId":"s-reg","coreId":"core-1","expiresAt":${System.currentTimeMillis() + 3_600_000},"needsNickname":true}""")
                    .setResponseCode(201),
            )
            val saveFailed = repo2.registerEmail(origin(), "new@example.test", "123456", "synthetic", "synthetic")
            assertTrue(saveFailed is EmailRegisterResult.LocalLoginFailed)
            saveFailed as EmailRegisterResult.LocalLoginFailed
            assertFalse(saveFailed.needsCleanupRetry)
            assertEquals(Repository.Phase.Login, repo2.state.value.phase)
            assertFalse(repo2.state.value.busy)
            assertNull(store.saved)
        } finally {
            store.failSave = false
            repo2.close()
        }

        // 3. Pending previous-account cleanup failure after 201 registered returns LocalLoginFailed with cleanup retry.
        store.savePendingCleanupNamespaces(setOf("stale-prev-ns"))
        val repo3 = repository(onClearWorkspaceData = { _, _ -> false })
        try {
            repo3.start()
            await(repo3) { it.phase == Repository.Phase.Login }
            fixture.enqueue(json(identityBody()))
            fixture.enqueue(
                json("""{"status":"registered","token":"token-reg","sessionId":"s-reg","coreId":"core-1","expiresAt":${System.currentTimeMillis() + 3_600_000},"needsNickname":true}""")
                    .setResponseCode(201),
            )
            val cleanupFailed = repo3.registerEmail(origin(), "new@example.test", "123456", "synthetic", "synthetic")
            assertTrue(cleanupFailed is EmailRegisterResult.LocalLoginFailed)
            cleanupFailed as EmailRegisterResult.LocalLoginFailed
            assertTrue(cleanupFailed.needsCleanupRetry)
            assertTrue(repo3.state.value.hasPendingCleanupRetry)
            assertEquals(Repository.Phase.Login, repo3.state.value.phase)
            assertFalse(repo3.state.value.busy)
            assertNull(store.saved)
        } finally {
            store.savePendingCleanupNamespaces(emptySet())
            repo3.close()
        }
    }

    @Test
    fun `login stores the session and shows the fleet`() = runBlocking {
        fixture.enqueue(json(identityBody()))
        fixture.enqueue(json("""{"transactionId":"tx-1","bindingToken":"bind-1","stepId":"step-1","challenge":"password","expiresAt":0}"""))
        fixture.enqueue(json(sessionBody()))
        fixture.enqueue(json(stateBody(bots = listOf(bot("bot-1", "Ada")))))
        val repo = repository()
        repo.start()
        await(repo) { it.phase == Repository.Phase.Login }

        repo.login(origin(), "owner@example.test", " synthetic password ")
        val ready = try {
            await(repo) {
                it.phase == Repository.Phase.Ready && it.bots.any { bot -> bot.id == "bot-1" }
            }
        } catch (timeout: kotlinx.coroutines.TimeoutCancellationException) {
            val current = repo.state.value
            val paths = drainRequests().map { it.path }
            throw AssertionError(
                "origin=${origin()} phase=${current.phase} error=${current.error} busy=${current.busy} bots=${current.bots.size} paths=$paths",
                timeout,
            )
        }
        assertEquals("core-1", ready.connection?.publicCoreId)
        assertEquals("token-1", store.saved?.token)
        assertEquals("owner@example.test", store.saved?.account)
        val requests = requestsFor("/api/auth/", wanted = 2)
        assertEquals(listOf("/api/auth/start", "/api/auth/respond"), requests.map { it.path })
        assertTrue(requests.last().body.readUtf8().contains("\"password\":\" synthetic password \""))
        repo.close()
    }

    @Test
    fun `a phone login survives a wrong code and finishes on the same transaction`() = runBlocking {
        fixture.enqueue(json(identityBody("""["password","sms"]""")))
        fixture.enqueue(
            json("""{"transactionId":"tx-s","bindingToken":"bind-s","stepId":"step-s","challenge":"sms_otp","expiresAt":${System.currentTimeMillis() + 600_000},"resendAfterSeconds":60}"""),
        )
        val repo = repository()
        repo.start()
        await(repo) { it.phase == Repository.Phase.Login }

        repo.sendSmsCode(origin(), " 13800000000 ")
        val sent = await(repo) { it.sms != null && !it.busy }
        assertEquals("13800000000", sent.sms?.account)
        assertTrue(sent.sms!!.resendAt > System.currentTimeMillis() + 50_000)

        fixture.enqueue(
            MockResponse().setResponseCode(401)
                .setHeader("Content-Type", "application/json")
                .setBody("""{"error":"验证码错误"}"""),
        )
        repo.verifySmsCode(origin(), "13800000000", "000000")
        val wrong = await(repo) { it.error != null && !it.busy }
        assertEquals("验证码错误", wrong.error)
        assertEquals(Repository.Phase.Login, wrong.phase)

        fixture.enqueue(json(sessionBody()))
        fixture.enqueue(json(stateBody(bots = listOf(bot("bot-1", "Ada")))))
        repo.verifySmsCode(origin(), "13800000000", "123456")
        await(repo) { it.phase == Repository.Phase.Ready && it.bots.any { bot -> bot.id == "bot-1" } }
        assertEquals("token-1", store.saved?.token)
        assertEquals("13800000000", store.saved?.account)
        val requests = requestsFor("/api/auth/", wanted = 3)
        assertEquals(listOf("/api/auth/start", "/api/auth/respond", "/api/auth/respond"), requests.map { it.path })
        val start = requests[0].body.readUtf8()
        assertTrue(start.contains("\"method\":\"sms\""), start)
        assertTrue(start.contains("\"account\":\"13800000000\""), start)
        val retry = requests[2].body.readUtf8()
        assertTrue(retry.contains("\"transactionId\":\"tx-s\""), retry)
        assertTrue(retry.contains("\"code\":\"123456\""), retry)
        repo.close()
    }

    @Test
    fun `verified phone can retry the original password without a new SMS`() = runBlocking {
        fixture.enqueue(json(identityBody("""["password","sms"]""")))
        fixture.enqueue(json("""{"transactionId":"tx-s","bindingToken":"bind-s","stepId":"step-s","challenge":"sms_otp"}"""))
        fixture.enqueue(json(choiceBody("phone")))
        val repo = repository()
        repo.start()
        await(repo) { it.phase == Repository.Phase.Login }
        repo.sendSmsCode(origin(), "13800000000")
        await(repo) { it.sms != null }
        repo.verifySmsCode(origin(), "13800000000", "123456")
        val choice = await(repo) { it.choiceProvider == "phone" }
        assertEquals("+86 138****0000", choice.choiceDisplay)
        assertNull(choice.sms)
        assertNull(store.saved)

        fixture.enqueue(json("""{"error":"邮箱或密码错误"}""").setResponseCode(400))
        repo.linkAccount("owner@example.test", "wrong")
        val refused = await(repo) { it.error != null && !it.busy }
        assertEquals("phone", refused.choiceProvider)
        assertEquals("+86 138****0000", refused.choiceDisplay)
        assertEquals("邮箱或密码错误", refused.error)
        assertNull(store.saved)
        fixture.enqueue(json(sessionBody()))
        fixture.enqueue(json(stateBody()))
        repo.linkAccount(" owner@example.test ", " synthetic password ")
        val ready = await(repo) { it.phase == Repository.Phase.Ready }
        assertNull(ready.choiceProvider)
        assertNull(ready.choiceDisplay)
        assertEquals("owner@example.test", store.saved?.account)
        assertEquals("token-1", store.saved?.token)
        val requests = requestsFor("/api/auth/", wanted = 4)
        assertEquals(listOf("/api/auth/start") + List(3) { "/api/auth/respond" }, requests.map { it.path })
        for ((request, password) in requests.drop(2).zip(listOf("wrong", " synthetic password "))) {
            assertNull(request.getHeader("Authorization"))
            assertEquals(
                """{"transactionId":"tx-c","bindingToken":"bind-c","stepId":"step-c","choice":"link","email":"owner@example.test","password":"$password"}""",
                request.body.readUtf8(),
            )
        }
        repo.close()
    }

    @Test
    fun `phone choiceDisplay reflects verified phone B instead of expired connection phone A and clears on cancel`() = runBlocking {
        store.saved = StoredConnection(
            origin = origin(),
            publicCoreId = "core-1",
            account = "+86 13800138000",
            token = "expired-token",
            sessionId = "s-old",
            expiresAt = 1L,
        )
        val repo = repository()
        try {
            repo.start()
            val expired = await(repo) { it.phase == Repository.Phase.Login }
            assertEquals("+86 13800138000", expired.connection?.account)

            fixture.enqueue(json(identityBody("""["password","sms"]""")))
            fixture.enqueue(json("""{"transactionId":"tx-s","bindingToken":"bind-s","stepId":"step-s","challenge":"sms_otp"}"""))
            fixture.enqueue(json(choiceBody("phone")))

            repo.sendSmsCode(origin(), "13900139999")
            await(repo) { it.sms != null }
            repo.verifySmsCode(origin(), "13900139999", "123456")

            val choice = await(repo) { it.choiceProvider == "phone" }
            assertEquals("+86 13800138000", choice.connection?.account)
            assertEquals("+86 139****9999", choice.choiceDisplay)

            repo.cancelAccountChoice()
            val cleared = await(repo) { it.choiceProvider == null }
            assertNull(cleared.choiceDisplay)
        } finally {
            repo.close()
        }
    }

    @Test
    fun `browser choice ends polling and registers only on confirmation`() = runBlocking {
        fixture.enqueue(json(identityBody("""["browser:apple"]""")))
        fixture.enqueue(json(browserStartBody()))
        fixture.enqueue(json(choiceBody("apple")))
        val repo = repository()
        repo.start()
        await(repo) { it.phase == Repository.Phase.Login }
        repo.startBrowserLogin(origin(), "apple")
        await(repo) { it.browserLogin == "apple" }
        repo.wakeBrowserLogin()
        assertNull(await(repo) { it.choiceProvider == "apple" }.browserLogin)
        assertNull(store.saved)
        fixture.enqueue(json(sessionBody()))
        fixture.enqueue(json(stateBody()))
        repo.registerAccount()
        await(repo) { it.phase == Repository.Phase.Ready }
        assertEquals("token-1", store.saved?.token)
        val requests = requestsFor("/api/auth/", wanted = 3)
        assertEquals(listOf("/api/auth/start", "/api/auth/poll", "/api/auth/respond"), requests.map { it.path })
        assertEquals("""{"transactionId":"tx-c","bindingToken":"bind-c","stepId":"step-c","choice":"register"}""", requests.last().body.readUtf8())
        repo.close()
    }

    @Test
    fun `cancelled and expired choices cannot register`() = runBlocking {
        val repo = repository()
        repo.start()
        await(repo) { it.phase == Repository.Phase.Login }
        for (expired in listOf(false, true)) {
            fixture.enqueue(json(identityBody("""["browser:google"]""")))
            fixture.enqueue(json(browserStartBody()))
            fixture.enqueue(json(if (expired) choiceBody("google", 1) else choiceBody("google")))
            repo.startBrowserLogin(origin(), "google")
            await(repo) { it.browserLogin == "google" }
            repo.wakeBrowserLogin()
            if (expired) await(repo) { it.error?.contains("过期") == true }
            else {
                await(repo) { it.choiceProvider == "google" }
                repo.cancelAccountChoice()
            }
            repo.registerAccount()
            assertNull(repo.state.value.choiceProvider)
            assertEquals(Repository.Phase.Login, repo.state.value.phase)
            assertNull(store.saved)
        }
        assertTrue(drainRequests().none { it.path == "/api/auth/respond" })
        repo.close()
    }

    @Test
    fun `a browser login opens the page and polls until Core hands over the session`() = runBlocking {
        val opened = Collections.synchronizedList(mutableListOf<String>())
        fixture.enqueue(json(identityBody("""["password","sms","browser:google","browser:apple"]""")))
        fixture.enqueue(json(browserStartBody()))
        fixture.enqueue(
            MockResponse().setResponseCode(202)
                .setHeader("Content-Type", "application/json")
                .setBody("""{"status":"pending"}"""),
        )
        fixture.enqueue(json(sessionBody()))
        fixture.enqueue(json(stateBody(bots = listOf(bot("bot-1", "Ada")))))
        val repo = repository(openBrowser = { url -> opened.add(url) })
        repo.start()
        await(repo) { it.phase == Repository.Phase.Login }

        repo.startBrowserLogin(origin(), "google")
        await(repo) { it.browserLogin == "google" }
        assertEquals(listOf("https://user.example.test/nexbot/authorize?state=s"), opened.toList())
        // What nexbot://auth/complete does: poll now instead of after the interval.
        repo.wakeBrowserLogin()
        await(repo) { it.phase == Repository.Phase.Ready && it.bots.any { bot -> bot.id == "bot-1" } }
        assertEquals("token-1", store.saved?.token)
        assertEquals("", store.saved?.account)
        val requests = requestsFor("/api/auth/", wanted = 3)
        assertEquals(listOf("/api/auth/start", "/api/auth/poll", "/api/auth/poll"), requests.map { it.path })
        val start = requests[0].body.readUtf8()
        assertTrue(start.contains("\"method\":\"browser\""), start)
        assertTrue(start.contains("\"provider\":\"google\""), start)
        assertTrue(start.contains("\"appReturn\":true"), start)
        assertTrue(requests[2].body.readUtf8().contains("\"bindingToken\":\"bind-b\""))
        repo.close()
    }

    @Test
    fun `a refused browser login stops polling and shows Core's message`() = runBlocking {
        fixture.enqueue(json(identityBody("""["password","browser:google"]""")))
        fixture.enqueue(json(browserStartBody()))
        fixture.enqueue(
            MockResponse().setResponseCode(410)
                .setHeader("Content-Type", "application/json")
                .setBody("""{"error":"登录已取消"}"""),
        )
        val repo = repository()
        repo.start()
        await(repo) { it.phase == Repository.Phase.Login }

        repo.startBrowserLogin(origin(), "google")
        await(repo) { it.browserLogin == "google" }
        repo.wakeBrowserLogin()
        val failed = await(repo) { it.error != null }
        assertEquals("登录已取消", failed.error)
        assertNull(failed.browserLogin)
        assertEquals(Repository.Phase.Login, failed.phase)
        delay(1_500)
        assertEquals(1, drainRequests().count { it.path == "/api/auth/poll" })
        repo.close()
    }

    @Test
    fun `resume sends the saved token only to the recorded Core`() = runBlocking {
        val repo = readyRepo()
        val requests = drainRequests()
        val stateRequest = requests.firstOrNull { it.path.orEmpty().startsWith("/api/state") }
        assertNotNull(stateRequest)
        assertEquals("Bearer token-old", stateRequest.getHeader("Authorization"))
        val resumeRequest = requests.firstOrNull { it.path.orEmpty().startsWith("/api/session") }
        assertNotNull(resumeRequest)
        assertTrue(resumeRequest.body.readUtf8().contains("token-old"))
        repo.close()
    }

    @Test
    fun `a failed send keeps the idempotency key for the retry`() = runBlocking {
        val repo = readyRepo()
        fixture.enqueue(json(messagesBody(listOf(message("m1", 1, "assistant", "hello")))))
        fixture.enqueue(json(stateBody(bots = listOf(bot("bot-1", "Ada")))))
        fixture.enqueue(json(messagesBody(emptyList())))
        repo.selectBot("bot-1")
        await(repo) { it.messages.size == 1 }
        // Let selectBot's forced snapshot and tail finish before queueing the
        // send responses; otherwise a background reload can consume them.
        delay(300)
        drainRequests()

        fixture.enqueue(MockResponse().setSocketPolicy(SocketPolicy.DISCONNECT_AT_START))
        repo.send("hello")
        val first = requestsFor("/api/agents/input").single()
        fixture.enqueue(json("""{"taskId":"task-1"}"""))
        repo.send("hello")
        val second = requestsFor("/api/agents/input").single()
        val ids = listOf(first, second).map { request ->
            Regex("\"clientId\":\"([^\"]+)\"").find(request.body.readUtf8())?.groupValues?.get(1)
        }
        assertNotNull(ids[0])
        assertEquals(ids[0], ids[1])
        repo.close()
    }

    @Test
    fun `a new topic posts the selected bot and passes Core's refusal on`() = runBlocking {
        val repo = readyRepo()
        fixture.enqueue(json(messagesBody(listOf(message("m1", 1, "assistant", "hello")))))
        fixture.enqueue(json(stateBody(bots = listOf(bot("bot-1", "Ada")))))
        fixture.enqueue(json(messagesBody(emptyList())))
        repo.selectBot("bot-1")
        await(repo) { it.messages.size == 1 }
        delay(300)
        drainRequests()

        fixture.enqueue(json("""{"marked":true}"""))
        assertTrue(repo.startNewTopic())
        val request = requestsFor("/api/agents/topic").single()
        assertEquals("""{"botId":"bot-1"}""", request.body.readUtf8())
        delay(300)
        drainRequests()

        fixture.enqueue(
            MockResponse()
                .setResponseCode(400)
                .setHeader("Content-Type", "application/json")
                .setBody("""{"error":"请等待当前任务结束后再开启新话题"}"""),
        )
        val failure = assertFailsWith<CoreException> { repo.startNewTopic() }
        assertEquals("请等待当前任务结束后再开启新话题", failure.message)
        repo.close()
    }

    @Test
    fun `an approval decision posts the hash from the snapshot`() = runBlocking {
        val repo = readyRepo()
        repo.decide(
            ApprovalRow(id = "approval-1", argumentHash = "hash-1", toolName = "device.exec", botId = "bot-1"),
            allow = true,
        )
        val request = requestsFor("/api/approvals").firstOrNull()
        assertNotNull(request)
        val body = request.body.readUtf8()
        assertTrue(body.contains("\"id\":\"approval-1\""), body)
        assertTrue(body.contains("\"hash\":\"hash-1\""), body)
        assertTrue(body.contains("\"allow\":true"), body)
        repo.close()
    }

    @Test
    fun `a revoked session clears the stored connection and returns to login`() = runBlocking {
        store.saved = StoredConnection(
            origin = origin(),
            publicCoreId = "core-1",
            token = "token-old",
            sessionId = "s1",
            expiresAt = System.currentTimeMillis() + 3_600_000,
        )
        fixture.enqueue(json(resumeBody()))
        fixture.enqueue(
            MockResponse().setResponseCode(401)
                .setHeader("Content-Type", "application/json")
                .setBody("""{"error":"Unauthorized"}"""),
        )
        val repo = repository()
        repo.start()
        await(repo) { it.phase == Repository.Phase.Login }
        assertNull(store.saved)
        repo.close()
    }

    @Test
    fun `a public http address is refused before any request`() = runBlocking {
        val repo = repository()
        repo.start()
        await(repo) { it.phase == Repository.Phase.Login }
        repo.login("http://bot.example.com", "owner@example.test", "pw")
        val failed = await(repo) { it.error != null }
        assertEquals(Repository.Phase.Login, failed.phase)
        assertTrue(failed.error!!.contains("https", ignoreCase = true), failed.error)
        repo.close()
    }

    @Test
    fun `new unread mail on another bot is announced once`() = runBlocking {
        val notifier = RecordingNotifier()
        val repo = readyRepo(notifier)
        fixture.enqueue(json(stateBody(bots = listOf(bot("bot-2", "Beta", unread = 1)))))
        repo.retry()
        notifier.awaitReplies(1)
        assertEquals(ReplyNotice("bot-2", "NexBot", null, false), notifier.replies.single())
        // Wait for a later reply, not just the state flow update that precedes announce().
        fixture.enqueue(json(stateBody(bots = listOf(bot("bot-2", "Beta", unread = 1), bot("bot-3", "Gamma", unread = 1)))))
        repo.retry()
        notifier.awaitReplies(2)
        assertEquals(listOf("bot-2", "bot-3"), notifier.replies.map { it.id })
        repo.close()
    }

    @Test
    fun `the open bot still announces new approvals once but suppresses ordinary replies`() = runBlocking {
        val notifier = RecordingNotifier()
        val repo = readyRepo(notifier)
        try {
            repo.setActiveNotificationTarget(Repository.NotificationTarget.Bot("bot-1"))
            val pending = listOf(approval("a1", "h1"))
            for (unread in 1..2) {
                val bots = listOf(bot("bot-1", "Ada", unread), bot("bot-2", "Beta", unread))
                fixture.enqueue(json(stateBody(bots = bots, approvals = pending)))
                repo.retry()
                notifier.awaitReplies(unread)
            }
            assertEquals(listOf("bot-1" to "NexBot"), notifier.approvals.toList())
            assertEquals(listOf("bot-2", "bot-2"), notifier.replies.map { it.id })
        } finally {
            repo.close()
        }
    }

    @Test
    fun `resolved approvals withdraw notifications for any bot whose last local approval disappears`() = runBlocking {
        val notifier = RecordingNotifier()
        val repo = readyRepo(notifier)
        try {
            repo.setActiveNotificationTarget(Repository.NotificationTarget.Bot("bot-1"))
            notifier.cancelledBots.clear() // Opening the conversation clears its previous notification.

            // A third bot's reply comes after approval handling, unlike the state flow update.
            suspend fun snapshot(unread: Int, vararg pending: String) {
                val bots = listOf(bot("bot-1", "Ada"), bot("bot-2", "Beta"), bot("bot-3", "Gamma", unread))
                fixture.enqueue(json(stateBody(bots = bots, approvals = pending.toList())))
                repo.retry()
                notifier.awaitReplies(unread)
            }

            val first = approval("a1", "h1")
            val second = approval("a2", "h2")
            val replacement = approval("a3", "h3")
            val otherBot = approval("a4", "h4", "bot-2")
            val external = approval("a5", "h5", externalGroup = 1)
            snapshot(1, first, second, otherBot, external)
            assertEquals(listOf("bot-1", "bot-2"), notifier.approvals.map { it.first })
            snapshot(2, second, external)
            assertEquals(listOf("bot-2"), notifier.cancelledBots.toList()) // bot-2's approval resolved; bot-1 still has second.

            snapshot(3, replacement, external)
            assertEquals(listOf("bot-1", "bot-2", "bot-1"), notifier.approvals.map { it.first })
            assertEquals(listOf("bot-2"), notifier.cancelledBots.toList())

            snapshot(4, external)
            assertEquals(listOf("bot-2", "bot-1"), notifier.cancelledBots.toList())
            snapshot(5)
            assertEquals(listOf("bot-2", "bot-1"), notifier.cancelledBots.toList())
        } finally {
            repo.close()
        }
    }

    @Test
    fun `turning off notifications does not strand an open bot approval`() = runBlocking {
        val notifier = RecordingNotifier()
        val repo = readyRepo(notifier)
        try {
            repo.setActiveNotificationTarget(Repository.NotificationTarget.Bot("bot-1"))
            notifier.cancelledBots.clear()
            val bots = listOf(bot("bot-1", "Ada"))
            fixture.enqueue(json(stateBody(bots = bots, approvals = listOf(approval("a1", "h1")))))
            repo.retry()
            withTimeout(5_000) { while (notifier.approvals.isEmpty()) delay(5) }

            repo.setCliNotificationsEnabled(false)
            fixture.enqueue(json(stateBody(bots = bots)))
            repo.retry()
            withTimeout(5_000) { while (notifier.cancelledBots.isEmpty()) delay(5) }
            assertEquals(listOf("bot-1"), notifier.cancelledBots.toList())
        } finally {
            repo.close()
        }
    }

    @Test
    fun `the seed snapshot after a Core restart can retire an open bot approval without replaying it`() = runBlocking {
        val notifier = RecordingNotifier()
        val repo = readyRepo(notifier)
        try {
            repo.setActiveNotificationTarget(Repository.NotificationTarget.Bot("bot-1"))
            notifier.cancelledBots.clear()
            val bots = listOf(bot("bot-1", "Ada"))
            val pending = listOf(approval("a1", "h1"))
            fixture.enqueue(json(stateBody(bots = bots, approvals = pending)))
            repo.retry()
            withTimeout(5_000) { while (notifier.approvals.isEmpty()) delay(5) }

            // A new boot invalidates the baseline and schedules a second snapshot to seed it.
            fixture.enqueue(json(stateBody(bots = bots, approvals = pending, bootId = "boot-2")))
            fixture.enqueue(json(stateBody(bots = bots, bootId = "boot-2")))
            repo.retry()
            withTimeout(5_000) { while (notifier.cancelledBots.isEmpty()) delay(5) }
            assertEquals(listOf("bot-1"), notifier.cancelledBots.toList())
            assertEquals(listOf("bot-1" to "NexBot"), notifier.approvals.toList())
        } finally {
            repo.close()
        }
    }

    @Test
    fun `Bot replies propagate Core urgency and only notification titles reach the notifier`() = runBlocking {
        val notifier = RecordingNotifier()
        val repo = readyRepo(notifier)
        try {
            val bots = listOf(
                """{"id":"bot-1","name":"private","unread_count":1,"notification_seq":11,"notification_title":"日程","notification_preview":"任务暂时受阻","notification_urgent":true}""",
                """{"id":"bot-2","name":"private","unread_count":1,"notification_seq":12,"notification_urgent":false}""",
                """{"id":"bot-3","name":"private","notification_title":"账本"}""",
                bot("bot-4", "private"),
            )
            val approvals = listOf(approval("a1", "h1", "bot-3"), approval("a2", "h2", "bot-4"))
            fixture.enqueue(json(stateBody(bots = bots, approvals = approvals)))
            repo.retry()
            notifier.awaitReplies(2)
            assertEquals(
                listOf(ReplyNotice("bot-1", "日程", "任务暂时受阻", true), ReplyNotice("bot-2", "NexBot", null, false)),
                notifier.replies.toList(),
            )
            assertEquals(listOf("bot-3" to "账本", "bot-4" to "NexBot"), notifier.approvals.toList())
        } finally {
            repo.close()
        }
    }

    @Test
    fun `master notification toggle stops bot approvals and replies without replaying missed history and persists per workspace`() = runBlocking {
        val notifier = RecordingNotifier()
        store.saved = StoredConnection(
            origin = origin(),
            publicCoreId = "core-1",
            workspaceCoreId = "ws-1",
            name = "Phone",
            account = "owner@example.test",
            token = "tok-1",
            sessionId = "s1",
            expiresAt = System.currentTimeMillis() + 3_600_000L,
        )
        fixture.enqueue(json(resumeBody()))
        fixture.enqueue(json(stateBody(bots = listOf("""{"id":"bot-1","name":"助理","unread_count":0,"notification_title":"财务助理"}"""), cursor = 1, revision = 1)))
        val repo = repository(notifier = notifier)
        try {
            repo.start()
            await(repo) { it.phase == Repository.Phase.Ready && it.connected }
            assertTrue(repo.cliNotificationsEnabled.value)
            assertFalse(repo.isNotificationPreferenceExplicit())

            // Turning the master switch OFF blocks both Bot approvals and replies/reports.
            repo.setCliNotificationsEnabled(false)
            assertFalse(repo.cliNotificationsEnabled.value)
            assertTrue(repo.isNotificationPreferenceExplicit())
            fixture.enqueue(
                json(
                    stateBody(
                        bots = listOf(
                            """{"id":"bot-1","name":"助理","unread_count":1,"notification_seq":10,"notification_title":"财务助理","notification_preview":"关闭期间的消息","notification_report":true,"notification_report_title":"财务助理 · 月度对账"}""",
                        ),
                        approvals = listOf(approval("a-off", "h-off", "bot-1")),
                        cursor = 2,
                        revision = 2,
                    ),
                ),
            )
            repo.retry()
            await(repo) { it.approvals.any { a -> a.id == "a-off" } }
            assertTrue(notifier.approvals.isEmpty())
            assertTrue(notifier.replies.isEmpty())

            // Re-enabling must not replay seq=10, while a newer report seq=11 uses notification_report_title and deduplicates by seq.
            repo.setCliNotificationsEnabled(true)
            fixture.enqueue(
                json(
                    stateBody(
                        bots = listOf(
                            """{"id":"bot-1","name":"助理","unread_count":1,"notification_seq":10,"notification_title":"财务助理","notification_preview":"关闭期间的消息"}""",
                        ),
                        cursor = 3,
                        revision = 3,
                    ),
                ),
            )
            repo.retry()
            await(repo) { it.approvals.isEmpty() }
            assertTrue(notifier.replies.isEmpty())

            fixture.enqueue(
                json(
                    stateBody(
                        bots = listOf(
                            """{"id":"bot-1","name":"助理","unread_count":1,"notification_seq":11,"notification_title":"财务助理","notification_preview":"18 笔账单核对一致","notification_urgent":false,"notification_report":true,"notification_report_title":"财务助理 · 月度对账"}""",
                        ),
                        cursor = 4,
                        revision = 4,
                    ),
                ),
            )
            repo.retry()
            notifier.awaitReplies(1)
            assertEquals(listOf(ReplyNotice("bot-1", "财务助理 · 月度对账", "18 笔账单核对一致", false)), notifier.replies.toList())

            // Internal receipt (notification_seq=0) and repeated seq=11 do not notify.
            fixture.enqueue(
                json(
                    stateBody(
                        bots = listOf(
                            """{"id":"bot-1","name":"助理","unread_count":2,"notification_seq":0,"notification_title":"财务助理"}""",
                        ),
                        cursor = 5,
                        revision = 5,
                    ),
                ),
            )
            repo.retry()
            await(repo) { it.bots.firstOrNull()?.unreadCount == 2L }
            assertEquals(1, notifier.replies.size)

            // Persist OFF and verify restart keeps OFF for ws-1 while a different workspace ws-2 defaults ON.
            repo.setCliNotificationsEnabled(false)
        } finally {
            repo.close()
        }

        fixture.enqueue(json(resumeBody()))
        fixture.enqueue(json(stateBody(bots = emptyList(), cursor = 6, revision = 6)))
        val restarted = repository(notifier = notifier)
        try {
            restarted.start()
            await(restarted) { it.phase == Repository.Phase.Ready && it.connected }
            assertFalse(restarted.cliNotificationsEnabled.value)
            assertTrue(restarted.isNotificationPreferenceExplicit())
        } finally {
            restarted.close()
        }

        store.saved = store.saved!!.copy(workspaceCoreId = "ws-2", sessionId = "s2")
        fixture.enqueue(json("""{"authenticated":true,"protocol":"native-v1","sessionId":"s2","coreId":"core-1","expiresAt":${System.currentTimeMillis() + 3_600_000}}"""))
        fixture.enqueue(json(stateBody(bots = emptyList(), coreId = "ws-2", cursor = 1, revision = 1)))
        val otherWorkspace = repository(notifier = notifier)
        try {
            otherWorkspace.start()
            await(otherWorkspace) { it.phase == Repository.Phase.Ready && it.connected }
            assertTrue(otherWorkspace.cliNotificationsEnabled.value)
            assertFalse(otherWorkspace.isNotificationPreferenceExplicit())
        } finally {
            otherWorkspace.close()
        }
    }

    @Test
    fun `routine change burst in webview mode coalesces and delivers on trailing edge`() = runBlocking {
        val fetched = CountDownLatch(1)
        val repo = readyRepo(tailDelayMs = 20, snapshotMinIntervalMs = 350, backgroundGraceMs = 60_000)
        try {
            fixture.stateCalls.set(0)
            fixture.onState = { _, _ ->
                fetched.countDown()
                json(stateBody(bots = listOf(bot("bot-1", "Ada v3")), cursor = 3, revision = 3))
            }
            repo.onChangeFrame(LiveFrame.Change(cursor = 2, privacyEpoch = 1, coreId = "ws-1", bootId = "boot-1", reset = false, revision = 2))
            repo.onChangeFrame(LiveFrame.Change(cursor = 3, privacyEpoch = 1, coreId = "ws-1", bootId = "boot-1", reset = false, revision = 3))
            assertTrue(!fetched.await(120, TimeUnit.MILLISECONDS))
            assertEquals("Ada", repo.state.value.bots.firstOrNull()?.name)
            assertTrue(fetched.await(2, TimeUnit.SECONDS))
            await(repo, timeout = 2_000) { it.bots.firstOrNull()?.name == "Ada v3" }
            assertEquals(1, fixture.stateCalls.get())
        } finally {
            repo.close()
        }
    }

    @Test
    fun `change arriving while snapshot is in flight schedules a follow-up fetch`() = runBlocking {
        val clockOffset = AtomicLong(0L)
        val repo = readyRepo(
            clock = { System.currentTimeMillis() + clockOffset.get() },
            tailDelayMs = 10,
            snapshotMinIntervalMs = 150,
            backgroundGraceMs = 60_000,
        )
        val firstStarted = CountDownLatch(1)
        val releaseFirst = CountDownLatch(1)
        val firstReleased = AtomicBoolean(false)
        val secondStarted = CountDownLatch(1)
        try {
            clockOffset.addAndGet(500L)
            fixture.stateCalls.set(0)
            fixture.onState = { call, _ ->
                if (call == 1) {
                    firstStarted.countDown()
                    firstReleased.set(releaseFirst.await(5, TimeUnit.SECONDS))
                    json(stateBody(bots = listOf(bot("bot-1", "v2")), cursor = 2, revision = 2))
                } else {
                    secondStarted.countDown()
                    json(stateBody(bots = listOf(bot("bot-1", "v3")), cursor = 3, revision = 3))
                }
            }
            repo.onChangeFrame(LiveFrame.Change(cursor = 2, privacyEpoch = 1, coreId = "ws-1", bootId = "boot-1", reset = false, revision = 2))
            assertTrue(firstStarted.await(2, TimeUnit.SECONDS))
            repo.onChangeFrame(LiveFrame.Change(cursor = 3, privacyEpoch = 1, coreId = "ws-1", bootId = "boot-1", reset = false, revision = 3))
            releaseFirst.countDown()
            assertTrue(secondStarted.await(2, TimeUnit.SECONDS))
            await(repo, timeout = 2_000) { it.bots.firstOrNull()?.name == "v3" }
            assertTrue(firstReleased.get())
            assertEquals(2, fixture.stateCalls.get())
        } finally {
            releaseFirst.countDown()
            repo.close()
        }
    }

    @Test
    fun `reset frame preempts in-flight generation and ignores stale snapshot`() = runBlocking {
        val clockOffset = AtomicLong(0L)
        val repo = readyRepo(
            clock = { System.currentTimeMillis() + clockOffset.get() },
            tailDelayMs = 10,
            snapshotMinIntervalMs = 10_000,
            backgroundGraceMs = 60_000,
        )
        val oldStarted = CountDownLatch(1)
        val releaseOld = CountDownLatch(1)
        val oldReleased = AtomicBoolean(false)
        val oldFinished = CountDownLatch(1)
        val staleServed = CountDownLatch(1)
        try {
            clockOffset.addAndGet(10_000L)
            fixture.stateCalls.set(0)
            fixture.onState = { call, _ ->
                when (call) {
                    1 -> {
                        oldStarted.countDown()
                        oldReleased.set(releaseOld.await(5, TimeUnit.SECONDS))
                        oldFinished.countDown()
                        json(stateBody(bots = listOf(bot("bot-1", "Old gen")), cursor = 99, revision = 99))
                    }
                    2 -> json(stateBody(bots = listOf(bot("bot-1", "After reset")), cursor = 1, revision = 1))
                    3 -> json(stateBody(bots = listOf(bot("bot-1", "Newer")), cursor = 5, revision = 5))
                    else -> {
                        staleServed.countDown()
                        json(stateBody(bots = listOf(bot("bot-1", "Stale")), cursor = 3, revision = 3))
                    }
                }
            }
            repo.onChangeFrame(LiveFrame.Change(cursor = 2, privacyEpoch = 1, coreId = "ws-1", bootId = "boot-1", reset = false, revision = 2))
            assertTrue(oldStarted.await(2, TimeUnit.SECONDS))

            repo.onChangeFrame(LiveFrame.Change(cursor = 1, privacyEpoch = 1, coreId = "ws-1", bootId = "boot-1", reset = true, revision = 1))
            await(repo, timeout = 2_000) { it.bots.firstOrNull()?.name == "After reset" }

            releaseOld.countDown()
            assertTrue(oldFinished.await(2, TimeUnit.SECONDS))
            assertTrue(oldReleased.get())
            delay(50)
            assertEquals("After reset", repo.state.value.bots.firstOrNull()?.name)

            repo.retry()
            await(repo, timeout = 2_000) { it.bots.firstOrNull()?.name == "Newer" }

            repo.retry()
            assertTrue(staleServed.await(2, TimeUnit.SECONDS))
            delay(50)
            assertEquals("Newer", repo.state.value.bots.firstOrNull()?.name)
        } finally {
            releaseOld.countDown()
            repo.close()
        }
    }

    @Test
    fun `same-version change retries with backoff after snapshot failure`(): Unit = runBlocking {
        val clockOffset = AtomicLong(0L)
        val repo = readyRepo(
            clock = { System.currentTimeMillis() + clockOffset.get() },
            tailDelayMs = 10,
            snapshotMinIntervalMs = 20,
            backgroundGraceMs = 60_000,
        )
        val firstFailed = CountDownLatch(1)
        val secondServed = CountDownLatch(1)
        try {
            clockOffset.addAndGet(100L)
            fixture.stateCalls.set(0)
            fixture.onState = { call, _ ->
                if (call == 1) {
                    firstFailed.countDown()
                    MockResponse().setResponseCode(500).setBody("""{"error":"boom"}""")
                } else {
                    secondServed.countDown()
                    json(stateBody(bots = listOf(bot("bot-1", "Recovered")), cursor = 2, revision = 2))
                }
            }
            repo.onChangeFrame(LiveFrame.Change(cursor = 2, privacyEpoch = 1, coreId = "ws-1", bootId = "boot-1", reset = false, revision = 2))
            assertTrue(firstFailed.await(2, TimeUnit.SECONDS))
            await(repo, timeout = 2_000) { !it.connected }

            // Repeating the same failed version must not permanently suppress recovery.
            repo.onChangeFrame(LiveFrame.Change(cursor = 2, privacyEpoch = 1, coreId = "ws-1", bootId = "boot-1", reset = false, revision = 2))
            assertTrue(secondServed.await(3, TimeUnit.SECONDS))
            await(repo, timeout = 2_000) { it.connected && it.bots.firstOrNull()?.name == "Recovered" }
            Unit
        } finally {
            repo.close()
        }
    }

    @Test
    fun `routine change after urgent reload still obeys throttle interval`() = runBlocking {
        val repo = readyRepo(tailDelayMs = 10, snapshotMinIntervalMs = 450, backgroundGraceMs = 60_000)
        val urgentStarted = CountDownLatch(1)
        val releaseUrgent = CountDownLatch(1)
        val urgentReleased = AtomicBoolean(false)
        val routineServed = CountDownLatch(1)
        try {
            fixture.stateCalls.set(0)
            fixture.onState = { call, _ ->
                if (call == 1) {
                    urgentStarted.countDown()
                    urgentReleased.set(releaseUrgent.await(5, TimeUnit.SECONDS))
                    json(stateBody(bots = listOf(bot("bot-1", "Urgent")), cursor = 2, revision = 2))
                } else {
                    routineServed.countDown()
                    json(stateBody(bots = listOf(bot("bot-1", "Routine")), cursor = 3, revision = 3))
                }
            }
            repo.retry()
            assertTrue(urgentStarted.await(2, TimeUnit.SECONDS))
            repo.onChangeFrame(LiveFrame.Change(cursor = 3, privacyEpoch = 1, coreId = "ws-1", bootId = "boot-1", reset = false, revision = 3))
            releaseUrgent.countDown()
            await(repo, timeout = 2_000) { it.bots.firstOrNull()?.name == "Urgent" }

            assertTrue(!routineServed.await(200, TimeUnit.MILLISECONDS))
            assertTrue(routineServed.await(2, TimeUnit.SECONDS))
            await(repo, timeout = 2_000) { it.bots.firstOrNull()?.name == "Routine" }
            assertTrue(urgentReleased.get())
            assertEquals(2, fixture.stateCalls.get())
        } finally {
            releaseUrgent.countDown()
            repo.close()
        }
    }

    @Test
    fun `returning to foreground flushes pending throttled snapshot immediately`() = runBlocking {
        val flushed = CountDownLatch(1)
        val repo = readyRepo(tailDelayMs = 20, snapshotMinIntervalMs = 5_000, backgroundGraceMs = 60_000)
        try {
            fixture.stateCalls.set(0)
            fixture.onState = { _, _ ->
                flushed.countDown()
                json(stateBody(bots = listOf(bot("bot-1", "Caught up")), cursor = 2, revision = 2))
            }
            repo.onChangeFrame(LiveFrame.Change(cursor = 2, privacyEpoch = 1, coreId = "ws-1", bootId = "boot-1", reset = false, revision = 2))
            repo.setForeground(false)
            assertTrue(!flushed.await(120, TimeUnit.MILLISECONDS))
            repo.setForeground(true)
            assertTrue(flushed.await(2, TimeUnit.SECONDS))
            await(repo, timeout = 2_000) { it.bots.firstOrNull()?.name == "Caught up" }
            assertEquals(1, fixture.stateCalls.get())
        } finally {
            repo.close()
        }
    }

    @Test
    fun `account choice exits and shows Core message on 409, 410 and 401`() = runBlocking {
        val cases = listOf(
            409 to "此邮箱已被其他账号使用",
            410 to "验证已失效，请重新登录",
            401 to "登录事务无效或已过期，请重新登录",
        )
        for ((status, serverMessage) in cases) {
            fixture.enqueue(json(identityBody("""["password","sms"]""")))
            fixture.enqueue(json("""{"transactionId":"tx-s","bindingToken":"bind-s","stepId":"step-s","challenge":"sms_otp"}"""))
            fixture.enqueue(json(choiceBody("phone")))
            val repo = repository()
            try {
                repo.start()
                await(repo) { it.phase == Repository.Phase.Login }
                repo.sendSmsCode(origin(), "13800000000")
                await(repo) { it.sms != null }
                repo.verifySmsCode(origin(), "13800000000", "123456")
                await(repo) { it.choiceProvider == "phone" }

                fixture.enqueue(json("""{"error":"$serverMessage"}""").setResponseCode(status))
                repo.linkAccount("owner@example.test", "secret")
                val ended = await(repo) { it.choiceProvider == null && it.error != null && !it.busy }
                assertEquals(serverMessage, ended.error)
                assertNull(store.saved)
            } finally {
                repo.close()
            }
        }
    }

    @Test
    fun `forgetWorkspace and logout clear account and token and isolate blank-account sessions`() = runBlocking {
        val first = StoredConnection(origin = origin(), publicCoreId = "core-1", account = "", sessionId = "s1", storageEpoch = 0)
        val second = StoredConnection(origin = origin(), publicCoreId = "core-1", account = "", sessionId = "s2", storageEpoch = 0)
        val sameAccountNextEpoch = StoredConnection(origin = origin(), publicCoreId = "core-1", account = "owner@example.test", sessionId = "s1", storageEpoch = 1)
        val sameAccountFirstEpoch = StoredConnection(origin = origin(), publicCoreId = "core-1", account = "owner@example.test", sessionId = "s1", storageEpoch = 0)
        assertTrue(workspaceNamespace(first) != workspaceNamespace(second))
        assertTrue(workspaceNamespace(sameAccountFirstEpoch) != workspaceNamespace(sameAccountNextEpoch))

        val cleared = Collections.synchronizedList(mutableListOf<Pair<List<String>, List<String>>>())
        store.saved = StoredConnection(
            origin = origin(),
            publicCoreId = "core-1",
            account = "owner@example.test",
            token = "token-old",
            sessionId = "s1",
            expiresAt = System.currentTimeMillis() + 3_600_000,
        )
        fixture.enqueue(json(resumeBody()))
        fixture.enqueue(json(stateBody()))
        val repo = repository(onClearWorkspaceData = { namespaces, webOrigins ->
            cleared.add(namespaces to webOrigins)
            true
        })
        try {
            repo.start()
            await(repo) { it.phase == Repository.Phase.Ready }
            val active = requireNotNull(repo.state.value.connection)
            val expectedNamespaces = workspaceCleanupNamespaces(active)
            assertTrue(expectedNamespaces.contains(workspaceNamespace(active)))
            assertTrue(expectedNamespaces.size >= 3)
            repo.forgetWorkspace()
            val after = await(repo) { it.phase == Repository.Phase.Login }
            assertEquals("", after.connection?.account.orEmpty())
            assertEquals("", after.connection?.token.orEmpty())
            assertEquals("", after.connection?.sessionId.orEmpty())
            withTimeout(5_000) { while (cleared.isEmpty()) delay(10) }
            assertEquals(listOf(expectedNamespaces to expectedNamespaces.map(::workspaceWebOrigin)), cleared.toList())
        } finally {
            repo.close()
        }
    }

    private class HoldablePersistDispatcher : CoroutineDispatcher() {
        @Volatile var hold = false
        private val pending = Collections.synchronizedList(mutableListOf<Runnable>())

        override fun dispatch(context: CoroutineContext, block: Runnable) {
            if (hold) pending.add(block) else Dispatchers.IO.dispatch(context, block)
        }

        fun pendingCount(): Int = pending.size

        fun drain(): List<Runnable> = synchronized(pending) { pending.toList().also { pending.clear() } }
    }

    @Test
    fun `delayed workspaceCoreId save after logout or forgetWorkspace never writes back old token`() = runBlocking {
        for (useForget in listOf(false, true)) {
            // Use an isolated store per iteration so iteration 1's bumped storageEpoch never invalidates iteration 2.
            store = FakeStore()
            val persist = HoldablePersistDispatcher()
            val logoutSeen = CountDownLatch(1)
            store.saved = StoredConnection(
                origin = origin(),
                publicCoreId = "core-1",
                account = "owner@example.test",
                token = "token-old",
                sessionId = "s1",
                expiresAt = System.currentTimeMillis() + 3_600_000,
                storageEpoch = store.webStorageEpoch(),
            )
            fixture.onRequest = { request ->
                val path = request.path.orEmpty()
                when {
                    path.startsWith("/api/events") -> MockResponse().setResponseCode(200).setHeader("Content-Type", "text/event-stream").setBody("")
                    path.startsWith("/api/session") -> json(resumeBody())
                    path.startsWith("/api/state") -> {
                        persist.hold = true
                        json(stateBody())
                    }
                    path.startsWith("/api/auth/logout") || path.startsWith("/api/client/logout") -> {
                        logoutSeen.countDown()
                        json("""{"ok":true}""")
                    }
                    else -> null
                }
            }
            val repo = repository(persistDispatcher = persist)
            try {
                repo.start()
                await(repo) { it.phase == Repository.Phase.Ready }
                withTimeout(5_000) { while (persist.pendingCount() < 1) delay(10) }
                if (useForget) repo.forgetWorkspace() else repo.logout()
                await(repo) { it.phase == Repository.Phase.Login }
                if (!useForget) assertTrue(logoutSeen.await(5, TimeUnit.SECONDS))
                assertNull(store.saved)

                val delayedWrites = persist.drain()
                assertTrue(delayedWrites.isNotEmpty())
                delayedWrites.forEach { it.run() }
                assertNull(store.saved)
            } finally {
                fixture.onRequest = null
                repo.close()
            }
        }
    }

    @Test
    fun `delayed workspaceCoreId save never overwrites a newer account login`() = runBlocking {
        val persist = HoldablePersistDispatcher()
        val logoutSeen = CountDownLatch(1)
        val firstStateSeen = AtomicInteger(0)
        store.saved = StoredConnection(
            origin = origin(),
            publicCoreId = "core-1",
            account = "first@example.test",
            token = "token-old",
            sessionId = "s1",
            expiresAt = System.currentTimeMillis() + 3_600_000,
        )
        fixture.onRequest = { request ->
            val path = request.path.orEmpty()
            when {
                path.startsWith("/api/events") -> MockResponse().setResponseCode(200).setHeader("Content-Type", "text/event-stream").setBody("")
                path.startsWith("/api/session") -> json(resumeBody())
                path.startsWith("/api/state") -> {
                    if (firstStateSeen.incrementAndGet() == 1) persist.hold = true
                    json(stateBody())
                }
                path.startsWith("/api/auth/logout") || path.startsWith("/api/client/logout") -> {
                    logoutSeen.countDown()
                    json("""{"ok":true}""")
                }
                path.startsWith("/api/client/identity") -> json(identityBody())
                path.startsWith("/api/auth/start") -> json("""{"transactionId":"tx-2","bindingToken":"bind-2","stepId":"step-2","challenge":"password","expiresAt":0}""")
                path.startsWith("/api/auth/respond") -> json("""{"token":"token-new","sessionId":"s2","coreId":"core-1","expiresAt":${System.currentTimeMillis() + 3_600_000},"protocol":"native-v1","version":1}""")
                else -> null
            }
        }
        val repo = repository(persistDispatcher = persist)
        try {
            repo.start()
            await(repo) { it.phase == Repository.Phase.Ready }
            withTimeout(5_000) { while (persist.pendingCount() < 1) delay(10) }
            val staleWrites = persist.drain()
            persist.hold = false
            repo.logout()
            await(repo) { it.phase == Repository.Phase.Login }
            assertTrue(logoutSeen.await(5, TimeUnit.SECONDS))

            repo.login(origin(), "second@example.test", "secret")
            await(repo) { it.phase == Repository.Phase.Ready && it.connection?.sessionId == "s2" }

            staleWrites.forEach { it.run() }
            assertEquals("token-new", store.saved?.token)
            assertEquals("s2", store.saved?.sessionId)
        } finally {
            fixture.onRequest = null
            repo.close()
        }
    }

    @Test
    fun `stale 401 from previous account never expires newer account`() = runBlocking {
        val staleStateEntered = CountDownLatch(1)
        val releaseStale401 = CountDownLatch(1)
        val staleReleased = AtomicBoolean(false)
        val stale401Ignored = CountDownLatch(1)
        val logoutSeen = CountDownLatch(1)
        val cleared = Collections.synchronizedList(mutableListOf<List<String>>())
        store.saved = StoredConnection(
            origin = origin(),
            publicCoreId = "core-1",
            account = "first@example.test",
            token = "token-old",
            sessionId = "s1",
            expiresAt = System.currentTimeMillis() + 3_600_000,
        )
        fixture.onRequest = { request ->
            val path = request.path.orEmpty()
            val auth = request.getHeader("Authorization").orEmpty()
            when {
                path.startsWith("/api/events") -> MockResponse().setResponseCode(200).setHeader("Content-Type", "text/event-stream").setBody("")
                path.startsWith("/api/session") -> json(resumeBody())
                path.startsWith("/api/state") && auth == "Bearer token-old" -> {
                    staleStateEntered.countDown()
                    staleReleased.set(releaseStale401.await(5, TimeUnit.SECONDS))
                    json("""{"error":"登录已过期"}""").setResponseCode(401)
                }
                path.startsWith("/api/state") -> json(stateBody())
                path.startsWith("/api/auth/logout") || path.startsWith("/api/client/logout") -> {
                    logoutSeen.countDown()
                    json("""{"ok":true}""")
                }
                path.startsWith("/api/client/identity") -> json(identityBody())
                path.startsWith("/api/auth/start") -> json("""{"transactionId":"tx-2","bindingToken":"bind-2","stepId":"step-2","challenge":"password","expiresAt":0}""")
                path.startsWith("/api/auth/respond") -> json("""{"token":"token-new","sessionId":"s2","coreId":"core-1","expiresAt":${System.currentTimeMillis() + 3_600_000},"protocol":"native-v1","version":1}""")
                else -> null
            }
        }
        val repo = repository(
            onClearWorkspaceData = { namespaces, _ ->
                cleared.add(namespaces)
                true
            },
            onStaleExpireIgnored = { stale401Ignored.countDown() },
        )
        try {
            repo.start()
            assertTrue(staleStateEntered.await(5, TimeUnit.SECONDS))
            repo.logout()
            await(repo) { it.phase == Repository.Phase.Login }
            assertTrue(logoutSeen.await(5, TimeUnit.SECONDS))
            withTimeout(5_000) { while (cleared.isEmpty()) delay(10) }
            val cleanupsBeforeNewLogin = cleared.size

            repo.login(origin(), "second@example.test", "secret")
            await(repo) { it.phase == Repository.Phase.Ready && it.connection?.sessionId == "s2" }

            releaseStale401.countDown()
            assertTrue(stale401Ignored.await(5, TimeUnit.SECONDS))
            assertTrue(staleReleased.get())
            assertEquals(Repository.Phase.Ready, repo.state.value.phase)
            assertEquals("s2", repo.state.value.connection?.sessionId)
            assertEquals("token-new", store.saved?.token)
            assertEquals(cleanupsBeforeNewLogin, cleared.size)
        } finally {
            releaseStale401.countDown()
            fixture.onRequest = null
            repo.close()
        }
    }

    @Test
    fun `snapshot commit racing with token refresh preserves rotated token`() = runBlocking {
        val baseNow = System.currentTimeMillis()
        val clockNow = AtomicLong(baseNow)
        val initialExpiry = baseNow + 60 * 60_000L
        val refreshedExpiry = baseNow + 180 * 60_000L
        val secondStateEntered = CountDownLatch(1)
        val releaseSecondState = CountDownLatch(1)
        val refreshSawState = AtomicBoolean(false)
        val stateReleased = AtomicBoolean(false)
        val stateCall = AtomicInteger(0)
        store.saved = StoredConnection(
            origin = origin(),
            publicCoreId = "core-1",
            workspaceCoreId = "ws-1",
            account = "owner@example.test",
            token = "token-old",
            sessionId = "s1",
            expiresAt = initialExpiry,
        )
        fixture.onRequest = { request ->
            val path = request.path.orEmpty()
            when {
                path.startsWith("/api/events") -> MockResponse().setResponseCode(200).setHeader("Content-Type", "text/event-stream").setBody("")
                path.startsWith("/api/session") -> json("""{"authenticated":true,"protocol":"native-v1","sessionId":"s1","coreId":"core-1","expiresAt":$initialExpiry}""")
                path.startsWith("/api/auth/refresh") -> {
                    refreshSawState.set(secondStateEntered.await(5, TimeUnit.SECONDS))
                    json("""{"token":"token-rotated","sessionId":"s1","coreId":"core-1","expiresAt":$refreshedExpiry,"protocol":"native-v1","version":1}""")
                }
                path.startsWith("/api/state") -> {
                    if (stateCall.incrementAndGet() == 1) {
                        json(stateBody(coreId = "ws-1"))
                    } else {
                        secondStateEntered.countDown()
                        stateReleased.set(releaseSecondState.await(5, TimeUnit.SECONDS))
                        json(stateBody(cursor = 2, coreId = "ws-2"))
                    }
                }
                else -> null
            }
        }
        val repo = repository(clock = { clockNow.get() }, tickMs = 20)
        try {
            repo.start()
            await(repo) { it.phase == Repository.Phase.Ready && it.connected }
            repo.retry()
            assertTrue(secondStateEntered.await(5, TimeUnit.SECONDS))
            // Advance clock into the refresh lead window only after the second /api/state is in flight.
            clockNow.set(baseNow + 55 * 60_000L)
            await(repo) { it.connection?.token == "token-rotated" }

            releaseSecondState.countDown()
            await(repo) { it.connection?.workspaceCoreId == "ws-2" }
            withTimeout(5_000) { while (store.saved?.workspaceCoreId != "ws-2") delay(10) }
            assertTrue(refreshSawState.get())
            assertTrue(stateReleased.get())
            assertEquals("token-rotated", repo.state.value.connection?.token)
            assertEquals("token-rotated", store.saved?.token)
        } finally {
            secondStateEntered.countDown()
            releaseSecondState.countDown()
            fixture.onRequest = null
            repo.close()
        }
    }

    @Test
    fun `old stream revoked before token refresh completes never logs out rotated session`() = runBlocking {
        val baseNow = System.currentTimeMillis()
        val clockNow = AtomicLong(baseNow)
        val initialExpiry = baseNow + 60 * 60_000L
        val refreshedExpiry = baseNow + 180 * 60_000L
        val oldStreamConnected = CountDownLatch(1)
        val refreshEntered = CountDownLatch(1)
        val releaseRefresh = CountDownLatch(1)
        val newStreamConnected = CountDownLatch(1)
        val staleRevokedIgnored = CountDownLatch(1)
        val releaseRefreshOk = AtomicBoolean(false)
        store.saved = StoredConnection(
            origin = origin(),
            publicCoreId = "core-1",
            workspaceCoreId = "ws-1",
            account = "owner@example.test",
            token = "token-old",
            sessionId = "s1",
            expiresAt = initialExpiry,
        )
        fixture.onRequest = { request ->
            val path = request.path.orEmpty()
            val auth = request.getHeader("Authorization").orEmpty()
            when {
                path.startsWith("/api/session") -> json("""{"authenticated":true,"protocol":"native-v1","sessionId":"s1","coreId":"core-1","expiresAt":$initialExpiry}""")
                path.startsWith("/api/state") -> json(stateBody(coreId = "ws-1"))
                path.startsWith("/api/events") && auth == "Bearer token-old" -> {
                    oldStreamConnected.countDown()
                    MockResponse().setResponseCode(200).setHeader("Content-Type", "text/event-stream").setBody("")
                }
                path.startsWith("/api/events") && auth == "Bearer token-rotated" -> {
                    newStreamConnected.countDown()
                    MockResponse().setResponseCode(200).setHeader("Content-Type", "text/event-stream").setBody("")
                }
                path.startsWith("/api/auth/refresh") -> {
                    refreshEntered.countDown()
                    releaseRefreshOk.set(releaseRefresh.await(5, TimeUnit.SECONDS))
                    json("""{"token":"token-rotated","sessionId":"s1","coreId":"core-1","expiresAt":$refreshedExpiry,"protocol":"native-v1","version":1}""")
                }
                else -> null
            }
        }
        val repo = repository(
            clock = { clockNow.get() },
            tickMs = 20,
            onStaleExpireIgnored = { staleRevokedIgnored.countDown() },
        )
        try {
            repo.start()
            assertTrue(oldStreamConnected.await(5, TimeUnit.SECONDS))
            val oldHandle = requireNotNull(repo.captureStreamHandleForTest())
            // Move clock inside the refresh lead window only after capturing the pre-refresh stream handle.
            clockNow.set(baseNow + 55 * 60_000L)
            assertTrue(refreshEntered.await(5, TimeUnit.SECONDS))

            // Old SSE stream delivers revoked BEFORE refresh finishes saving the new token.
            assertFalse(repo.deliverStreamRevokedForTest(oldHandle))
            assertTrue(staleRevokedIgnored.await(5, TimeUnit.SECONDS))
            assertEquals(Repository.Phase.Ready, repo.state.value.phase)

            releaseRefresh.countDown()
            await(repo) { it.connection?.token == "token-rotated" }
            assertTrue(newStreamConnected.await(5, TimeUnit.SECONDS))
            assertTrue(releaseRefreshOk.get())
            assertEquals(Repository.Phase.Ready, repo.state.value.phase)
            assertEquals("token-rotated", store.saved?.token)
        } finally {
            releaseRefresh.countDown()
            fixture.onRequest = null
            repo.close()
        }
    }

    @Test
    fun `late old stream revoked after token refresh completes is ignored while new stream revoked expires session`() = runBlocking {
        val baseNow = System.currentTimeMillis()
        val clockNow = AtomicLong(baseNow)
        val initialExpiry = baseNow + 60 * 60_000L
        val refreshedExpiry = baseNow + 180 * 60_000L
        val oldStreamConnected = CountDownLatch(1)
        val newStreamConnected = CountDownLatch(1)
        val releaseNewStreamRevoked = CountDownLatch(1)
        val staleRevokedIgnored = CountDownLatch(1)
        val newRevokeReleased = AtomicBoolean(false)
        store.saved = StoredConnection(
            origin = origin(),
            publicCoreId = "core-1",
            workspaceCoreId = "ws-1",
            account = "owner@example.test",
            token = "token-old",
            sessionId = "s1",
            expiresAt = initialExpiry,
        )
        fixture.onRequest = { request ->
            val path = request.path.orEmpty()
            val auth = request.getHeader("Authorization").orEmpty()
            when {
                path.startsWith("/api/session") -> json("""{"authenticated":true,"protocol":"native-v1","sessionId":"s1","coreId":"core-1","expiresAt":$initialExpiry}""")
                path.startsWith("/api/state") -> json(stateBody(coreId = "ws-1"))
                path.startsWith("/api/events") && auth == "Bearer token-old" -> {
                    oldStreamConnected.countDown()
                    MockResponse().setResponseCode(200).setHeader("Content-Type", "text/event-stream").setBody("")
                }
                path.startsWith("/api/events") && auth == "Bearer token-rotated" -> {
                    newStreamConnected.countDown()
                    newRevokeReleased.set(releaseNewStreamRevoked.await(5, TimeUnit.SECONDS))
                    MockResponse().setResponseCode(200).setHeader("Content-Type", "text/event-stream")
                        .setBody("event: revoked\ndata: {}\n\n")
                }
                path.startsWith("/api/auth/refresh") -> {
                    json("""{"token":"token-rotated","sessionId":"s1","coreId":"core-1","expiresAt":$refreshedExpiry,"protocol":"native-v1","version":1}""")
                }
                else -> null
            }
        }
        val repo = repository(
            clock = { clockNow.get() },
            tickMs = 20,
            onStaleExpireIgnored = { staleRevokedIgnored.countDown() },
        )
        try {
            repo.start()
            assertTrue(oldStreamConnected.await(5, TimeUnit.SECONDS))
            val oldHandle = requireNotNull(repo.captureStreamHandleForTest())
            clockNow.set(baseNow + 55 * 60_000L)
            await(repo) { it.connection?.token == "token-rotated" }
            assertTrue(newStreamConnected.await(5, TimeUnit.SECONDS))

            // Late revoked frame from the pre-refresh stream is rejected by expectedGeneration & expectedToken.
            assertFalse(repo.deliverStreamRevokedForTest(oldHandle))
            assertTrue(staleRevokedIgnored.await(5, TimeUnit.SECONDS))
            assertEquals(Repository.Phase.Ready, repo.state.value.phase)
            assertEquals("token-rotated", repo.state.value.connection?.token)
            assertEquals("token-rotated", store.saved?.token)

            // Genuine revoked frame on the new rotated stream expires the session.
            releaseNewStreamRevoked.countDown()
            await(repo) { it.phase == Repository.Phase.Login }
            assertTrue(newRevokeReleased.get())
            assertNull(store.saved)
        } finally {
            releaseNewStreamRevoked.countDown()
            fixture.onRequest = null
            repo.close()
        }
    }

    @Test
    fun `failed workspace cleanup blocks new login until retry succeeds and isolates storageEpoch`() = runBlocking {
        val cleanupCalls = AtomicInteger(0)
        val logoutSeen = CountDownLatch(1)
        store.saved = StoredConnection(
            origin = origin(),
            publicCoreId = "core-1",
            account = "owner@example.test",
            token = "token-old",
            sessionId = "s1",
            expiresAt = System.currentTimeMillis() + 3_600_000,
        )
        fixture.onRequest = { request ->
            val path = request.path.orEmpty()
            when {
                path.startsWith("/api/events") -> MockResponse().setResponseCode(200).setHeader("Content-Type", "text/event-stream").setBody("")
                path.startsWith("/api/session") -> json(resumeBody())
                path.startsWith("/api/state") -> json(stateBody())
                path.startsWith("/api/auth/logout") || path.startsWith("/api/client/logout") -> {
                    logoutSeen.countDown()
                    json("""{"ok":true}""")
                }
                path.startsWith("/api/client/identity") -> json(identityBody())
                path.startsWith("/api/auth/start") -> json("""{"transactionId":"tx-r","bindingToken":"bind-r","stepId":"step-r","challenge":"password","expiresAt":0}""")
                path.startsWith("/api/auth/respond") -> json("""{"token":"token-new","sessionId":"s2","coreId":"core-1","expiresAt":${System.currentTimeMillis() + 3_600_000},"protocol":"native-v1","version":1}""")
                else -> null
            }
        }
        val repo = repository(onClearWorkspaceData = { _, _ -> cleanupCalls.incrementAndGet() >= 3 })
        try {
            repo.start()
            await(repo) { it.phase == Repository.Phase.Ready }
            val firstNamespace = workspaceNamespace(requireNotNull(repo.state.value.connection))
            repo.logout()
            await(repo) { it.phase == Repository.Phase.Login }
            assertTrue(logoutSeen.await(5, TimeUnit.SECONDS))

            repo.login(origin(), "owner@example.test", "secret")
            val blocked = await(repo) { !it.busy && it.error?.contains("超时") == true }
            assertEquals(Repository.Phase.Login, blocked.phase)
            assertTrue(blocked.error!!.contains("超时"))
            assertNull(store.saved)

            repo.login(origin(), "owner@example.test", "secret")
            val ready = await(repo) { it.phase == Repository.Phase.Ready }
            val nextConnection = requireNotNull(ready.connection)
            assertTrue(nextConnection.storageEpoch >= 1L)
            assertTrue(workspaceNamespace(nextConnection) != firstNamespace)
            assertEquals("token-new", store.saved?.token)
        } finally {
            fixture.onRequest = null
            repo.close()
        }
    }

    @Test
    fun `transient bootstrap failure preserves credentials and local data and recovers on retry`() = runBlocking {
        val cleared = Collections.synchronizedList(mutableListOf<List<String>>())
        val sessionAttempt = AtomicInteger(0)
        store.saved = StoredConnection(
            origin = origin(),
            publicCoreId = "core-1",
            account = "owner@example.test",
            token = "token-old",
            sessionId = "s1",
            expiresAt = System.currentTimeMillis() + 3_600_000,
        )
        fixture.onRequest = { request ->
            val path = request.path.orEmpty()
            when {
                path.startsWith("/api/events") -> MockResponse().setResponseCode(200).setHeader("Content-Type", "text/event-stream").setBody("")
                path.startsWith("/api/session") -> {
                    if (sessionAttempt.incrementAndGet() == 1) {
                        json("""{"error":"服务暂时不可用"}""").setResponseCode(503)
                    } else {
                        json(resumeBody())
                    }
                }
                path.startsWith("/api/state") -> json(stateBody())
                else -> null
            }
        }
        val repo = repository(onClearWorkspaceData = { namespaces, _ ->
            cleared.add(namespaces)
            true
        })
        try {
            repo.start()
            val waiting = await(repo) { it.phase == Repository.Phase.Starting && it.error != null }
            assertEquals("token-old", store.saved?.token)
            assertTrue(cleared.isEmpty())
            assertNotNull(waiting.connection)

            repo.retry()
            val ready = await(repo) { it.phase == Repository.Phase.Ready }
            assertEquals("s1", ready.connection?.sessionId)
            assertTrue(cleared.isEmpty())
        } finally {
            fixture.onRequest = null
            repo.close()
        }
    }

    @Test
    fun `expired 401 session triggers workspace cleanup and browser poll retries transient 429`() = runBlocking {
        val cleared = Collections.synchronizedList(mutableListOf<List<String>>())
        store.saved = StoredConnection(
            origin = origin(),
            publicCoreId = "core-1",
            account = "owner@example.test",
            token = "token-old",
            sessionId = "s1",
            expiresAt = System.currentTimeMillis() + 3_600_000,
        )
        fixture.enqueue(json(resumeBody()))
        fixture.enqueue(json("""{"error":"登录已过期"}""").setResponseCode(401))
        val repo = repository(onClearWorkspaceData = { namespaces, _ ->
            cleared.add(namespaces)
            true
        })
        try {
            repo.start()
            await(repo) { it.phase == Repository.Phase.Login }
            withTimeout(5_000) { while (cleared.isEmpty()) delay(10) }
            assertTrue(cleared.first().isNotEmpty())

            fixture.enqueue(json(identityBody("""["browser:google"]""")))
            fixture.enqueue(json(browserStartBody()))
            fixture.enqueue(json("""{"error":"请求太频繁，请稍后再试"}""").setResponseCode(429))
            fixture.enqueue(json(sessionBody()))
            fixture.enqueue(json(stateBody()))
            repo.startBrowserLogin(origin(), "google")
            await(repo) { it.browserLogin == "google" }
            repo.wakeBrowserLogin()
            val ready = await(repo, timeout = 10_000) { it.phase == Repository.Phase.Ready }
            assertEquals("token-1", ready.connection?.token)
        } finally {
            repo.close()
        }
    }

    @Test
    fun `non-refresh snapshot 401 during in-flight token refresh waits for rotation and keeps session`() = runBlocking {
        val baseNow = System.currentTimeMillis()
        val clockNow = AtomicLong(baseNow)
        val initialExpiry = baseNow + 60 * 60_000L
        val refreshedExpiry = baseNow + 180 * 60_000L
        val oldStateEntered = CountDownLatch(1)
        val oldStateReturned401 = CountDownLatch(1)
        val refreshEntered = CountDownLatch(1)
        val releaseRefresh = CountDownLatch(1)
        val rotatedStateServed = CountDownLatch(1)
        val stale401Ignored = CountDownLatch(1)
        val sawRefreshBefore401 = AtomicBoolean(false)
        val refreshReleasedOk = AtomicBoolean(false)
        val oldStateCalls = AtomicInteger(0)
        store.saved = StoredConnection(
            origin = origin(),
            publicCoreId = "core-1",
            workspaceCoreId = "ws-1",
            account = "owner@example.test",
            token = "token-old",
            sessionId = "s1",
            expiresAt = initialExpiry,
        )
        fixture.onRequest = { request ->
            val path = request.path.orEmpty()
            val auth = request.getHeader("Authorization").orEmpty()
            when {
                path.startsWith("/api/events") -> MockResponse().setResponseCode(200).setHeader("Content-Type", "text/event-stream").setBody("")
                path.startsWith("/api/session") -> json("""{"authenticated":true,"protocol":"native-v1","sessionId":"s1","coreId":"core-1","expiresAt":$initialExpiry}""")
                path.startsWith("/api/auth/refresh") -> {
                    refreshEntered.countDown()
                    refreshReleasedOk.set(releaseRefresh.await(5, TimeUnit.SECONDS))
                    json("""{"token":"token-rotated","sessionId":"s1","coreId":"core-1","expiresAt":$refreshedExpiry,"protocol":"native-v1","version":1}""")
                }
                path.startsWith("/api/state") && auth == "Bearer token-old" -> {
                    if (oldStateCalls.incrementAndGet() == 1) {
                        json(stateBody(coreId = "ws-1"))
                    } else {
                        oldStateEntered.countDown()
                        sawRefreshBefore401.set(refreshEntered.await(5, TimeUnit.SECONDS))
                        oldStateReturned401.countDown()
                        json("""{"error":"登录已过期"}""").setResponseCode(401)
                    }
                }
                path.startsWith("/api/state") && auth == "Bearer token-rotated" -> {
                    rotatedStateServed.countDown()
                    json(stateBody(cursor = 2, coreId = "ws-1"))
                }
                else -> null
            }
        }
        val repo = repository(
            clock = { clockNow.get() },
            tickMs = 20,
            onStaleExpireIgnored = { stale401Ignored.countDown() },
        )
        try {
            repo.start()
            await(repo) { it.phase == Repository.Phase.Ready && it.connected }

            // Start a normal snapshot request using token-old, then trigger refresh while it is in flight.
            repo.retry()
            assertTrue(oldStateEntered.await(5, TimeUnit.SECONDS))
            clockNow.set(baseNow + 55 * 60_000L)
            assertTrue(refreshEntered.await(5, TimeUnit.SECONDS))
            assertTrue(oldStateReturned401.await(5, TimeUnit.SECONDS))
            assertTrue(repo.isRefreshInFlight())
            assertEquals(Repository.Phase.Ready, repo.state.value.phase)

            releaseRefresh.countDown()
            assertTrue(stale401Ignored.await(5, TimeUnit.SECONDS))
            await(repo) { it.connection?.token == "token-rotated" }
            assertTrue(rotatedStateServed.await(5, TimeUnit.SECONDS))
            assertTrue(sawRefreshBefore401.get())
            assertTrue(refreshReleasedOk.get())
            assertEquals(Repository.Phase.Ready, repo.state.value.phase)
            assertEquals("token-rotated", store.saved?.token)
        } finally {
            releaseRefresh.countDown()
            fixture.onRequest = null
            repo.close()
        }
    }

    @Test
    fun `failed teardown or cleanup persists pendingCleanupNamespaces across process restart until retry succeeds`() = runBlocking {
        val firstRunCleanups = Collections.synchronizedList(mutableListOf<List<String>>())
        val logoutSeen = CountDownLatch(1)
        val initialConnection = StoredConnection(
            origin = origin(),
            publicCoreId = "core-1",
            account = "owner@example.test",
            token = "token-old",
            sessionId = "s1",
            expiresAt = System.currentTimeMillis() + 3_600_000,
        )
        store.saved = initialConnection
        fixture.onRequest = { request ->
            val path = request.path.orEmpty()
            when {
                path.startsWith("/api/events") -> MockResponse().setResponseCode(200).setHeader("Content-Type", "text/event-stream").setBody("")
                path.startsWith("/api/session") -> json(resumeBody())
                path.startsWith("/api/state") -> json(stateBody())
                path.startsWith("/api/auth/logout") || path.startsWith("/api/client/logout") -> {
                    logoutSeen.countDown()
                    json("""{"ok":true}""")
                }
                path.startsWith("/api/client/identity") -> json(identityBody())
                path.startsWith("/api/auth/start") -> json("""{"transactionId":"tx-r2","bindingToken":"bind-r2","stepId":"step-r2","challenge":"password","expiresAt":0}""")
                path.startsWith("/api/auth/respond") -> json("""{"token":"token-new","sessionId":"s2","coreId":"core-1","expiresAt":${System.currentTimeMillis() + 3_600_000},"protocol":"native-v1","version":1}""")
                else -> null
            }
        }
        val expectedNamespace = workspaceNamespace(initialConnection)
        val repo1 = repository(
            onClearWorkspaceData = { namespaces, _ ->
                firstRunCleanups.add(namespaces)
                true
            },
        )
        var repo2: Repository? = null
        try {
            repo1.start()
            await(repo1) { it.phase == Repository.Phase.Ready }
            val teardownRan = CountDownLatch(1)
            // Teardown returning false must prevent cleanup completion even when onClearWorkspaceData returns true.
            repo1.registerActiveWorkspace {
                teardownRan.countDown()
                false
            }
            repo1.logout()
            // Store is cleared and pending cleanup namespaces are persisted BEFORE Phase.Login is published.
            await(repo1) { it.phase == Repository.Phase.Login }
            assertNull(store.saved)
            assertTrue(expectedNamespace in store.loadPendingCleanupNamespaces())
            assertTrue(logoutSeen.await(5, TimeUnit.SECONDS))
            assertTrue(teardownRan.await(5, TimeUnit.SECONDS))
            withTimeout(5_000) { while (firstRunCleanups.isEmpty()) delay(10) }
            assertTrue(expectedNamespace in store.loadPendingCleanupNamespaces())
            repo1.close()

            // Simulate cold-start restart with a fresh Repository sharing the persisted ConnectionStore.
            val allowRestartCleanup = AtomicBoolean(false)
            val restartCleanups = Collections.synchronizedList(mutableListOf<List<String>>())
            repo2 = repository(
                onClearWorkspaceData = { namespaces, _ ->
                    restartCleanups.add(namespaces)
                    allowRestartCleanup.get()
                },
            )
            repo2.start()
            val afterColdStart = await(repo2) { it.phase == Repository.Phase.Login && it.error != null }
            assertEquals(Repository.Phase.Login, afterColdStart.phase)
            assertTrue(restartCleanups.isNotEmpty())
            assertTrue(expectedNamespace in restartCleanups.first())
            assertTrue(expectedNamespace in store.loadPendingCleanupNamespaces())

            // Login attempt while cleanup still fails must refuse Ready and avoid persisting credentials.
            repo2.login(origin(), "second@example.test", "secret")
            val blocked = await(repo2) { !it.busy && it.error?.contains("超时") == true }
            assertEquals(Repository.Phase.Login, blocked.phase)
            assertNull(store.saved)
            assertTrue(expectedNamespace in store.loadPendingCleanupNamespaces())

            // Once cleanup succeeds, persisted pending namespaces clear and login enters Ready.
            allowRestartCleanup.set(true)
            repo2.login(origin(), "second@example.test", "secret")
            val ready = await(repo2) { it.phase == Repository.Phase.Ready }
            assertTrue(store.loadPendingCleanupNamespaces().isEmpty())
            assertEquals("token-new", ready.connection?.token)
            assertEquals("token-new", store.saved?.token)
        } finally {
            fixture.onRequest = null
            repo1.close()
            repo2?.close()
        }
    }

    @Test
    fun `bridge SSE stream and auth status proxy suppress pre-rotation revoked and 401 during token refresh`() = runBlocking {
        val baseNow = System.currentTimeMillis()
        val clockNow = AtomicLong(baseNow)
        val initialExpiry = baseNow + 60 * 60_000L
        val refreshedExpiry = baseNow + 180 * 60_000L
        val bridgeOldStreamConnected = CountDownLatch(1)
        val releaseBridgeOldRevoked = CountDownLatch(1)
        val refreshEntered = CountDownLatch(1)
        val releaseRefresh = CountDownLatch(1)
        val bridgeRevokedReleasedOk = AtomicBoolean(false)
        val refreshReleasedOk = AtomicBoolean(false)
        val beforeRefreshHookCalled = CountDownLatch(1)
        val afterRefreshHookCalled = CountDownLatch(1)
        val statusOldEntered = CountDownLatch(1)
        val statusOldReturnedUnauth = AtomicBoolean(false)
        store.saved = StoredConnection(
            origin = origin(),
            publicCoreId = "core-1",
            workspaceCoreId = "ws-1",
            account = "owner@example.test",
            token = "token-old",
            sessionId = "s1",
            expiresAt = initialExpiry,
        )
        fixture.onRequest = { request ->
            val path = request.path.orEmpty()
            val auth = request.getHeader("Authorization").orEmpty()
            when {
                path.startsWith("/api/session") -> json("""{"authenticated":true,"protocol":"native-v1","sessionId":"s1","coreId":"core-1","expiresAt":$initialExpiry}""")
                path.startsWith("/api/state") -> json(stateBody(coreId = "ws-1"))
                path == "/api/events?bridge=1" && auth == "Bearer token-old" -> {
                    bridgeOldStreamConnected.countDown()
                    bridgeRevokedReleasedOk.set(releaseBridgeOldRevoked.await(5, TimeUnit.SECONDS))
                    MockResponse().setResponseCode(200)
                        .setHeader("Content-Type", "text/event-stream")
                        .setBody("event: revoked\ndata: {}\n\n")
                }
                path.startsWith("/api/events") -> {
                    MockResponse().setResponseCode(200).setHeader("Content-Type", "text/event-stream").setBody("")
                }
                path.startsWith("/api/auth/refresh") -> {
                    refreshEntered.countDown()
                    refreshReleasedOk.set(releaseRefresh.await(5, TimeUnit.SECONDS))
                    json("""{"token":"token-rotated","sessionId":"s1","coreId":"core-1","expiresAt":$refreshedExpiry,"protocol":"native-v1","version":1}""")
                }
                path == "/api/auth/status" && auth == "Bearer token-old" -> {
                    statusOldEntered.countDown()
                    statusOldReturnedUnauth.set(refreshEntered.await(5, TimeUnit.SECONDS))
                    json("""{"authenticated":false}""")
                }
                path == "/api/auth/status" && auth == "Bearer token-rotated" -> {
                    json("""{"authenticated":true,"sessionId":"s1"}""")
                }
                else -> null
            }
        }
        val repo = repository(clock = { clockNow.get() }, tickMs = 20)
        val unregisterHooks = repo.registerBridgeStreamHooks(
            onBeforeRefresh = { beforeRefreshHookCalled.countDown() },
            onAfterRefresh = { afterRefreshHookCalled.countDown() },
        )
        try {
            repo.start()
            await(repo) { it.phase == Repository.Phase.Ready && it.connected }
            val readyConnection = requireNotNull(repo.state.value.connection)
            val preRefreshSnap = requireNotNull(repo.currentSessionSnapshot())

            // Open a real bridge SSE stream and an in-flight /api/auth/status proxy call on token-old.
            val (bridgeSnap, bridgeFlow) = requireNotNull(
                repo.openBridgeEvents(
                    cursor = null,
                    query = "?bridge=1",
                    expectedSessionId = readyConnection.sessionId,
                    expectedStorageEpoch = readyConnection.storageEpoch,
                ),
            )
            val bridgeAction = CompletableDeferred<Repository.BridgeInterruptionAction>()
            val bridgeCollector = scope.launch {
                var sawRevoked = false
                bridgeFlow.collect { frame ->
                    if (frame is LiveFrame.Revoked) sawRevoked = true
                }
                if (sawRevoked) {
                    bridgeAction.complete(repo.resolveBridgeStreamInterruption(bridgeSnap, revoked = true))
                }
            }
            assertTrue(bridgeOldStreamConnected.await(5, TimeUnit.SECONDS))

            val transport = repo.workspaceTransport()
            val statusResult = CompletableDeferred<Pair<Repository.SessionSnapshot?, WorkspaceTransport.Reply>>()
            val statusJob = scope.launch(Dispatchers.IO) {
                val res = repo.executeBridgeRequestWithRefreshRetry(
                    method = "GET",
                    shouldRetry = { reply ->
                        reply.status == 401 || (reply.status == 200 && reply.body.toString(Charsets.UTF_8).contains("\"authenticated\":false"))
                    },
                ) {
                    transport.request("/api/auth/status", "GET", "")
                }
                statusResult.complete(res)
            }
            assertTrue(statusOldEntered.await(5, TimeUnit.SECONDS))

            // Enter token refresh window: bridge hook fires, real SSE stream delivers revoked,
            // and old-token /api/auth/status returns authenticated=false.
            clockNow.set(baseNow + 55 * 60_000L)
            assertTrue(beforeRefreshHookCalled.await(5, TimeUnit.SECONDS))
            assertTrue(refreshEntered.await(5, TimeUnit.SECONDS))
            releaseBridgeOldRevoked.countDown()

            releaseRefresh.countDown()
            assertTrue(afterRefreshHookCalled.await(5, TimeUnit.SECONDS))
            await(repo) { it.connection?.token == "token-rotated" }

            assertEquals(Repository.BridgeInterruptionAction.RECONNECT_IMMEDIATELY, withTimeout(5_000) { bridgeAction.await() })
            val (finalSnap, finalReply) = withTimeout(5_000) { statusResult.await() }
            assertEquals("token-rotated", finalSnap?.token)
            assertEquals(200, finalReply.status)
            assertTrue(finalReply.body.toString(Charsets.UTF_8).contains("\"authenticated\":true"))
            assertFalse(
                repo.forgetWorkspace(
                    expectedSessionId = readyConnection.sessionId,
                    expectedStorageEpoch = readyConnection.storageEpoch,
                    expectedGeneration = preRefreshSnap.persistenceGeneration,
                ),
            )
            assertTrue(bridgeRevokedReleasedOk.get())
            assertTrue(refreshReleasedOk.get())
            assertTrue(statusOldReturnedUnauth.get())
            assertEquals(Repository.Phase.Ready, repo.state.value.phase)
            assertEquals("token-rotated", store.saved?.token)
            bridgeCollector.cancel()
            statusJob.cancel()
        } finally {
            unregisterHooks()
            releaseBridgeOldRevoked.countDown()
            releaseRefresh.countDown()
            fixture.onRequest = null
            repo.close()
        }
    }

    @Test
    fun `cold start invalidates stale saved connection when storageEpoch lags or intersects pendingCleanupNamespaces`() = runBlocking {
        // Subcase 1: saved connection's storageEpoch lags behind persisted webStorageEpoch.
        val resumeCalls = AtomicInteger(0)
        val cleanedNamespaces = Collections.synchronizedList(mutableListOf<List<String>>())
        val staleByEpoch = StoredConnection(
            origin = origin(),
            publicCoreId = "core-1",
            account = "stale@example.test",
            token = "token-stale-1",
            sessionId = "s-stale-1",
            expiresAt = System.currentTimeMillis() + 3_600_000,
            storageEpoch = 0L,
        )
        store.saved = staleByEpoch
        store.bumpWebStorageEpoch()
        fixture.onRequest = { request ->
            val path = request.path.orEmpty()
            when {
                path.startsWith("/api/session") -> {
                    resumeCalls.incrementAndGet()
                    json(resumeBody())
                }
                path.startsWith("/api/events") -> MockResponse().setResponseCode(200).setHeader("Content-Type", "text/event-stream").setBody("")
                path.startsWith("/api/state") -> json(stateBody())
                path.startsWith("/api/client/identity") -> json(identityBody())
                path.startsWith("/api/auth/start") -> json("""{"transactionId":"tx-a","bindingToken":"bind-a","stepId":"step-a","challenge":"password","expiresAt":0}""")
                path.startsWith("/api/auth/respond") -> json("""{"token":"token-fresh","sessionId":"s-fresh","coreId":"core-1","expiresAt":${System.currentTimeMillis() + 3_600_000},"protocol":"native-v1","version":1}""")
                path.startsWith("/api/auth/logout") || path.startsWith("/api/client/logout") -> json("""{"ok":true}""")
                else -> null
            }
        }
        val repo1 = repository(
            onClearWorkspaceData = { namespaces, _ ->
                cleanedNamespaces.add(namespaces)
                true
            },
        )
        var repo2: Repository? = null
        var repo3: Repository? = null
        try {
            repo1.start()
            await(repo1) { it.phase == Repository.Phase.Login }
            withTimeout(5_000) { while (cleanedNamespaces.isEmpty() || store.loadPendingCleanupNamespaces().isNotEmpty()) delay(10) }
            assertEquals(0, resumeCalls.get())
            assertNull(store.saved)
            assertTrue(store.atomicClearCalls.get() >= 1)
            assertTrue(workspaceNamespace(staleByEpoch) in cleanedNamespaces.first())
            repo1.close()

            // Subcase 2: storageEpoch matches, but saved connection intersects persisted pendingCleanupNamespaces.
            val currentEpoch = store.webStorageEpoch()
            val staleByPending = staleByEpoch.copy(
                token = "token-stale-2",
                sessionId = "s-stale-2",
                storageEpoch = currentEpoch,
            )
            store.saved = staleByPending
            assertTrue(store.savePendingCleanupNamespaces(setOf(workspaceNamespace(staleByPending))))
            cleanedNamespaces.clear()
            repo2 = repository(
                onClearWorkspaceData = { namespaces, _ ->
                    cleanedNamespaces.add(namespaces)
                    true
                },
            )
            repo2.start()
            await(repo2) { it.phase == Repository.Phase.Login }
            withTimeout(5_000) { while (cleanedNamespaces.isEmpty() || store.loadPendingCleanupNamespaces().isNotEmpty()) delay(10) }
            assertEquals(0, resumeCalls.get())
            assertNull(store.saved)
            assertTrue(workspaceNamespace(staleByPending) in cleanedNamespaces.first())
            repo2.close()

            // Subcase 3: atomic clearConnectionAndRecordCleanup returning false blocks Ready until retry commits.
            val activeConn = StoredConnection(
                origin = origin(),
                publicCoreId = "core-1",
                account = "active@example.test",
                token = "token-active",
                sessionId = "s-active",
                expiresAt = System.currentTimeMillis() + 3_600_000,
                storageEpoch = store.webStorageEpoch(),
            )
            store.saved = activeConn
            repo3 = repository(onClearWorkspaceData = { _, _ -> true })
            repo3.start()
            await(repo3) { it.phase == Repository.Phase.Ready }

            store.failClearCommit = true
            repo3.logout()
            await(repo3) { it.phase == Repository.Phase.Login }
            // Failed atomic commit must block new login from entering Ready.
            repo3.login(origin(), "next@example.test", "secret")
            val blocked = await(repo3) { !it.busy && it.error?.contains("超时") == true }
            assertEquals(Repository.Phase.Login, blocked.phase)

            store.failClearCommit = false
            repo3.login(origin(), "next@example.test", "secret")
            val ready = await(repo3) { it.phase == Repository.Phase.Ready }
            assertEquals("token-fresh", ready.connection?.token)
            assertEquals("token-fresh", store.saved?.token)
            assertTrue(store.loadPendingCleanupNamespaces().isEmpty())
        } finally {
            store.failClearCommit = false
            fixture.onRequest = null
            repo1.close()
            repo2?.close()
            repo3?.close()
        }
    }

    @Test
    fun `bridge POST write 401 never replays after token rotation while GET retries once with rotated token`() = runBlocking {
        val baseNow = System.currentTimeMillis()
        val clockNow = AtomicLong(baseNow)
        val initialExpiry = baseNow + 60 * 60_000L
        val refreshedExpiry = baseNow + 180 * 60_000L
        val postEntered = CountDownLatch(1)
        val getOldEntered = CountDownLatch(1)
        val refreshEntered = CountDownLatch(1)
        val releaseRefresh = CountDownLatch(1)
        val postSawRefresh = AtomicBoolean(false)
        val getSawRefresh = AtomicBoolean(false)
        val refreshReleasedOk = AtomicBoolean(false)
        val postCalls = AtomicInteger(0)
        val getOldCalls = AtomicInteger(0)
        val getRotatedCalls = AtomicInteger(0)
        store.saved = StoredConnection(
            origin = origin(),
            publicCoreId = "core-1",
            workspaceCoreId = "ws-1",
            account = "owner@example.test",
            token = "token-old",
            sessionId = "s1",
            expiresAt = initialExpiry,
        )
        fixture.onRequest = { request ->
            val path = request.path.orEmpty()
            val method = request.method.orEmpty()
            val auth = request.getHeader("Authorization").orEmpty()
            when {
                path.startsWith("/api/events") -> MockResponse().setResponseCode(200).setHeader("Content-Type", "text/event-stream").setBody("")
                path.startsWith("/api/session") -> json("""{"authenticated":true,"protocol":"native-v1","sessionId":"s1","coreId":"core-1","expiresAt":$initialExpiry}""")
                path.startsWith("/api/state") && path.contains("view=workspace") -> json(stateBody(coreId = "ws-1"))
                path.startsWith("/api/auth/refresh") -> {
                    refreshEntered.countDown()
                    refreshReleasedOk.set(releaseRefresh.await(5, TimeUnit.SECONDS))
                    json("""{"token":"token-rotated","sessionId":"s1","coreId":"core-1","expiresAt":$refreshedExpiry,"protocol":"native-v1","version":1}""")
                }
                path == "/api/attachments" && method == "POST" -> {
                    postCalls.incrementAndGet()
                    postEntered.countDown()
                    postSawRefresh.set(refreshEntered.await(5, TimeUnit.SECONDS))
                    json("""{"error":"登录已过期"}""").setResponseCode(401)
                }
                path == "/api/state" && method == "GET" && auth == "Bearer token-old" -> {
                    getOldCalls.incrementAndGet()
                    getOldEntered.countDown()
                    getSawRefresh.set(refreshEntered.await(5, TimeUnit.SECONDS))
                    json("""{"error":"登录已过期"}""").setResponseCode(401)
                }
                path == "/api/state" && method == "GET" && auth == "Bearer token-rotated" -> {
                    getRotatedCalls.incrementAndGet()
                    json(stateBody(cursor = 2, coreId = "ws-1"))
                }
                else -> null
            }
        }
        val repo = repository(clock = { clockNow.get() }, tickMs = 20)
        try {
            repo.start()
            await(repo) { it.phase == Repository.Phase.Ready && it.connected }
            val transport = repo.workspaceTransport()

            val postResult = CompletableDeferred<Pair<Repository.SessionSnapshot?, WorkspaceTransport.Reply>>()
            val getResult = CompletableDeferred<Pair<Repository.SessionSnapshot?, WorkspaceTransport.Reply>>()
            val postJob = scope.launch(Dispatchers.IO) {
                postResult.complete(
                    repo.executeBridgeRequestWithRefreshRetry(
                        method = "POST",
                        shouldRetry = { it.status == 401 },
                    ) {
                        transport.request("/api/attachments", "POST", """{"name":"a.txt"}""")
                    },
                )
            }
            val getJob = scope.launch(Dispatchers.IO) {
                getResult.complete(
                    repo.executeBridgeRequestWithRefreshRetry(
                        method = "GET",
                        shouldRetry = { it.status == 401 },
                    ) {
                        transport.request("/api/state", "GET", "")
                    },
                )
            }
            assertTrue(postEntered.await(5, TimeUnit.SECONDS))
            assertTrue(getOldEntered.await(5, TimeUnit.SECONDS))

            clockNow.set(baseNow + 55 * 60_000L)
            assertTrue(refreshEntered.await(5, TimeUnit.SECONDS))
            releaseRefresh.countDown()

            val (_, postReply) = withTimeout(5_000) { postResult.await() }
            val (getSnap, getReply) = withTimeout(5_000) { getResult.await() }
            assertTrue(postSawRefresh.get())
            assertTrue(getSawRefresh.get())
            assertTrue(refreshReleasedOk.get())
            assertEquals(401, postReply.status)
            assertEquals(1, postCalls.get())
            assertEquals(200, getReply.status)
            assertEquals("token-rotated", getSnap?.token)
            assertEquals(1, getOldCalls.get())
            assertEquals(1, getRotatedCalls.get())
            postJob.cancel()
            getJob.cancel()
        } finally {
            releaseRefresh.countDown()
            fixture.onRequest = null
            repo.close()
        }
    }

    @Test
    fun `explicit logout barrier blocks concurrent refresh and revokes rotated token on server`() = runBlocking {
        val baseNow = System.currentTimeMillis()
        val clockNow = AtomicLong(baseNow)
        val initialExpiry = baseNow + 60 * 60_000L
        val refreshedExpiry = baseNow + 180 * 60_000L
        val refreshEntered = CountDownLatch(1)
        val releaseRefresh = CountDownLatch(1)
        val rotatedLogoutSeen = CountDownLatch(1)
        val refreshReleasedOk = AtomicBoolean(false)
        val refreshCalls = AtomicInteger(0)
        val logoutAuthHeaders = Collections.synchronizedList(mutableListOf<String>())
        store.saved = StoredConnection(
            origin = origin(),
            publicCoreId = "core-1",
            workspaceCoreId = "ws-1",
            account = "owner@example.test",
            token = "token-old",
            sessionId = "s1",
            expiresAt = initialExpiry,
        )
        fixture.onRequest = { request ->
            val path = request.path.orEmpty()
            val auth = request.getHeader("Authorization").orEmpty()
            when {
                path.startsWith("/api/events") -> MockResponse().setResponseCode(200).setHeader("Content-Type", "text/event-stream").setBody("")
                path.startsWith("/api/session") -> json("""{"authenticated":true,"protocol":"native-v1","sessionId":"s1","coreId":"core-1","expiresAt":$initialExpiry}""")
                path.startsWith("/api/state") -> json(stateBody(coreId = "ws-1"))
                path.startsWith("/api/auth/refresh") -> {
                    refreshCalls.incrementAndGet()
                    refreshEntered.countDown()
                    refreshReleasedOk.set(releaseRefresh.await(5, TimeUnit.SECONDS))
                    json("""{"token":"token-rotated","sessionId":"s1","coreId":"core-1","expiresAt":$refreshedExpiry,"protocol":"native-v1","version":1}""")
                }
                path.startsWith("/api/auth/logout") || path.startsWith("/api/client/logout") -> {
                    logoutAuthHeaders.add(auth)
                    if (auth == "Bearer token-rotated") rotatedLogoutSeen.countDown()
                    json("""{"ok":true}""")
                }
                else -> null
            }
        }
        val repo = repository(clock = { clockNow.get() }, tickMs = 20)
        try {
            repo.start()
            await(repo) { it.phase == Repository.Phase.Ready && it.connected }
            val transport = repo.workspaceTransport()

            // Part 1: Holding the explicit logout barrier prevents refreshSessionIfNeeded from starting.
            repo.withExplicitLogoutBarrier("s1") {
                assertTrue(repo.isLogoutInFlight("s1"))
                clockNow.set(baseNow + 55 * 60_000L)
                assertFalse(refreshEntered.await(150, TimeUnit.MILLISECONDS))
                assertEquals(0, refreshCalls.get())
            }
            assertFalse(repo.isLogoutInFlight("s1"))

            // Part 2: Once the barrier exits, refresh starts; a concurrent explicit logout awaits
            // the in-flight refresh and revokes the newly rotated token on the server.
            assertTrue(refreshEntered.await(5, TimeUnit.SECONDS))
            val logoutDone = CompletableDeferred<WorkspaceTransport.Reply>()
            val logoutJob = scope.launch(Dispatchers.IO) {
                val reply = repo.withExplicitLogoutBarrier("s1") {
                    transport.request("/api/auth/logout", "POST", "{}")
                }
                logoutDone.complete(reply)
            }
            withTimeout(5_000) { while (!repo.isLogoutInFlight("s1")) delay(10) }
            releaseRefresh.countDown()
            val reply = withTimeout(5_000) { logoutDone.await() }
            assertEquals(200, reply.status)
            assertTrue(rotatedLogoutSeen.await(5, TimeUnit.SECONDS))
            assertTrue(refreshReleasedOk.get())
            assertTrue("Bearer token-rotated" in logoutAuthHeaders)
            assertFalse(repo.isLogoutInFlight("s1"))
            logoutJob.cancel()
        } finally {
            releaseRefresh.countDown()
            fixture.onRequest = null
            repo.close()
        }
    }

    @Test
    fun `failed atomic commit reports false on forget and logout, surfaces error, and recovers on retry`() = runBlocking {
        val initialConnection = StoredConnection(
            origin = origin(),
            publicCoreId = "core-1",
            account = "owner@example.test",
            token = "token-old",
            sessionId = "s1",
            expiresAt = System.currentTimeMillis() + 3_600_000,
        )
        store.saved = initialConnection
        fixture.onRequest = { request ->
            val path = request.path.orEmpty()
            when {
                path.startsWith("/api/events") -> MockResponse().setResponseCode(200).setHeader("Content-Type", "text/event-stream").setBody("")
                path.startsWith("/api/session") -> json(resumeBody())
                path.startsWith("/api/state") -> json(stateBody())
                path.startsWith("/api/auth/logout") || path.startsWith("/api/client/logout") -> json("""{"ok":true}""")
                path.startsWith("/api/client/identity") -> json(identityBody())
                path.startsWith("/api/auth/start") -> json("""{"transactionId":"tx-c","bindingToken":"bind-c","stepId":"step-c","challenge":"password","expiresAt":0}""")
                path.startsWith("/api/auth/respond") -> json("""{"token":"token-new","sessionId":"s2","coreId":"core-1","expiresAt":${System.currentTimeMillis() + 3_600_000},"protocol":"native-v1","version":1}""")
                else -> null
            }
        }
        val repo1 = repository(onClearWorkspaceData = { _, _ -> true })
        var repo2: Repository? = null
        try {
            repo1.start()
            await(repo1) { it.phase == Repository.Phase.Ready }

            // Simulate atomic SharedPreferences.Editor.commit() failure during forgetWorkspace.
            store.failClearCommit = true
            val forgot = repo1.forgetWorkspace(
                expectedSessionId = "s1",
                expectedStorageEpoch = initialConnection.storageEpoch,
            )
            assertFalse(forgot)
            assertEquals(Repository.Phase.Login, repo1.state.value.phase)
            assertEquals("本地登录状态清除失败，请重试", repo1.state.value.error)
            assertTrue(repo1.state.value.hasPendingCleanupRetry)
            assertNotNull(store.saved)

            // Premature process restart before retry succeeds still sees the uncommitted credential on disk.
            repo1.close()
            repo2 = repository(onClearWorkspaceData = { _, _ -> true })
            repo2.start()
            await(repo2) { it.phase == Repository.Phase.Ready }
            assertEquals("token-old", repo2.state.value.connection?.token)

            // Failed atomic commit on logoutAndAwait also reports false and surfaces error until retry succeeds.
            val loggedOut = repo2.logoutAndAwait()
            assertFalse(loggedOut)
            assertEquals(Repository.Phase.Login, repo2.state.value.phase)
            assertEquals("本地登录状态清除失败，请重试", repo2.state.value.error)
            assertTrue(repo2.state.value.hasPendingCleanupRetry)
            assertNotNull(store.saved)

            store.failClearCommit = false
            repo2.retry()
            await(repo2) { it.phase == Repository.Phase.Login && it.error == null && !it.hasPendingCleanupRetry }
            assertNull(store.saved)
            assertTrue(store.loadPendingCleanupNamespaces().isEmpty())

            repo2.login(origin(), "owner@example.test", "secret")
            val ready = await(repo2) { it.phase == Repository.Phase.Ready }
            assertEquals("token-new", ready.connection?.token)
            assertEquals("token-new", store.saved?.token)
        } finally {
            store.failClearCommit = false
            fixture.onRequest = null
            repo1.close()
            repo2?.close()
        }
    }

    @Test
    fun `failed explicit logout or delete restores paused native and bridge streams when session stays Ready`() = runBlocking {
        val baseNow = System.currentTimeMillis()
        val clockNow = AtomicLong(baseNow)
        val initialExpiry = baseNow + 60 * 60_000L
        val refreshedExpiry = baseNow + 180 * 60_000L
        val oldNativeStreamConnected = CountDownLatch(1)
        val rotatedNativeStreamConnected = CountDownLatch(1)
        val refreshEntered = CountDownLatch(1)
        val releaseRefresh = CountDownLatch(1)
        val beforeRefreshHook = CountDownLatch(1)
        val afterRefreshHook = CountDownLatch(1)
        val refreshReleasedOk = AtomicBoolean(false)
        store.saved = StoredConnection(
            origin = origin(),
            publicCoreId = "core-1",
            workspaceCoreId = "ws-1",
            account = "owner@example.test",
            token = "token-old",
            sessionId = "s1",
            expiresAt = initialExpiry,
        )
        fixture.onRequest = { request ->
            val path = request.path.orEmpty()
            val auth = request.getHeader("Authorization").orEmpty()
            when {
                path.startsWith("/api/session") -> json("""{"authenticated":true,"protocol":"native-v1","sessionId":"s1","coreId":"core-1","expiresAt":$initialExpiry}""")
                path.startsWith("/api/state") -> json(stateBody(coreId = "ws-1"))
                path.startsWith("/api/events") && auth == "Bearer token-old" -> {
                    oldNativeStreamConnected.countDown()
                    MockResponse().setResponseCode(200).setHeader("Content-Type", "text/event-stream").setBody("")
                }
                path.startsWith("/api/events") && auth == "Bearer token-rotated" -> {
                    rotatedNativeStreamConnected.countDown()
                    MockResponse().setResponseCode(200).setHeader("Content-Type", "text/event-stream").setBody("")
                }
                path.startsWith("/api/auth/refresh") -> {
                    refreshEntered.countDown()
                    refreshReleasedOk.set(releaseRefresh.await(5, TimeUnit.SECONDS))
                    json("""{"token":"token-rotated","sessionId":"s1","coreId":"core-1","expiresAt":$refreshedExpiry,"protocol":"native-v1","version":1}""")
                }
                else -> null
            }
        }
        val repo = repository(clock = { clockNow.get() }, tickMs = 20)
        val unregisterHooks = repo.registerBridgeStreamHooks(
            onBeforeRefresh = { beforeRefreshHook.countDown() },
            onAfterRefresh = { afterRefreshHook.countDown() },
        )
        try {
            repo.start()
            await(repo) { it.phase == Repository.Phase.Ready && it.connected }
            assertTrue(oldNativeStreamConnected.await(5, TimeUnit.SECONDS))

            // Start refresh so native & bridge streams are paused, then enter explicit logout/delete barrier.
            clockNow.set(baseNow + 55 * 60_000L)
            assertTrue(beforeRefreshHook.await(5, TimeUnit.SECONDS))
            assertTrue(refreshEntered.await(5, TimeUnit.SECONDS))

            val rejected = CompletableDeferred<Boolean>()
            val deleteAttempt = scope.launch {
                val failed = runCatching {
                    repo.withExplicitLogoutBarrier("s1") {
                        // Simulate server rejecting delete (e.g. primary owner 403) while session stays Ready.
                        throw CoreException(403, "主管理员不支持自助注销")
                    }
                }.isFailure
                rejected.complete(failed)
            }
            withTimeout(5_000) { while (!repo.isLogoutInFlight("s1")) delay(10) }

            // Refresh completes while logout barrier is active (deferring stream resume), then barrier fails with 403.
            releaseRefresh.countDown()
            assertTrue(withTimeout(5_000) { rejected.await() })
            assertFalse(repo.isLogoutInFlight("s1"))

            // Both bridge and native streams must resume automatically for the still-Ready rotated session.
            assertTrue(afterRefreshHook.await(5, TimeUnit.SECONDS))
            assertTrue(rotatedNativeStreamConnected.await(5, TimeUnit.SECONDS))
            assertTrue(refreshReleasedOk.get())
            assertEquals(Repository.Phase.Ready, repo.state.value.phase)
            assertEquals("token-rotated", repo.state.value.connection?.token)
            deleteAttempt.cancel()
        } finally {
            unregisterHooks()
            releaseRefresh.countDown()
            fixture.onRequest = null
            repo.close()
        }
    }

    @Test
    fun `standalone Repository logout awaits in-flight token refresh and revokes rotated token on server`() = runBlocking {
        val baseNow = System.currentTimeMillis()
        val clockNow = AtomicLong(baseNow)
        val initialExpiry = baseNow + 60 * 60_000L
        val refreshedExpiry = baseNow + 180 * 60_000L
        val refreshEntered = CountDownLatch(1)
        val releaseRefresh = CountDownLatch(1)
        val rotatedLogoutSeen = CountDownLatch(1)
        val refreshReleasedOk = AtomicBoolean(false)
        val logoutAuthHeaders = Collections.synchronizedList(mutableListOf<String>())
        store.saved = StoredConnection(
            origin = origin(),
            publicCoreId = "core-1",
            workspaceCoreId = "ws-1",
            account = "owner@example.test",
            token = "token-old",
            sessionId = "s1",
            expiresAt = initialExpiry,
        )
        fixture.onRequest = { request ->
            val path = request.path.orEmpty()
            val auth = request.getHeader("Authorization").orEmpty()
            when {
                path.startsWith("/api/events") -> MockResponse().setResponseCode(200).setHeader("Content-Type", "text/event-stream").setBody("")
                path.startsWith("/api/session") -> json("""{"authenticated":true,"protocol":"native-v1","sessionId":"s1","coreId":"core-1","expiresAt":$initialExpiry}""")
                path.startsWith("/api/state") -> json(stateBody(coreId = "ws-1"))
                path.startsWith("/api/auth/refresh") -> {
                    refreshEntered.countDown()
                    refreshReleasedOk.set(releaseRefresh.await(5, TimeUnit.SECONDS))
                    json("""{"token":"token-rotated","sessionId":"s1","coreId":"core-1","expiresAt":$refreshedExpiry,"protocol":"native-v1","version":1}""")
                }
                path.startsWith("/api/auth/logout") || path.startsWith("/api/client/logout") -> {
                    logoutAuthHeaders.add(auth)
                    if (auth == "Bearer token-rotated") rotatedLogoutSeen.countDown()
                    json("""{"ok":true}""")
                }
                else -> null
            }
        }
        val repo = repository(clock = { clockNow.get() }, tickMs = 20)
        try {
            repo.start()
            await(repo) { it.phase == Repository.Phase.Ready && it.connected }

            clockNow.set(baseNow + 55 * 60_000L)
            assertTrue(refreshEntered.await(5, TimeUnit.SECONDS))

            // Standalone logout enters the shared barrier, waits for the real refresh to finish,
            // revokes the newly rotated token on Core, and only then clears local state.
            repo.logout()
            assertTrue(repo.isLogoutInFlight("s1"))
            assertEquals(Repository.Phase.Ready, repo.state.value.phase)

            releaseRefresh.countDown()
            assertTrue(rotatedLogoutSeen.await(5, TimeUnit.SECONDS))
            withTimeout(5_000) {
                while (repo.state.value.phase != Repository.Phase.Login || repo.isLogoutInFlight("s1")) {
                    delay(10)
                }
            }
            assertEquals(Repository.Phase.Login, repo.state.value.phase)
            assertTrue(refreshReleasedOk.get())
            assertTrue("Bearer token-rotated" in logoutAuthHeaders)
            assertNull(store.saved)
            assertFalse(repo.isLogoutInFlight("s1"))
        } finally {
            releaseRefresh.countDown()
            fixture.onRequest = null
            repo.close()
        }
    }
}
