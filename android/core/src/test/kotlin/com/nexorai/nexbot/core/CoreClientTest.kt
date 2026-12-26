package com.nexorai.nexbot.core

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import okhttp3.OkHttpClient
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import org.junit.After
import org.junit.Before
import java.io.IOException
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** One client against a fake Core, so the request shapes are asserted too. */
class CoreClientTest {
    private lateinit var server: MockWebServer
    private lateinit var client: CoreClient

    @Before
    fun setUp() {
        server = MockWebServer()
        server.start()
        client = CoreClient(server.url("/").toString().trimEnd('/'))
    }

    @After
    fun tearDown() {
        server.shutdown()
    }

    private fun json(body: String): MockResponse = MockResponse()
        .setResponseCode(200)
        .setHeader("Content-Type", "application/json; charset=utf-8")
        .setBody(body)

    @Test
    fun `identity needs no bearer`() = runBlocking {
        server.enqueue(json("""{"version":1,"coreId":"c","loginRequired":true,"initialized":true,"loginMethods":["password"]}"""))
        val identity = client.identity()
        assertEquals("c", identity.coreId)
        val recorded = server.takeRequest()
        assertEquals("/api/client/identity", recorded.path)
        assertNull(recorded.getHeader("Authorization"))
    }

    @Test
    fun `continueEmail routes existing and new emails without a bearer`() = runBlocking {
        client.useToken("existing")
        server.enqueue(json("""{"status":"login","email":"old@example.test"}"""))
        server.enqueue(json("""{"status":"register","email":"new@example.test","resendAfterSeconds":45}"""))
        server.enqueue(json("""{"status":"unknown","email":"x@example.test"}"""))

        val login = client.continueEmail("old@example.test")
        assertEquals(EmailContinueResult.Login("old@example.test"), login)
        val register = client.continueEmail("new@example.test")
        assertEquals(EmailContinueResult.Register("new@example.test", 45), register)
        assertFailsWith<CoreException> { client.continueEmail("x@example.test") }

        val first = server.takeRequest()
        assertEquals("POST", first.method)
        assertEquals("/api/auth/email/continue", first.path)
        assertNull(first.getHeader("Authorization"))
        assertEquals(
            CoreJson.parseToJsonElement("""{"email":"old@example.test"}"""),
            CoreJson.parseToJsonElement(first.body.readUtf8()),
        )
        assertEquals("existing", client.token)
    }

    @Test
    fun `registration sends unified autoLogin payload and handles signed-in and fallback replies`() = runBlocking {
        client.useToken("existing")
        server.enqueue(json("""{"status":"accepted"}""").setResponseCode(202).setHeader("Set-Cookie", "session=unused"))
        server.enqueue(
            json("""{"status":"registered","token":"new-tok","sessionId":"sid-1","coreId":"c","expiresAt":999,"needsNickname":true}""")
                .setResponseCode(201),
        )
        server.enqueue(json("""{"status":"registered","autoLoginFailed":true}""").setResponseCode(201))

        client.requestRegistrationCode("new@example.test")
        val signedIn = client.registerEmail(
            email = "new@example.test",
            code = "012345",
            password = " synthetic ",
            passwordConfirm = " synthetic ",
            name = "Pixel",
            clientInstanceId = "inst-1",
        )
        assertTrue(signedIn is EmailRegisterResult.SignedIn)
        signedIn as EmailRegisterResult.SignedIn
        assertEquals("new-tok", signedIn.session.token)
        assertEquals("sid-1", signedIn.session.sessionId)
        assertEquals("c", signedIn.session.coreId)
        assertEquals(999L, signedIn.session.expiresAt)
        assertTrue(signedIn.needsNickname)

        val fallback = client.registerEmail(
            email = "new@example.test",
            code = "012345",
            password = " synthetic ",
            passwordConfirm = " synthetic ",
            name = "Pixel",
            clientInstanceId = null,
        )
        assertEquals(EmailRegisterResult.AutoLoginFailed, fallback)

        val send = server.takeRequest()
        val create = server.takeRequest()
        val createFallback = server.takeRequest()
        assertEquals("/api/auth/register/code", send.path)
        assertEquals("/api/auth/register", create.path)
        assertEquals("/api/auth/register", createFallback.path)
        for (request in listOf(send, create, createFallback)) {
            assertEquals("POST", request.method)
            assertNull(request.getHeader("Authorization"))
            assertNull(request.getHeader("Cookie"))
        }
        assertEquals(
            CoreJson.parseToJsonElement("""{"email":"new@example.test"}"""),
            CoreJson.parseToJsonElement(send.body.readUtf8()),
        )
        assertEquals(
            CoreJson.parseToJsonElement(
                """{"email":"new@example.test","code":"012345","password":" synthetic ","passwordConfirm":" synthetic ","autoLogin":true,"name":"Pixel","clientInstanceId":"inst-1"}""",
            ),
            CoreJson.parseToJsonElement(create.body.readUtf8()),
        )
        assertEquals("existing", client.token)
    }

