package com.nexorai.nexbot.ui

import android.graphics.Bitmap
import android.graphics.Canvas
import androidx.activity.ComponentActivity
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.platform.UriHandler
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.assertIsSelected
import androidx.compose.ui.test.hasSetTextAction
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performTextInput
import com.nexorai.nexbot.core.ApprovalRow
import com.nexorai.nexbot.core.BotRow
import com.nexorai.nexbot.core.MessageRow
import com.nexorai.nexbot.data.ConnectionStore
import com.nexorai.nexbot.data.StoredConnection
import com.nexorai.nexbot.sync.Repository
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode
import java.io.File
import java.io.FileOutputStream
import kotlin.test.assertEquals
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
        save("connect")
    }

    @Test
    fun `defaults to email on the left, toggles password visibility, and switches to phone login`() {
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
                            loginMethods = listOf("sms", "password", "browser:google", "browser:apple", "apple"),
                            loginMethodsFor = DefaultOrigin,
                        ),
                        onLogin = { _, _, _ -> },
                    )
                }
            }
        }
        val emailTab = hasText("邮箱").and(SemanticsMatcher.expectValue(SemanticsProperties.Role, Role.Tab))
        val phoneTab = hasText("手机号").and(SemanticsMatcher.expectValue(SemanticsProperties.Role, Role.Tab))
        compose.onNode(emailTab).assertIsSelected()
        compose.onNodeWithText("输入邮箱地址").assertExists()
        compose.onNodeWithContentDescription("显示密码").assertExists().performClick()
        compose.onNodeWithContentDescription("隐藏密码").assertExists()
        compose.onNodeWithText("使用 Google 继续").assertExists()
        compose.onNodeWithText("使用 Apple 继续").assertExists()
        compose.onNodeWithText("去注册").assertExists().performClick()
        compose.onNodeWithText("注册 NexBot").assertExists()
        compose.onNode(emailTab).assertIsSelected()
        compose.onNodeWithText("昵称").assertExists()
        compose.onNodeWithText("邮箱验证码").assertExists()
        compose.onNodeWithText("创建账号").assertExists()
        compose.onNodeWithText("邀请码").assertDoesNotExist()
        compose.onNodeWithText("使用 Google 继续").assertExists()
        compose.onNodeWithText("使用 Apple 继续").assertExists()
        compose.onNodeWithText("隐私政策").performScrollTo().performClick()
        compose.runOnIdle { assertEquals(listOf("$DefaultOrigin/privacy.html"), opened) }
        compose.onNode(phoneTab).performScrollTo().performClick()
        compose.onNodeWithText("短信验证码").assertExists()
        compose.onNodeWithText("继续").assertExists()
        compose.onNodeWithText("直接登录").performScrollTo().performClick()
        compose.onNode(emailTab).assertIsSelected()
        save("connect-email")

        compose.onNode(phoneTab).performClick()
        compose.onNode(phoneTab).assertIsSelected()
        compose.onNodeWithText("+86").assertExists()
        compose.onNodeWithText("短信验证码").assertExists()
        compose.onNodeWithText("获取验证码").assertExists()
        compose.onAllNodesWithText("已有邮箱账号？用邮箱登录").assertCountEquals(0)
        compose.onNodeWithText("去注册").assertExists()
        save("connect-phone")

        compose.onNode(emailTab).performClick()
        compose.onNode(emailTab).assertIsSelected()
        compose.onNodeWithContentDescription("显示密码").assertExists()
    }

    @Test
    fun `email registration keeps a draft across tabs and returns to login with only the email`() {
        val origin = "https://other.example.test"
        var loginCount = 0
        var submitted = false
        compose.setContent {
            NexTheme {
                ConnectScreen(
                    Repository.UiState(
                        phase = Repository.Phase.Login,
                        connection = StoredConnection(origin = origin, account = ""),
                        loginMethods = listOf("password", "sms"), loginMethodsFor = origin,
                    ),
                    onLogin = { _, _, _ -> loginCount++ },
                    onRequestRegistrationCode = { core, address, invite ->
                        assertEquals(origin, core)
                        assertEquals("new@example.test", address)
                        assertEquals(null, invite)
                    },
                    onRegisterEmail = { core, name, address, code, password, invite ->
                        assertEquals(origin, core)
                        assertEquals("林", name)
                        assertEquals("new@example.test", address)
                        assertEquals("012345", code)
                        assertEquals(" synthetic ", password)
                        assertEquals(null, invite)
                        submitted = true
                    },
                )
            }
        }
        val fields = compose.onAllNodes(hasSetTextAction())
        compose.onNodeWithText("去注册").performClick()
        fields[0].performTextInput("林")
        fields[1].performTextInput("new@example.test")
        compose.onNodeWithText("获取验证码").performClick()
        compose.onNodeWithText("秒后重发", substring = true).assertExists()
        fields[2].performTextInput("012345")
        fields[3].performTextInput(" synthetic ")
        compose.onNodeWithText("手机号").performScrollTo().performClick()
        fields[0].performTextInput("13800000000")
        compose.onNodeWithText("邮箱").performClick()
        compose.onNodeWithText("秒后重发", substring = true).assertExists()
        compose.onNodeWithText("创建账号").performScrollTo().performClick()
        compose.onNodeWithText("注册成功").assertExists()
        compose.onAllNodes(hasSetTextAction()).assertCountEquals(0)
        compose.onNodeWithText("返回 NexBot 登录").performClick()
        compose.onNodeWithText("new@example.test").assertExists()
        compose.onNodeWithText("输入密码").assertExists()
        compose.runOnIdle {
            assertTrue(submitted)
            assertEquals(0, loginCount)
        }
        compose.onNodeWithText("去注册").performClick()
        compose.runOnIdle { compose.activity.onBackPressedDispatcher.onBackPressed() }
        compose.onNodeWithText("登录 NexBot").assertExists()
    }

    @Test
    fun `degrades cleanly when Core offers only SMS or only browser sign-in`() {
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
        compose.onNodeWithText("+86").assertExists()
        compose.onNodeWithText("获取验证码").assertExists()
        compose.onAllNodesWithText("邮箱").assertCountEquals(0)
        compose.onAllNodesWithText("使用 Google 继续").assertCountEquals(0)
    }

    @Test
    fun `browser-only methods hide tabs, forms, and divider`() {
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
        compose.onNodeWithText("使用 Google 继续").assertExists()
        compose.onAllNodesWithText("使用 Apple 继续").assertCountEquals(0)
        compose.onAllNodesWithText("或").assertCountEquals(0)
        compose.onAllNodesWithText("邮箱").assertCountEquals(0)
        compose.onAllNodesWithText("手机号").assertCountEquals(0)
        compose.onNodeWithText("去注册").assertExists()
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
        compose.onNode(hasText("邮箱").and(SemanticsMatcher.expectValue(SemanticsProperties.Role, Role.Tab))).assertIsSelected()
        compose.onNodeWithText("手机号").performClick()
        compose.onNodeWithText("+86").assertExists()
        compose.onNodeWithText("13800000000").assertExists()
        compose.onNodeWithText("获取验证码").assertExists()
    }

    @Test
    fun `registration warns about the empty workspace and requires a second click`() {
        var registered = false
        compose.setContent {
            NexTheme {
                ConnectScreen(
                    Repository.UiState(phase = Repository.Phase.Login, choiceProvider = "google"),
                    onLogin = { _, _, _ -> },
                    onRegisterAccount = { registered = true },
                )
            }
        }
        compose.onNodeWithText("用原邮箱登录并绑定").performClick()
        compose.onNodeWithText("原账号邮箱").assertExists()
        compose.onNodeWithText("原账号密码").assertExists()
        compose.onNodeWithText("返回选择").performClick()
        compose.onNodeWithText("注册新账号").performClick()
        compose.onNodeWithText("空白工作区", substring = true).assertExists()
        compose.onNodeWithText("改为绑定原账号").assertExists()
        compose.runOnIdle { assertTrue(!registered) }
        compose.onNodeWithText("确认注册新账号").performClick()
        compose.runOnIdle { assertTrue(registered) }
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
