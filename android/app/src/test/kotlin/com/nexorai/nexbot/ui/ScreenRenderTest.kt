package com.nexorai.nexbot.ui

import android.graphics.Bitmap
import android.graphics.Canvas
import androidx.activity.ComponentActivity
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.platform.UriHandler
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.assertIsFocused
import androidx.compose.ui.test.assertIsNotFocused
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.hasClickAction
import androidx.compose.ui.test.hasSetTextAction
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.isHeading
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performTextClearance
import androidx.compose.ui.test.performTextInput
import com.nexorai.nexbot.core.ApprovalRow
import com.nexorai.nexbot.core.BotRow
import com.nexorai.nexbot.core.CoreClient
import com.nexorai.nexbot.core.EmailContinueResult
import com.nexorai.nexbot.core.EmailRegisterResult
import com.nexorai.nexbot.core.MessageRow
import com.nexorai.nexbot.data.ConnectionStore
import com.nexorai.nexbot.data.StoredConnection
import com.nexorai.nexbot.sync.Repository
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import kotlinx.coroutines.CompletableDeferred
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode
import java.io.File
import java.io.FileOutputStream
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue

/**
 * Smoke-renders the three P1 screens through Robolectric's native graphics.
 * It proves the screens draw real pixels (not an empty tree) and leaves PNGs
 * in `build/screens` for visual review; it does not compare against baselines.
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34], qualifiers = "w411dp-h891dp")
@GraphicsMode(GraphicsMode.Mode.NATIVE)
class ScreenRenderTest {
    @get:Rule
    val compose = createAndroidComposeRule<ComponentActivity>()

    private class MemoryStore : ConnectionStore {
        private var saved: StoredConnection? = null

        override fun load(): StoredConnection? = saved

        override fun save(connection: StoredConnection) {
            saved = connection
        }

        override fun clear() {
            saved = null
        }
    }

    private fun save(name: String) {
        compose.waitForIdle()
        val view = compose.activity.window.decorView
        val bitmap = Bitmap.createBitmap(
            view.width.coerceAtLeast(1),
            view.height.coerceAtLeast(1),
            Bitmap.Config.ARGB_8888,
        )
        view.draw(Canvas(bitmap))
        val pixels = IntArray(bitmap.width * bitmap.height)
        bitmap.getPixels(pixels, 0, bitmap.width, 0, 0, bitmap.width, bitmap.height)
        assertTrue(pixels.toSet().size > 8, "screen $name rendered blank")
        val dir = File("build/screens").apply { mkdirs() }
        FileOutputStream(File(dir, "$name.png")).use { bitmap.compress(Bitmap.CompressFormat.PNG, 100, it) }
    }

    private val bots = listOf(
        BotRow(
            id = "agent-0",
            name = "工作助手",
            lastMessage = "可以。我们先把今天最重要的工作整理清楚，再逐项推进。",
            lastMessageAt = 1_791_656_000_000,
            unreadCount = 1,
        ),
        BotRow(
            id = "agent-15",
            name = "研究伙伴",
            lastMessage = "关注问题的依据，整理资料…",
            lastMessageAt = 1_791_650_000_000,
            unreadCount = 0,
        ),
    )

    private fun state() = Repository.UiState(
        phase = Repository.Phase.Ready,
        connection = StoredConnection(origin = "http://127.0.0.1:1", account = "owner@example.test"),
        bots = bots,
        selectedBotId = "agent-0",
        messages = listOf(
            MessageRow(
                id = "m1",
                botId = "agent-0",
                seq = 1,
                role = "user",
                kind = "message",
                content = "帮我整理今天的工作，稍后用连接器查询资料。",
                createdAt = 1_791_656_000_000,
            ),
            MessageRow(
                id = "m2",
                botId = "agent-0",
                seq = 2,
                role = "assistant",
                kind = "message",
                content = "可以。我们先把今天最重要的工作整理清楚，再逐项推进。\n\n- 确认要完成的事项\n- 用连接器获取所需信息\n- 完成后向你汇报结果",
                createdAt = 1_791_656_060_000,
            ),
        ),
        approvals = listOf(
            ApprovalRow(
                id = "a1",
                argumentHash = "hash",
                toolName = "device.exec",
                botId = "agent-0",
                argumentsJson = "{\n  \"command\": \"ls\"\n}",
            ),
        ),
        connected = true,
    )

    private fun methodButton(label: String) =
        hasText(label).and(SemanticsMatcher.expectValue(SemanticsProperties.Role, Role.Button))

    private fun headingText(label: String) =
        hasText(label).and(isHeading())

    @Test
    fun `renders the chat`() {
        val repository = Repository(store = MemoryStore())
        compose.setContent { NexTheme(darkTheme = true) { ChatScreen(state(), repository) } }
        save("chat")
    }

    @Test
    fun `renders the agent list`() {
        compose.setContent { NexTheme { AgentsScreen(state(), onOpen = {}, onLogout = {}, onRefresh = {}) } }
        save("agents")
    }

    @Test
    fun `renders the login card`() {
        compose.setContent {
            NexTheme {
                ConnectScreen(
                    Repository.UiState(phase = Repository.Phase.Login),
                    onLogin = { _, _, _ -> },
                )
            }
        }
        compose.onNode(headingText("登录或注册 NexBot")).assertExists()
        compose.onNodeWithContentDescription("登录方式").assertDoesNotExist()
        compose.onNodeWithText("或使用其他方式").assertDoesNotExist()
        compose.onNode(methodButton("手机号")).assertDoesNotExist()
        compose.onNode(methodButton("Google")).assertDoesNotExist()
        compose.onNode(methodButton("Apple")).assertDoesNotExist()
        save("connect")
    }

    @Test
    fun `direct methods preserve drafts, start browser auth, and open legal links`() {
        val providers = mutableListOf<Pair<String, String>>()
        val opened = mutableListOf<String>()
        val handler = object : UriHandler {
            override fun openUri(uri: String) {
                opened.add(uri)
            }
        }
        compose.setContent {
            CompositionLocalProvider(LocalUriHandler provides handler) {
                NexTheme {
                    ConnectScreen(
                        Repository.UiState(
                            phase = Repository.Phase.Login,
                            loginMethods = listOf("sms", "password", "browser:apple", "browser:google", "apple"),
                            loginMethodsFor = DefaultOrigin,
                        ),
                        onBrowserLogin = { origin, provider -> providers += origin to provider },
                        onLogin = { _, _, _ -> },
                    )
                }
            }
        }
        compose.onNode(headingText("登录或注册 NexBot")).assertExists()
        compose.onNodeWithText("输入邮箱地址").assertExists()
        compose.onNodeWithText("继续").assertExists()
        compose.onAllNodesWithText("去注册").assertCountEquals(0)
        compose.onAllNodesWithText("或").assertCountEquals(0)

        compose.onAllNodes(hasSetTextAction())[0].performTextInput("draft@example.test")
        compose.onNodeWithText("服务条款").performScrollTo().performClick()
        compose.onNodeWithText("隐私政策").performScrollTo().performClick()
        compose.runOnIdle {
            assertEquals(listOf("$DefaultOrigin/terms.html", "$DefaultOrigin/privacy.html"), opened)
        }
        save("connect-email")

        compose.onNodeWithContentDescription("登录方式").assertDoesNotExist()
        compose.onNode(methodButton("手机号")).performClick()
        compose.onNode(headingText("手机号登录")).assertExists()
        compose.onNodeWithText("+86").assertExists()
        compose.onNodeWithText("短信验证码").assertExists()
        compose.onNodeWithText("获取验证码").assertExists()
        compose.onNodeWithText("继续").assertExists()
        save("connect-phone")

        compose.onNode(methodButton("Google")).assertDoesNotExist()
        compose.onNodeWithText("返回").performClick()
        compose.onNode(headingText("登录或注册 NexBot")).assertExists()
        compose.onNode(methodButton("Google")).performClick()
        compose.onNode(methodButton("Apple")).performClick()
        compose.runOnIdle {
            assertEquals(listOf(DefaultOrigin to "google", DefaultOrigin to "apple"), providers)
        }
        compose.onNodeWithText("draft@example.test").assertExists()
    }

    @Test
    fun `busy email stays focused and ignores edits before focusing a fresh password field`() {
        val continuation = CompletableDeferred<EmailContinueResult>()
        val sent = mutableListOf<String>()
        compose.setContent {
            NexTheme {
                ConnectScreen(
                    Repository.UiState(phase = Repository.Phase.Login),
                    onLogin = { _, _, _ -> },
                    onContinueEmail = { _, email ->
                        sent += email
                        continuation.await()
                    },
                )
            }
        }
        val editor = compose.onNode(hasSetTextAction())
        editor.assertIsNotFocused().performClick().performTextInput("old@example.test")
        compose.onNodeWithText("继续").performClick()
        compose.onNodeWithText("正在继续…").assertIsNotEnabled()
        editor.assertIsFocused().performTextInput("ignored")
        compose.onNodeWithText("old@example.test").assertExists()
        compose.onAllNodesWithText("ignored", substring = true).assertCountEquals(0)
        compose.runOnIdle {
            assertEquals(listOf("old@example.test"), sent)
            continuation.complete(EmailContinueResult.Login(sent.single()))
        }
        compose.onNode(headingText("输入密码")).assertExists()
        editor.assertIsFocused()
        compose.onNodeWithText("登录").assertIsNotEnabled()
        compose.onNodeWithContentDescription("显示密码").assertExists()
        compose.onAllNodesWithText("ignored", substring = true).assertCountEquals(0)
    }

    @Test
    fun `browser pair works without an email or SMS entry`() {
        val providers = mutableListOf<String>()
        compose.setContent {
            NexTheme {
                ConnectScreen(
                    Repository.UiState(
                        phase = Repository.Phase.Login,
                        loginMethods = listOf("browser:apple", "browser:google"),
                        loginMethodsFor = DefaultOrigin,
                    ),
                    onLogin = { _, _, _ -> },
                    onBrowserLogin = { _, provider -> providers += provider },
                )
            }
        }
        compose.onNode(hasSetTextAction()).assertDoesNotExist()
        compose.onNode(methodButton("手机号")).assertDoesNotExist()
        compose.onNode(methodButton("使用 Google 继续")).performClick()
        compose.onNode(methodButton("Apple")).performClick()
        compose.runOnIdle { assertEquals(listOf("google", "apple"), providers) }
    }

    @Test
    fun `legal links use validated private HTTP origin including port`() {
        val privateOrigin = "http://192.168.1.2:8799"
        val opened = mutableListOf<String>()
        val handler = object : UriHandler {
            override fun openUri(uri: String) {
                opened.add(uri)
            }
        }
        compose.setContent {
            CompositionLocalProvider(LocalUriHandler provides handler) {
                NexTheme {
                    ConnectScreen(
                        Repository.UiState(
                            phase = Repository.Phase.Login,
                            connection = StoredConnection(origin = privateOrigin, account = ""),
                            loginMethods = listOf("password"),
                            loginMethodsFor = privateOrigin,
                        ),
                        onLogin = { _, _, _ -> },
                    )
                }
            }
        }
        compose.onNodeWithText("服务条款").performScrollTo().performClick()
        compose.onNodeWithText("隐私政策").performScrollTo().performClick()
        compose.runOnIdle {
            assertEquals(
                listOf("$privateOrigin/terms.html", "$privateOrigin/privacy.html"),
                opened,
            )
        }
    }

    @Test
    fun `phone flow validates China mobile, sends code on first continue, enforces cooldown, and verifies`() {
        val sentPhones = mutableListOf<String>()
        val verified = mutableListOf<Pair<String, String>>()
        var uiState by mutableStateOf(
            Repository.UiState(
                phase = Repository.Phase.Login,
                loginMethods = listOf("sms"),
                loginMethodsFor = DefaultOrigin,
            ),
        )
        compose.setContent {
            NexTheme {
                ConnectScreen(
                    uiState,
                    onLogin = { _, _, _ -> },
                    onSendCode = { origin, digits ->
                        sentPhones += digits
                        uiState = uiState.copy(
                            sms = Repository.SmsCode(
                                origin = origin,
                                account = digits,
                                resendAt = System.currentTimeMillis() + 60_000L,
                            ),
                        )
                    },
                    onVerifyCode = { _, digits, code ->
                        verified += digits to code
                    },
                )
            }
        }

        // Invalid phone rejected on both "获取验证码" and "继续".
        compose.onAllNodes(hasSetTextAction())[0].performTextInput("12345")
        compose.onNodeWithText("获取验证码").performClick()
        compose.onNodeWithText("请输入有效的 11 位中国大陆手机号").assertExists()
        compose.onNodeWithText("继续").performClick()
        compose.runOnIdle { assertTrue(sentPhones.isEmpty()) }

        // Valid 11-digit mainland mobile: first click on "继续" triggers sendSms and starts countdown.
        compose.onAllNodes(hasSetTextAction())[0].performTextClearance()
        compose.onAllNodes(hasSetTextAction())[0].performTextInput("13800138000")
        compose.onNodeWithText("继续").performClick()
        compose.runOnIdle { assertEquals(listOf("13800138000"), sentPhones) }

        compose.onNodeWithText("秒后重发", substring = true).assertExists().assertIsNotEnabled()

        // After code is sent, clicking "继续" without 6 digits shows code validation error.
        compose.onNodeWithText("继续").performClick()
        compose.onNodeWithText("请输入 6 位短信验证码").assertExists()
        compose.runOnIdle { assertTrue(verified.isEmpty()) }

        // Entering 6 digits and clicking "继续" submits verification with raw digits.
        compose.onAllNodes(hasSetTextAction())[1].performTextInput("123456")
        compose.onNodeWithText("继续").performClick()
        compose.runOnIdle {
            assertEquals(listOf("13800138000" to "123456"), verified)
        }
    }

    @Test
    fun `email continue routes existing email to Step 2a and supports back keeping email`() {
        var loginAccount = ""
        var loginPassword = ""
        compose.setContent {
            NexTheme {
                ConnectScreen(
                    Repository.UiState(
                        phase = Repository.Phase.Login,
                        loginMethods = listOf("password", "browser:google", "browser:apple"),
                        loginMethodsFor = DefaultOrigin,
                    ),
                    onLogin = { _, account, password ->
                        loginAccount = account
                        loginPassword = password
                    },
                    onContinueEmail = { _, email -> EmailContinueResult.Login(email) },
                )
            }
        }
        compose.onAllNodes(hasSetTextAction())[0].performTextInput("old@example.test")
        compose.onNodeWithText("继续").performClick()

        compose.onNode(headingText("输入密码")).assertExists()
        compose.onNodeWithText("old@example.test").assertExists()
        compose.onNodeWithContentDescription("显示密码").assertExists().performClick()
        compose.onNodeWithContentDescription("隐藏密码").assertExists()
        compose.onAllNodes(hasSetTextAction())[0].performTextInput("secret123")
        compose.onNodeWithText("登录").performClick()
        compose.runOnIdle {
            assertEquals("old@example.test", loginAccount)
            assertEquals("secret123", loginPassword)
        }

        compose.runOnIdle { compose.activity.onBackPressedDispatcher.onBackPressed() }
        compose.onNode(headingText("登录或注册 NexBot")).assertExists()
        compose.onNodeWithText("old@example.test").assertExists()
    }

    @Test
    fun `email continue routes new email to Step 2b, checks password confirmation, and handles autoLoginFailed`() {
        val origin = "https://other.example.test"
        var registerCalls = 0
        compose.setContent {
            NexTheme {
                ConnectScreen(
                    Repository.UiState(
                        phase = Repository.Phase.Login,
                        connection = StoredConnection(origin = origin, account = ""),
                        loginMethods = listOf("password", "browser:google"),
                        loginMethodsFor = origin,
                    ),
                    onLogin = { _, _, _ -> },
                    onContinueEmail = { core, email ->
                        assertEquals(origin, core)
                        EmailContinueResult.Register(email, resendAfterSeconds = 60)
                    },
                    onRegisterEmail = { core, email, code, password, confirm ->
                        assertEquals(origin, core)
                        assertEquals("new@example.test", email)
                        assertEquals("012345", code)
                        assertEquals("password123", password)
                        assertEquals("password123", confirm)
                        registerCalls++
                        EmailRegisterResult.AutoLoginFailed
                    },
                )
            }
        }

        compose.onAllNodes(hasSetTextAction())[0].performTextInput("new@example.test")
        compose.onNodeWithText("继续").performClick()

        compose.onNode(headingText("创建账号")).assertExists()
        compose.onNodeWithText("new@example.test").assertExists()
        compose.onNodeWithText("邮箱验证码").assertExists()
        compose.onNodeWithText("秒后重发", substring = true).assertExists()
        compose.onNodeWithText("设置密码").assertExists()
        compose.onNodeWithText("确认密码").assertExists()
        compose.onAllNodesWithText("昵称").assertCountEquals(0)
        compose.onAllNodesWithText("邀请码").assertCountEquals(0)

        compose.onNodeWithContentDescription("显示密码").assertExists().performClick()
        compose.onNodeWithContentDescription("隐藏密码").assertExists()
        compose.onNodeWithContentDescription("显示确认密码").assertExists().performClick()
        compose.onNodeWithContentDescription("隐藏确认密码").assertExists()

        val createButton = hasText("创建账号").and(hasClickAction())
        val fields = compose.onAllNodes(hasSetTextAction())
        fields[0].performTextInput("012345")
        fields[1].performTextInput("password123")
        fields[2].performTextInput("different123")
        compose.onNode(createButton).performScrollTo().performClick()
        compose.onNodeWithText("两次输入的密码不一致").assertExists()
        compose.runOnIdle { assertEquals(0, registerCalls) }

        compose.runOnIdle { compose.activity.onBackPressedDispatcher.onBackPressed() }
        compose.onNode(headingText("登录或注册 NexBot")).assertExists()
        compose.onNodeWithText("new@example.test").assertExists()

        compose.onNodeWithText("继续").performClick()
        val retryFields = compose.onAllNodes(hasSetTextAction())
        retryFields[0].performTextInput("012345")
        retryFields[1].performTextInput("password123")
        retryFields[2].performTextInput("password123")
        compose.onNode(createButton).performScrollTo().performClick()

        compose.onNode(headingText("输入密码")).assertExists()
        compose.onNodeWithText("new@example.test").assertExists()
        compose.onNodeWithText("账号已创建，请输入密码登录").assertExists()
        compose.runOnIdle { assertEquals(1, registerCalls) }
    }

    @Test
    fun `post-registration local login failure leaves Step 2b for Step 2a and exposes cleanup retry`() {
        var retriedCleanup = false
        var uiState by mutableStateOf(
            Repository.UiState(
                phase = Repository.Phase.Login,
                loginMethods = listOf("password"),
                loginMethodsFor = DefaultOrigin,
            ),
        )
        compose.setContent {
            NexTheme {
                ConnectScreen(
                    uiState,
                    onLogin = { _, _, _ -> },
                    onContinueEmail = { _, email -> EmailContinueResult.Register(email, 60) },
                    onRegisterEmail = { _, _, _, _, _ ->
                        uiState = uiState.copy(
                            hasPendingCleanupRetry = true,
                            error = "清理上一账号本地数据超时，请重试",
                        )
                        EmailRegisterResult.LocalLoginFailed(
                            message = "账号已创建，清理上一账号本地数据后请输入密码登录",
                            needsCleanupRetry = true,
                        )
                    },
                    onRetryCleanup = { retriedCleanup = true },
                )
            }
        }
        compose.onAllNodes(hasSetTextAction())[0].performTextInput("created@example.test")
        compose.onNodeWithText("继续").performClick()
        val fields = compose.onAllNodes(hasSetTextAction())
        fields[0].performTextInput("012345")
        fields[1].performTextInput("password123")
        fields[2].performTextInput("password123")
        compose.onNode(hasText("创建账号").and(hasClickAction())).performScrollTo().performClick()

        compose.onNode(headingText("输入密码")).assertExists()
        compose.onNodeWithText("created@example.test").assertExists()
        compose.onNodeWithText("账号已创建，清理上一账号本地数据后请输入密码登录").assertExists()
        compose.onNodeWithText("清理上一账号本地数据超时，请重试").assertExists()
        compose.onNodeWithText("重试清理").performScrollTo().performClick()
        compose.runOnIdle { assertTrue(retriedCleanup) }
    }

    @Test
    fun `degrades cleanly when Core offers only one method and hides dropdown`() {
        compose.setContent {
            NexTheme {
                ConnectScreen(
                    Repository.UiState(
                        phase = Repository.Phase.Login,
                        loginMethods = listOf("sms"),
                        loginMethodsFor = DefaultOrigin,
                    ),
                    onLogin = { _, _, _ -> },
                )
            }
        }
        compose.onNodeWithContentDescription("登录方式").assertDoesNotExist()
        compose.onNodeWithText("+86").assertExists()
        compose.onNodeWithText("获取验证码").assertExists()
        compose.onNodeWithText("继续").assertExists()
        compose.onAllNodesWithText("输入邮箱地址").assertCountEquals(0)
        compose.onAllNodesWithText("使用 Google 继续").assertCountEquals(0)
    }

    @Test
    fun `browser-only single method hides dropdown and email form`() {
        compose.setContent {
            NexTheme {
                ConnectScreen(
                    Repository.UiState(
                        phase = Repository.Phase.Login,
                        loginMethods = listOf("browser:google"),
                        loginMethodsFor = DefaultOrigin,
                    ),
                    onLogin = { _, _, _ -> },
                )
            }
        }
        compose.onNodeWithContentDescription("登录方式").assertDoesNotExist()
        compose.onNodeWithText("使用 Google 继续").assertExists()
        compose.onAllNodesWithText("使用 Apple 继续").assertCountEquals(0)
        compose.onAllNodesWithText("输入邮箱地址").assertCountEquals(0)
        compose.onAllNodesWithText("去注册").assertCountEquals(0)
    }

    @Test
    fun `saved phone keeps email first and strips duplicate +86 when switching to phone`() {
        compose.setContent {
            NexTheme {
                ConnectScreen(
                    Repository.UiState(
                        phase = Repository.Phase.Login,
                        connection = StoredConnection(origin = DefaultOrigin, account = "+86 13800000000"),
                        loginMethods = listOf("password", "sms"),
                        loginMethodsFor = DefaultOrigin,
                    ),
                    onLogin = { _, _, _ -> },
                )
            }
        }
        compose.onNodeWithText("输入邮箱地址").assertExists()
        compose.onNodeWithContentDescription("登录方式").assertDoesNotExist()
        compose.onNode(methodButton("手机号")).performClick()
        compose.onNode(headingText("手机号登录")).assertExists()
        compose.onNodeWithText("+86").assertExists()
        compose.onNodeWithText("13800000000").assertExists()
        compose.onNodeWithText("获取验证码").assertExists()
    }

    @Test
    fun `Step 2c displays verified phone B from choiceDisplay even when recreated with historical phone A`() {
        compose.setContent {
            NexTheme {
                ConnectScreen(
                    Repository.UiState(
                        phase = Repository.Phase.Login,
                        connection = StoredConnection(origin = DefaultOrigin, account = "+86 13800138000"),
                        choiceProvider = "phone",
                        choiceDisplay = "+86 139****9999",
                    ),
                    onLogin = { _, _, _ -> },
                )
            }
        }
        compose.onNode(headingText("首次使用此手机号")).assertExists()
        compose.onNodeWithText("+86 139****9999").assertExists()
        compose.onAllNodesWithText("138", substring = true).assertCountEquals(0)
        compose.onAllNodesWithText("13900139999", substring = true).assertCountEquals(0)
    }

    @Test
    fun `Step 2c phone falls back to generic label when choiceDisplay is missing even with historical phone`() {
        compose.setContent {
            NexTheme {
                ConnectScreen(
                    Repository.UiState(
                        phase = Repository.Phase.Login,
                        connection = StoredConnection(origin = DefaultOrigin, account = "+86 13800138000"),
                        choiceProvider = "phone",
                        choiceDisplay = null,
                    ),
                    onLogin = { _, _, _ -> },
                )
            }
        }
        compose.onNode(headingText("首次使用此手机号")).assertExists()
        compose.onNodeWithText("已验证手机号").assertExists()
        compose.onAllNodesWithText("138", substring = true).assertCountEquals(0)
    }

    @Test
    fun `NexBotRoot projects choiceDisplay for verified phone B when recreated over expired phone A`() {
        val server = MockWebServer()
        server.start()
        val origin = "http://127.0.0.1:${server.port}"
        val store = MemoryStore().apply {
            save(
                StoredConnection(
                    origin = origin,
                    publicCoreId = "core-1",
                    account = "+86 13800138000",
                    token = "expired-token",
                    sessionId = "s-old",
                    expiresAt = 1L,
                ),
            )
        }
        val repository = Repository(
            store = store,
            clientFactory = { CoreClient(it) },
        )
        try {
            val identityResponse = """{"version":1,"coreId":"core-1","loginRequired":true,"initialized":true,"loginMethods":["password","sms"]}"""
            server.enqueue(
                MockResponse()
                    .setResponseCode(200)
                    .setHeader("Content-Type", "application/json; charset=utf-8")
                    .setBody(identityResponse),
            )
            server.enqueue(
                MockResponse()
                    .setResponseCode(200)
                    .setHeader("Content-Type", "application/json; charset=utf-8")
                    .setBody("""{"transactionId":"tx-s","bindingToken":"bind-s","stepId":"step-s","challenge":"sms_otp","expiresAt":${System.currentTimeMillis() + 600_000},"resendAfterSeconds":60}"""),
            )
            server.enqueue(
                MockResponse()
                    .setResponseCode(200)
                    .setHeader("Content-Type", "application/json; charset=utf-8")
                    .setBody("""{"status":"choose_account","provider":"phone","transactionId":"tx-c","bindingToken":"bind-c","stepId":"step-c","expiresAt":${System.currentTimeMillis() + 600_000}}"""),
            )
            // For ConnectScreen's LaunchedEffect(origin) -> loadLoginMethods(origin) on mount.
            server.enqueue(
                MockResponse()
                    .setResponseCode(200)
                    .setHeader("Content-Type", "application/json; charset=utf-8")
                    .setBody(identityResponse),
            )
            var showRoot by mutableStateOf(false)
            compose.setContent {
                if (showRoot) NexBotRoot(repository)
            }
            repository.start()
            compose.waitUntil(timeoutMillis = 5_000) {
                repository.state.value.phase == Repository.Phase.Login
            }
            repository.sendSmsCode(origin, "13900139999")
            compose.waitUntil(timeoutMillis = 5_000) {
                repository.state.value.sms != null
            }
            repository.verifySmsCode(origin, "13900139999", "123456")
            compose.waitUntil(timeoutMillis = 5_000) {
                repository.state.value.choiceProvider == "phone"
            }

            // Mount NexBotRoot fresh while Repository holds pendingChoice for phone B
            // and historical connection still holds expired phone A.
            showRoot = true
            compose.onNode(headingText("首次使用此手机号")).assertExists()
            compose.onNodeWithText("+86 139****9999").assertExists()
            compose.onAllNodesWithText("+86 138****8000", substring = true).assertCountEquals(0)
            compose.onAllNodesWithText("13800138000", substring = true).assertCountEquals(0)

            compose.onNodeWithText("返回").performClick()
            compose.waitUntil(timeoutMillis = 5_000) {
                repository.state.value.choiceProvider == null
            }
            assertEquals(null, repository.state.value.choiceDisplay)
        } finally {
            repository.close()
            server.shutdown()
        }
    }

    @Test
    fun `new identity confirmation creates directly and Step 3 backs to Step 2c then Step 1`() {
        var registered = false
        var cancelled = false
        var linkedEmail = ""
        var linkedPassword = ""
        compose.setContent {
            NexTheme {
                ConnectScreen(
                    Repository.UiState(phase = Repository.Phase.Login, choiceProvider = "google"),
                    onLogin = { _, _, _ -> },
                    onLinkAccount = { email, password ->
                        linkedEmail = email
                        linkedPassword = password
                    },
                    onRegisterAccount = { registered = true },
                    onCancelChoice = { cancelled = true },
                )
            }
        }
        compose.onNode(headingText("首次使用此 Google 账号")).assertExists()
        compose.onNodeWithText("已验证 Google 账号").assertExists()
        compose.onNodeWithText("创建新账号会开启独立工作区，已有邮箱账号可选择绑定。").assertExists()

        // Step 2c -> Step 3
        compose.onNodeWithText("绑定已有邮箱账号").performClick()
        compose.onNode(headingText("绑定已有邮箱账号")).assertExists()
        compose.onNodeWithText("原账号邮箱").assertExists()
        compose.onNodeWithText("原账号密码").assertExists()
        compose.onNodeWithContentDescription("显示密码").assertExists().performClick()
        compose.onNodeWithContentDescription("隐藏密码").assertExists()
        val fields = compose.onAllNodes(hasSetTextAction())
        fields[0].performTextInput("owner@example.test")
        fields[1].performTextInput("secret123")
        compose.onNodeWithText("验证并绑定").performClick()
        compose.runOnIdle {
            assertEquals("owner@example.test", linkedEmail)
            assertEquals("secret123", linkedPassword)
        }

        // System back from Step 3 -> Step 2c (must NOT cancel choice yet)
        compose.runOnIdle { compose.activity.onBackPressedDispatcher.onBackPressed() }
        compose.onNode(headingText("首次使用此 Google 账号")).assertExists()
        compose.runOnIdle { assertFalse(cancelled) }

        // Direct single-click account creation on Step 2c (no second confirmation layer)
        compose.onNodeWithText("创建新账号").performClick()
        compose.runOnIdle { assertTrue(registered) }

        // System back from Step 2c -> cancels choice back to Step 1
        compose.runOnIdle { compose.activity.onBackPressedDispatcher.onBackPressed() }
        compose.runOnIdle { assertTrue(cancelled) }
    }

    @Test
    fun `renders the browser sign-in wait`() {
        compose.setContent {
            NexTheme {
                ConnectScreen(
                    Repository.UiState(phase = Repository.Phase.Login, browserLogin = "google"),
                    onLogin = { _, _, _ -> },
                )
            }
        }
        compose.onNode(headingText("Google 授权")).assertExists()
        compose.onNodeWithText("请在浏览器中完成 Google 授权").assertExists()
        compose.onNodeWithText("取消").assertExists()
        save("connect-browser")
    }

    @Test
    fun `login screen exposes pending cleanup retry button wired through Root to repository retry`() {
        val cleanupAttempts = java.util.concurrent.atomic.AtomicInteger(0)
        val store = object : ConnectionStore {
            private var pending = setOf("stale-ns")

            override fun loadPendingCleanupNamespaces(): Set<String> = pending

            override fun savePendingCleanupNamespaces(namespaces: Set<String>): Boolean {
                pending = namespaces.toSet()
                return true
            }

            override fun load(): StoredConnection? = null

            override fun save(connection: StoredConnection) = Unit

            override fun clear() = Unit
        }
        val repository = Repository(
            store = store,
            clientFactory = { throw java.io.IOException("offline") },
            onClearWorkspaceData = { _, _ -> cleanupAttempts.incrementAndGet() >= 2 },
        )
        try {
            repository.start()
            compose.setContent { NexBotRoot(repository) }
            compose.waitUntil(timeoutMillis = 5_000) {
                repository.state.value.phase == Repository.Phase.Login &&
                    repository.state.value.hasPendingCleanupRetry
            }
            compose.onNodeWithText("清理上一账号本地数据失败，请重试").assertExists()
            compose.onNodeWithText("重试清理").assertExists().performClick()
            compose.waitUntil(timeoutMillis = 5_000) {
                !repository.state.value.hasPendingCleanupRetry &&
                    repository.state.value.error == null
            }
            assertTrue(cleanupAttempts.get() >= 2)
            assertTrue(store.loadPendingCleanupNamespaces().isEmpty())
        } finally {
            repository.close()
        }
    }
}