    @Test
    fun `registration requires the exact response pair and preserves typed errors`() = runBlocking {
        server.enqueue(json("""{"status":"accepted"}""").setResponseCode(201))
        server.enqueue(json("""{"status":"accepted"}""").setResponseCode(201))
        server.enqueue(json("""{"error":"两次输入的密码不一致","code":"password_mismatch"}""").setResponseCode(400))
        assertFailsWith<CoreException> { client.requestRegistrationCode("new@example.test") }
        assertFailsWith<CoreException> {
            client.registerEmail("new@example.test", "123456", "synthetic", "synthetic", "Pixel")
        }
        val failure = assertFailsWith<CoreException> {
            client.registerEmail("new@example.test", "123456", "synthetic", "mismatch", "Pixel")
        }
        assertEquals(400, failure.status)
        assertEquals("password_mismatch", failure.code)
        assertEquals("两次输入的密码不一致", failure.message)
    }

    @Test
    fun `login is a two step transaction and sends the password only once`() = runBlocking {
        server.enqueue(json("""{"transactionId":"t","bindingToken":"b","stepId":"s","challenge":"password","expiresAt":1}"""))
        server.enqueue(json("""{"token":"tok","sessionId":"sid","coreId":"c","expiresAt":2}"""))
        val transaction = client.startLogin("owner@example.test", "Pixel")
        val session = client.respondLogin(transaction, " synthetic password ")
        assertEquals("tok", session.token)
        val start = server.takeRequest()
        assertEquals("/api/auth/start", start.path)
        assertTrue(start.body.readUtf8().contains("\"account\":\"owner@example.test\""))
        assertNull(start.getHeader("Authorization"))
        val respond = server.takeRequest()
        assertEquals("/api/auth/respond", respond.path)
        assertTrue(respond.body.readUtf8().contains("\"password\":\" synthetic password \""))
    }

    @Test
    fun `a phone login names its method and answers with the code`() = runBlocking {
        server.enqueue(json("""{"transactionId":"t","bindingToken":"b","stepId":"s","challenge":"sms_otp","expiresAt":1,"resendAfterSeconds":45}"""))
        server.enqueue(json("""{"token":"tok","sessionId":"sid","coreId":"c","expiresAt":2}"""))
        val transaction = client.startSmsLogin("13800000000", "Pixel")
        assertEquals("sms_otp", transaction.challenge)
        assertEquals(45, transaction.resendAfterSeconds)
        assertEquals("tok", (client.respondSmsLogin(transaction, "123456") as SessionInfo).token)
        val start = server.takeRequest()
        assertEquals("/api/auth/start", start.path)
        assertNull(start.getHeader("Authorization"))
        val startBody = start.body.readUtf8()
        assertTrue(startBody.contains("\"method\":\"sms\""), startBody)
        assertTrue(startBody.contains("\"account\":\"13800000000\""), startBody)
        val respond = server.takeRequest()
        assertEquals("/api/auth/respond", respond.path)
        val respondBody = respond.body.readUtf8()
        assertTrue(respondBody.contains("\"stepId\":\"s\""), respondBody)
        assertTrue(respondBody.contains("\"code\":\"123456\""), respondBody)
        assertFalse(respondBody.contains("password"), respondBody)
    }

