package com.nexorai.nexbot.ui

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import com.nexorai.nexbot.core.CoreException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.launch

/** One visit to registration on one Core. Never saved in a Bundle or the session store. */
internal class EmailRegistration {
    enum class Operation { SendCode, Create }

    var displayName by mutableStateOf("")
    var email by mutableStateOf("")
        private set
    var code by mutableStateOf("")
    var password by mutableStateOf("")
    var invite by mutableStateOf("")
    var inviteRequired by mutableStateOf(false)
        private set
    var resendAt by mutableLongStateOf(0L)
        private set
    var error by mutableStateOf<String?>(null)
    var operation by mutableStateOf<Operation?>(null)
        private set
    private var request: Job? = null
    private var closed = false

    val busy get() = operation != null
    val canSend get() = !closed && !busy && email.isNotBlank() && (!inviteRequired || invite.isNotBlank())
    val canCreate get() = canSend && displayName.isNotBlank() && code.length == 6 && password.isNotEmpty()

    fun editEmail(value: String) {
        if (value.trim() != email.trim()) {
            code = ""
            resendAt = 0L
        }
        email = value
        error = null
    }

    fun close() {
        closed = true
        request?.cancel()
        password = ""
        code = ""
        invite = ""
        displayName = ""
        email = ""
        error = null
        resendAt = 0L
        inviteRequired = false
    }

    fun sendCode(scope: CoroutineScope, send: suspend (email: String, invite: String?) -> Unit) {
        if (!canSend || System.currentTimeMillis() < resendAt) return
        runRequest(scope, Operation.SendCode, send) {
            code = ""
            resendAt = System.currentTimeMillis() + 60_000
        }
    }

    fun create(
        scope: CoroutineScope,
        register: suspend (name: String, email: String, code: String, password: String, invite: String?) -> Unit,
        onRegistered: (String) -> Unit,
    ) {
        if (!canCreate) return
        val name = displayName.trim()
        error = when {
            name.codePointCount(0, name.length) > 80 -> "昵称不能超过 80 个字符"
            password.codePointCount(0, password.length) < 8 -> "密码至少 8 个字符"
            password.toByteArray().size > 128 -> "密码过长，请缩短后重试"
            else -> null
        }
        if (error != null) return
        runRequest(scope, Operation.Create, { address, invitation ->
            register(name, address, code, password, invitation)
        }, onRegistered)
    }

    private fun runRequest(
        scope: CoroutineScope,
        action: Operation,
        execute: suspend (String, String?) -> Unit,
        success: (String) -> Unit,
    ) {
        if (closed || busy) return
        val address = email.trim()
        if (address.length > 254 || !EmailPattern.matches(address)) {
            error = "请输入有效的邮箱地址"
            return
        }
        val invitation = if (inviteRequired) invite.trim() else null
        operation = action
        error = null
        request = scope.launch {
            try {
                execute(address, invitation)
                ensureActive()
                if (!closed && address == email.trim()) success(address)
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: CoreException) {
                if (closed || address != email.trim()) return@launch
                if (failure.status == 409 && failure.code == "invite_required") {
                    inviteRequired = true
                    error = if (invitation == null) "请输入邀请码" else "请检查邀请码后重试"
                } else {
                    error = failure.message
                }
            } catch (_: Exception) {
                if (!closed) error = "无法连接 Core，请检查地址与网络"
            } finally {
                operation = null
            }
        }
    }

    private companion object {
        val EmailPattern = Regex("""[^\s@]+@(?:[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?\.)+[A-Za-z]{2,63}""")
    }
}
