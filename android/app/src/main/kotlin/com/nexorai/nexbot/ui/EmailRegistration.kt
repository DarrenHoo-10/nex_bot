package com.nexorai.nexbot.ui

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import com.nexorai.nexbot.core.CoreException
import com.nexorai.nexbot.core.EmailRegisterResult
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.launch

private val EmailPattern = Regex("""[^\s@]+@(?:[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?\.)+[A-Za-z]{2,63}""")

internal fun isValidEmail(value: String): Boolean {
    val trimmed = value.trim()
    if (trimmed.isEmpty() || trimmed.length > 254) return false
    if (trimmed.any { it.code in 0..0x1f || it.code == 0x7f }) return false
    return EmailPattern.matches(trimmed)
}

/**
 * Step 2b (create account) form state for one confirmed email address.
 * Never saved in a Bundle or the session store.
 */
internal class EmailRegistration(
    email: String,
    initialResendAt: Long = 0L,
    private val clock: () -> Long = System::currentTimeMillis,
) {
    enum class Operation { SendCode, Create }

    val email: String = email.trim()
    var code by mutableStateOf("")
    var password by mutableStateOf("")
    var passwordConfirm by mutableStateOf("")
    var resendAt by mutableLongStateOf(initialResendAt)
        private set
    var error by mutableStateOf<String?>(null)
    var operation by mutableStateOf<Operation?>(null)
        private set
    private var request: Job? = null
    private var closed = false

    val busy: Boolean get() = operation != null
    val canSend: Boolean get() = !closed && !busy && email.isNotBlank()
    val canCreate: Boolean
        get() = !closed && !busy && email.isNotBlank() && code.length == 6 &&
            password.isNotEmpty() && passwordConfirm.isNotEmpty()

    fun close() {
        closed = true
        request?.cancel()
        request = null
        password = ""
        passwordConfirm = ""
        code = ""
        error = null
        resendAt = 0L
    }

    fun sendCode(scope: CoroutineScope, send: suspend (email: String) -> Unit) {
        if (!canSend || clock() < resendAt) return
        if (!isValidEmail(email)) {
            error = "请输入有效的邮箱地址"
            return
        }
        operation = Operation.SendCode
        error = null
        request = scope.launch {
            try {
                send(email)
                ensureActive()
                if (!closed) {
                    code = ""
                    resendAt = clock() + RESEND_COOLDOWN_MS
                }
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: CoreException) {
                if (!closed) error = failure.message
            } catch (_: Exception) {
                if (!closed) error = "无法连接 Core，请检查地址与网络"
            } finally {
                if (operation == Operation.SendCode) operation = null
            }
        }
    }

    fun create(
        scope: CoroutineScope,
        register: suspend (email: String, code: String, password: String, passwordConfirm: String) -> EmailRegisterResult,
        onResult: (EmailRegisterResult) -> Unit,
    ) {
        if (closed || busy) return
        val trimmedCode = code.trim()
        val validationError = when {
            !isValidEmail(email) -> "请输入有效的邮箱地址"
            trimmedCode.length != 6 || !trimmedCode.all { it in '0'..'9' } -> "请输入 6 位验证码"
            password.codePointCount(0, password.length) < 8 -> "密码至少 8 个字符"
            password.toByteArray(Charsets.UTF_8).size > 128 -> "密码过长，请缩短后重试"
            passwordConfirm.isEmpty() -> "请再次输入密码"
            password != passwordConfirm -> "两次输入的密码不一致"
            else -> null
        }
        if (validationError != null) {
            error = validationError
            return
        }
        operation = Operation.Create
        error = null
        val submittedPassword = password
        val submittedConfirm = passwordConfirm
        request = scope.launch {
            try {
                val result = register(email, trimmedCode, submittedPassword, submittedConfirm)
                ensureActive()
                if (!closed) onResult(result)
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: CoreException) {
                if (!closed) error = failure.message
            } catch (_: Exception) {
                if (!closed) error = "无法连接 Core，请检查地址与网络"
            } finally {
                if (operation == Operation.Create) operation = null
            }
        }
    }

    private companion object {
        const val RESEND_COOLDOWN_MS = 60_000L
    }
}