    @Test
    fun `a browser login asks for the app return and polls until the session`() = runBlocking {
        server.enqueue(json("""{"transactionId":"t","bindingToken":"b","authorizeUrl":"https://user.example.test/nexbot/authorize?state=x","expiresAt":9,"pollIntervalSeconds":3}"""))
        server.enqueue(
            MockResponse()
                .setResponseCode(202)
                .setHeader("Content-Type", "application/json")
                .setBody("""{"status":"pending"}"""),
        )
        server.enqueue(json("""{"token":"tok","sessionId":"sid","coreId":"c","expiresAt":2}"""))
        val login = client.startBrowserLogin("google", "Pixel")
        assertEquals("https://user.example.test/nexbot/authorize?state=x", login.authorizeUrl)
        assertEquals(3, login.pollIntervalSeconds)
        assertNull(client.pollLogin(login))
        assertEquals("tok", (client.pollLogin(login) as SessionInfo).token)
        val start = server.takeRequest()
        assertNull(start.getHeader("Authorization"))
        val startBody = start.body.readUtf8()
        assertTrue(startBody.contains("\"method\":\"browser\""), startBody)
        assertTrue(startBody.contains("\"provider\":\"google\""), startBody)
        assertTrue(startBody.contains("\"appReturn\":true"), startBody)
        val poll = server.takeRequest()
        assertEquals("/api/auth/poll", poll.path)
        assertNull(poll.getHeader("Authorization"))
        assertEquals("""{"transactionId":"t","bindingToken":"b"}""", poll.body.readUtf8())
    }

    @Test
    fun `a refused poll keeps Core's message`() = runBlocking {
        server.enqueue(
            MockResponse()
                .setResponseCode(410)
                .setHeader("Content-Type", "application/json")
                .setBody("""{"error":"登录已取消"}"""),
        )
        val failure = assertFailsWith<CoreException> {
            client.pollLogin(BrowserLoginTransaction(transactionId = "t", bindingToken = "b"))
        }
        assertEquals(410, failure.status)
        assertEquals("登录已取消", failure.message)
    }

    @Test
    fun `summary state asks for the view and decodes it`() = runBlocking {
        server.enqueue(json("""{"view":"summary","sync":{"cursor":3},"bots":[],"memories":[{"id":"m","title":"t"}]}"""))
        client.useToken("tok")
        val state = client.state(summary = true)
        assertEquals("summary", state.view)
        assertNull(state.memories.single().content)
        val recorded = server.takeRequest()
        assertEquals("/api/state?view=summary", recorded.path)
        assertEquals("Bearer tok", recorded.getHeader("Authorization"))
    }

    @Test
    fun `full state keeps the default path`() = runBlocking {
        server.enqueue(json("""{"sync":{"cursor":3},"bots":[]}"""))
        client.state(summary = false)
        assertEquals("/api/state", server.takeRequest().path)
    }

    @Test
    fun `refresh rotates the stored bearer`() = runBlocking {
        server.enqueue(json("""{"token":"new","sessionId":"s","coreId":"c","expiresAt":99}"""))
        client.useToken("old")
        val session = client.refresh()
        assertEquals("new", session.token)
        assertEquals("new", client.token)
        val recorded = server.takeRequest()
        assertEquals("/api/auth/refresh", recorded.path)
        assertEquals("Bearer old", recorded.getHeader("Authorization"))
    }

