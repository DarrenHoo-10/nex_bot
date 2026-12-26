package com.nexorai.nexbot.ui

import com.nexorai.nexbot.core.CoreException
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
    private fun draft() = EmailRegistration().apply {
        displayName = " 小林 "
        editEmail(" new@example.test ")
        password = " synthetic "
        code = "012345"
    }

    @Test
    fun `only a typed invite conflict unlocks invite on both requests`() = runTest {
        val form = draft()
        for (failure in listOf(
            CoreException(409, "已注册"),
            CoreException(401, "验证码错误", "invite_required"),
            CoreException(429, "稍后重试"),
        )) {
            form.create(this, { _, _, _, _, _ -> throw failure }) { error("Unexpected success") }
            testScheduler.runCurrent()
            assertFalse(form.inviteRequired)
            assertEquals(failure.message, form.error)
        }
        form.sendCode(this) { email, invite ->
            assertEquals("new@example.test", email)
            assertNull(invite)
            throw CoreException(409, "旧提示", "invite_required")
        }
        testScheduler.runCurrent()
        assertTrue(form.inviteRequired)
        assertFalse(form.canSend)
        assertFalse(form.canCreate)
        form.invite = " example "
        form.sendCode(this) { _, invite -> assertEquals("example", invite) }
        testScheduler.runCurrent()
        assertEquals("", form.code)
        form.code = "654321"
        var completed = false
        form.create(this, { name, _, _, password, invite ->
            assertEquals("小林", name)
            assertEquals(" synthetic ", password)
            assertEquals("example", invite)
        }) { completed = true }
        testScheduler.runCurrent()
        assertTrue(completed)
    }

    @Test
    fun `cooldown starts on acceptance and changing the address clears the code`() = runTest {
        val form = draft()
        var sends = 0
        val before = System.currentTimeMillis()
        form.sendCode(this) { _, _ -> sends++ }
        form.sendCode(this) { _, _ -> sends++ }
        testScheduler.runCurrent()
        assertTrue(form.resendAt >= before + 60_000)
        form.sendCode(this) { _, _ -> sends++ }
        testScheduler.runCurrent()
        assertEquals(1, sends)
        form.code = "123456"
        form.editEmail("another@example.test")
        assertEquals("", form.code)
        assertEquals(0L, form.resendAt)
        assertFalse(form.canCreate)
    }

    @Test
    fun `leaving cancels creation and ignores a late completion`() = runTest {
        val form = draft()
        val finish = CompletableDeferred<Unit>()
        var created = false
        form.create(this, { _, _, _, _, _ -> withContext(NonCancellable) { finish.await() } }) { created = true }
        testScheduler.runCurrent()
        assertTrue(form.busy)
        form.create(this, { _, _, _, _, _ -> }) { created = true }
        form.close()
        finish.complete(Unit)
        testScheduler.advanceUntilIdle()
        assertFalse(created)
        assertEquals("", form.password)
        assertEquals("", form.code)
        assertEquals("", form.invite)
    }
}
