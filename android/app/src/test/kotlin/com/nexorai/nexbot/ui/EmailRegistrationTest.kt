package com.nexorai.nexbot.ui

import com.nexorai.nexbot.core.CoreException
import com.nexorai.nexbot.core.EmailRegisterResult
import com.nexorai.nexbot.core.SessionInfo
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.withContext
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

class EmailRegistrationTest {
    private var now = 1_000_000L

    private fun draft(initialResendAt: Long = 0L) = EmailRegistration(
        email = " new@example.test ",
        initialResendAt = initialResendAt,
        clock = { now },
    ).apply {
        code = "012345"
        password = " synthetic "
        passwordConfirm = " synthetic "
    }

    @Test
    fun `validates code, password length, UTF-8 byte cap, and password confirmation`() = runTest {
        val form = draft()
        assertEquals("new@example.test", form.email)

        form.code = "12345"
        assertFalse(form.canCreate)
        form.create(this, { _, _, _, _ -> error("Unexpected request") }) { error("Unexpected result") }
        assertEquals("请输入 6 位验证码", form.error)

        form.code = "012345"
        form.password = "1234567"
        form.passwordConfirm = "1234567"
        form.create(this, { _, _, _, _ -> error("Unexpected request") }) { error("Unexpected result") }
        assertEquals("密码至少 8 个字符", form.error)

        val tooLong = "密".repeat(43) // 129 UTF-8 bytes
        form.password = tooLong
        form.passwordConfirm = tooLong
        form.create(this, { _, _, _, _ -> error("Unexpected request") }) { error("Unexpected result") }
        assertEquals("密码过长，请缩短后重试", form.error)

        form.password = "password123"
        form.passwordConfirm = ""
        assertFalse(form.canCreate)
        form.create(this, { _, _, _, _ -> error("Unexpected request") }) { error("Unexpected result") }
        assertEquals("请再次输入密码", form.error)

        form.passwordConfirm = "password456"
        assertTrue(form.canCreate)
        form.create(this, { _, _, _, _ -> error("Unexpected request") }) { error("Unexpected result") }
        assertEquals("两次输入的密码不一致", form.error)
    }

    @Test
    fun `respects initial cooldown, resets countdown on resend, and delivers register result`() = runTest {
        val form = draft(initialResendAt = now + 60_000L)
        var sends = 0
        form.sendCode(this) { sends++ }
        testScheduler.runCurrent()
        assertEquals(0, sends)

        now += 60_000L
        form.sendCode(this) { address ->
            assertEquals("new@example.test", address)
            sends++
        }
        form.sendCode(this) { sends++ }
        testScheduler.runCurrent()
        assertEquals(1, sends)
        assertEquals("", form.code)
        assertEquals(now + 60_000L, form.resendAt)

        form.code = "654321"
        val received = mutableListOf<EmailRegisterResult>()
        val signedIn = EmailRegisterResult.SignedIn(
            session = SessionInfo(token = "tok", sessionId = "sid", coreId = "c", expiresAt = now + 3_600_000L),
            needsNickname = true,
        )
        form.create(this, { email, code, password, confirm ->
            assertEquals("new@example.test", email)
            assertEquals("654321", code)
            assertEquals(" synthetic ", password)
            assertEquals(" synthetic ", confirm)
            signedIn
        }) { received += it }
        testScheduler.runCurrent()
        assertEquals(listOf<EmailRegisterResult>(signedIn), received)
        assertNull(form.error)

        form.create(this, { _, _, _, _ -> EmailRegisterResult.AutoLoginFailed }) { received += it }
        testScheduler.runCurrent()
        assertEquals(EmailRegisterResult.AutoLoginFailed, received.last())

        val localFailed = EmailRegisterResult.LocalLoginFailed("账号已创建，本地登录未完成，请输入密码登录", needsCleanupRetry = false)
        form.create(this, { _, _, _, _ -> localFailed }) { received += it }
        testScheduler.runCurrent()
        assertEquals(localFailed, received.last())
    }

    @Test
    fun `surfaces CoreException messages and ignores late completion after close`() = runTest {
        val form = draft()
        form.create(this, { _, _, _, _ -> throw CoreException(400, "验证码错误") }) { error("Unexpected success") }
        testScheduler.runCurrent()
        assertEquals("验证码错误", form.error)

        val finish = CompletableDeferred<EmailRegisterResult>()
        var delivered = false
        form.create(this, { _, _, _, _ -> withContext(NonCancellable) { finish.await() } }) { delivered = true }
        testScheduler.runCurrent()
        assertTrue(form.busy)
        form.create(this, { _, _, _, _ -> EmailRegisterResult.AutoLoginFailed }) { delivered = true }
        form.close()
        finish.complete(EmailRegisterResult.AutoLoginFailed)
        testScheduler.advanceUntilIdle()
        assertFalse(delivered)
        assertEquals("", form.password)
        assertEquals("", form.passwordConfirm)
        assertEquals("", form.code)
    }
}