    @Test
    fun `messages page by after and carry streaming text`() = runBlocking {
        server.enqueue(
            json("""{"sync":{"cursor":1},"messages":[{"id":"m1","seq":2,"role":"assistant","content":"hi"}],"hasMore":false,"streaming":[{"taskId":"t","text":"partial"}]}"""),
        )
        val feed = client.messages("bot-1", after = 1, at = 123)
        assertEquals("partial", feed.streaming.single().text)
        assertEquals("/api/agents/messages?bot=bot-1&view=window&at=123&after=1", server.takeRequest().path)
    }

    @Test
    fun `sending reuses the caller's idempotency key`() = runBlocking {
        server.enqueue(json("""{"taskId":"task-1"}"""))
        client.useToken("tok")
        val receipt = client.send("bot-1", "你好", "client-1", listOf("a1", "a2"))
        assertEquals("task-1", receipt.taskId)
        val body = server.takeRequest().body.readUtf8()
        assertTrue(body.contains("\"clientId\":\"client-1\""))
        assertTrue(body.contains("\"text\":\"你好\""))
        assertTrue(body.contains("\"botId\":\"bot-1\""))
        assertTrue(body.contains("\"attachments\":[\"a1\",\"a2\"]"))
    }

    @Test
    fun `an upload carries the base64 payload and returns the attachment`() = runBlocking {
        server.enqueue(json("""{"id":"a1","botId":"bot-1","name":"notes.md","mime":"text/markdown","size":5}"""))
        client.useToken("tok")
        val uploaded = client.uploadAttachment("bot-1", "notes.md", "aGVsbG8=")
        assertEquals("a1", uploaded.id)
        assertEquals("text/markdown", uploaded.mime)
        val recorded = server.takeRequest()
        assertEquals("/api/attachments", recorded.path)
        val body = recorded.body.readUtf8()
        assertTrue(body.contains("\"name\":\"notes.md\""))
        assertTrue(body.contains("\"data\":\"aGVsbG8=\""))
        assertEquals("Bearer tok", recorded.getHeader("Authorization"))
    }

    @Test
    fun `approval mode is saved with the bot version`() = runBlocking {
        server.enqueue(json("""{"ok":true}"""))
        client.useToken("tok")
        client.setApprovalMode("bot-1", "full", 3)
        val recorded = server.takeRequest()
        assertEquals("/api/bots/approval-mode", recorded.path)
        val body = recorded.body.readUtf8()
        assertTrue(body.contains("\"id\":\"bot-1\""))
        assertTrue(body.contains("\"mode\":\"full\""))
        assertTrue(body.contains("\"version\":3"))
    }

    @Test
    fun `a new topic posts only the bot id and returns marked`() = runBlocking {
        server.enqueue(json("""{"marked":true}"""))
        server.enqueue(json("""{"marked":false}"""))
        server.enqueue(json("""{"ok":true}"""))
        client.useToken("tok")
        assertTrue(client.newTopic("bot-1"))
        val recorded = server.takeRequest()
        assertEquals("POST", recorded.method)
        assertEquals("/api/agents/topic", recorded.path)
        assertEquals("""{"botId":"bot-1"}""", recorded.body.readUtf8())
        assertEquals("Bearer tok", recorded.getHeader("Authorization"))
        assertFalse(client.newTopic("bot-1"))
        assertFalse(client.newTopic("bot-1"), "a reply without marked counts as not marked")
    }

    @Test
    fun `a new topic while the conversation works surfaces Core's refusal`() = runBlocking {
        server.enqueue(
            MockResponse()
                .setResponseCode(400)
                .setHeader("Content-Type", "application/json")
                .setBody("""{"error":"请等待当前任务结束后再开启新话题"}"""),
        )
        val failure = assertFailsWith<CoreException> { client.newTopic("bot-1") }
        assertEquals(400, failure.status)
        assertEquals("请等待当前任务结束后再开启新话题", failure.message)
        assertEquals(1, server.requestCount)
    }

    @Test
    fun `attachments download with the bearer`() = runBlocking {
        server.enqueue(MockResponse().setResponseCode(200).setBody("hello"))
        client.useToken("tok")
        val bytes = client.download("/api/attachments/a1")
        assertEquals("hello", bytes.decodeToString())
        val recorded = server.takeRequest()
        assertEquals("/api/attachments/a1", recorded.path)
        assertEquals("Bearer tok", recorded.getHeader("Authorization"))
    }

    @Test
    fun `a refusal keeps the server message, status and code`() = runBlocking {
        server.enqueue(
            MockResponse()
                .setResponseCode(409)
                .setHeader("Content-Type", "application/json")
                .setBody("""{"error":"任务、权限或审批已变化"}"""),
        )
        val failure = assertFailsWith<CoreException> { client.decide("approval-1", "hash-1", true) }
        assertEquals(409, failure.status)
        assertEquals("任务、权限或审批已变化", failure.message)
    }

    @Test
    fun `a non-json success body is reported instead of crashing`() = runBlocking {
        server.enqueue(MockResponse().setResponseCode(200).setBody("<html>"))
        val failure = assertFailsWith<CoreException> { client.identity() }
        assertEquals(200, failure.status)
    }

    @Test
    fun `the live stream decodes change and revoked and resumes from a cursor`() = runBlocking {
        server.enqueue(
            MockResponse().setBody(
                "id: 7\n" +
                    "event: change\n" +
                    "data: {\"cursor\":7,\"privacyEpoch\":2,\"coreId\":\"c\",\"bootId\":\"b\",\"reset\":false}\n" +
                    "\n" +
                    "event: revoked\n" +
                    "data: {}\n" +
                    "\n",
            ),
        )
        client.useToken("tok")
        val frames = withTimeout(10_000) { client.events("6").toList() }
        assertEquals(2, frames.size)
        val change = frames[0]
        assertTrue(change is LiveFrame.Change)
        change as LiveFrame.Change
        assertEquals(7, change.cursor)
        assertEquals(2, change.privacyEpoch)
        assertEquals(false, change.reset)
        assertEquals(LiveFrame.Revoked, frames[1])
        val recorded = server.takeRequest()
        assertEquals("6", recorded.getHeader("Last-Event-ID"))
        // The stream is authenticated like every other request; without this
        // header Core answers 401 and the app falls back to polling.
        assertEquals("Bearer tok", recorded.getHeader("Authorization"))
        assertEquals("/api/events", recorded.path)
    }

    @Test
    fun `a stream that ends without frames completes instead of hanging`() = runBlocking {
        server.enqueue(MockResponse().setBody(""))
        val frames = withTimeout(10_000) { client.events().toList() }
        assertTrue(frames.isEmpty())
    }

    @Test
    fun `cancelling a blocked request invokes call cancel immediately`() = runBlocking {
        val started = CountDownLatch(1)
        val canceled = CountDownLatch(1)
        val release = CountDownLatch(1)
        val blockingHttp = OkHttpClient.Builder()
            .addInterceptor { chain ->
                started.countDown()
                val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(5)
                while (!chain.call().isCanceled() && System.nanoTime() < deadline && release.count > 0) {
                    Thread.sleep(10)
                }
                if (chain.call().isCanceled()) canceled.countDown()
                throw IOException("canceled")
            }
            .build()
        val blockingClient = CoreClient(server.url("/").toString().trimEnd('/'), blockingHttp)
        val job = launch(Dispatchers.Default) {
            runCatching { blockingClient.identity() }
        }
        try {
            assertTrue(started.await(2, TimeUnit.SECONDS))
            job.cancel()
            assertTrue(canceled.await(2, TimeUnit.SECONDS))
        } finally {
            release.countDown()
            job.join()
        }
    }
}
