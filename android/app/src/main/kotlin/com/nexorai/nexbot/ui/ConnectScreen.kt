package com.nexorai.nexbot.ui

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.scale
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.graphics.vector.PathParser
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.DpOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.nexorai.nexbot.core.CoreException
import com.nexorai.nexbot.core.CoreOrigin
import com.nexorai.nexbot.core.EmailContinueResult
import com.nexorai.nexbot.core.EmailRegisterResult
import com.nexorai.nexbot.sync.Repository
import java.util.Locale
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.launch

const val DefaultOrigin = "https://bot.nexorai.com.cn"

private const val ModePassword = "password"
private const val ModeSms = "sms"
private const val AutoLoginFailedMessage = "账号已创建，请输入密码登录"

private val ChinaPhonePrefix = Regex("^\\+86\\s*")
private val ChinaMobilePattern = Regex("^1[3-9]\\d{9}$")

private fun stripChinaPhonePrefix(raw: String): String = raw.replaceFirst(ChinaPhonePrefix, "")

internal fun normalizeChinaPhone(raw: String): String =
    stripChinaPhonePrefix(raw.trim()).filter { it in '0'..'9' }.take(11)

internal fun isValidChinaPhone(digits: String): Boolean =
    ChinaMobilePattern.matches(digits)

private enum class AuthMethod(val label: String) {
    Email("邮箱"),
    Phone("手机号"),
    Google("Google"),
    Apple("Apple"),
}

private enum class EmailStep { Entry, Login, Register }

private enum class ChoicePage { Choose, Link }

/**
 * Unified sign-in and registration card aligned with `docs/design/auth-flow-prototype.html`:
 *
 * - Step 1 (`登录或注册 NexBot`): in-app rounded method dropdown (hidden when only 1 method
 *   is offered) switching between email continue, SMS OTP (only when `"sms"` is enabled),
 *   Google, and Apple browser authorization.
 * - Step 2a (`输入密码`): password sign-in for an existing email.
 * - Step 2b (`创建账号`): 6-digit email verification code + password + confirm password,
 *   auto-signing in directly to the workspace (or falling back to Step 2a if auto-login fails).
 * - External auth wait: spinner + browser authorization message + cancel.
 * - Step 2c (`首次使用此...`): single-screen new-identity confirmation (create new account
 *   directly or go to Step 3 to bind an existing email account).
 * - Step 3 (`绑定已有邮箱账号`): email + password binding form.
 */
@Composable
fun ConnectScreen(
    state: Repository.UiState,
    onLogin: (String, String, String) -> Unit,
    onContinueEmail: suspend (origin: String, email: String) -> EmailContinueResult =
        { _, email -> EmailContinueResult.Login(email) },
    onLoadMethods: (String) -> Unit = {},
    onSendCode: (String, String) -> Unit = { _, _ -> },
    onVerifyCode: (String, String, String) -> Unit = { _, _, _ -> },
    onBrowserLogin: (String, String) -> Unit = { _, _ -> },
    onCancelBrowser: () -> Unit = {},
    onLinkAccount: (String, String) -> Unit = { _, _ -> },
    onRegisterAccount: () -> Unit = {},
    onCancelChoice: () -> Unit = {},
    onRetryCleanup: () -> Unit = {},
    onRequestRegistrationCode: suspend (origin: String, email: String) -> Unit =
        { _, _ -> error("Registration unavailable") },
    onRegisterEmail: suspend (
        origin: String,
        email: String,
        code: String,
        password: String,
        passwordConfirm: String,
    ) -> EmailRegisterResult = { _, _, _, _, _ -> error("Registration unavailable") },
    onResetAuthForm: (clearSms: Boolean) -> Unit = {},
) {
    val extra = LocalNexExtra.current
    val uriHandler = LocalUriHandler.current
    val isDark = MaterialTheme.colorScheme.surface.luminance() < 0.5f
    val inputShape = RoundedCornerShape(12.dp)
    val inputBorder = MaterialTheme.colorScheme.onSurface.copy(alpha = 0.15f)
    val inputBackground = if (isDark) MaterialTheme.colorScheme.surfaceVariant else MaterialTheme.colorScheme.surface

    val savedOrigin = state.connection?.origin?.takeIf { it.isNotBlank() } ?: DefaultOrigin
    var origin by rememberSaveable { mutableStateOf(savedOrigin) }
    val savedAccount = if (origin == savedOrigin) state.connection?.account.orEmpty() else ""
    val savedEmail = '@' in savedAccount

    val choice = state.choiceProvider
    val waiting = state.browserLogin

    var account by remember(origin) { mutableStateOf(if (savedEmail) savedAccount else "") }
    var activeEmail by remember(origin) { mutableStateOf("") }
    var password by remember(origin, choice, waiting) { mutableStateOf("") }
    var phone by remember(origin) { mutableStateOf(if (savedEmail) "" else normalizeChinaPhone(savedAccount)) }
    var smsCode by remember(origin, choice, waiting) { mutableStateOf("") }
    var sendingSms by remember(origin, choice, waiting) { mutableStateOf(false) }
    var phoneError by remember(origin, choice, waiting) { mutableStateOf<String?>(null) }

    var emailStep by remember(origin, choice, waiting) { mutableStateOf(EmailStep.Entry) }
    var registration by remember(origin, choice, waiting) { mutableStateOf<EmailRegistration?>(null) }
    var continueError by remember(origin, choice, waiting) { mutableStateOf<String?>(null) }
    var autoLoginNotice by remember(origin, choice, waiting) { mutableStateOf<String?>(null) }
    var continuingEmail by remember(origin, choice, waiting) { mutableStateOf(false) }
    var continueJob by remember(origin) { mutableStateOf<Job?>(null) }
    var continueAttempt by remember(origin) { mutableLongStateOf(0L) }

    var selectedMethodOverride by remember(origin) { mutableStateOf<AuthMethod?>(null) }
    var methodMenuExpanded by remember(origin, choice, waiting) { mutableStateOf(false) }

    var loginPasswordVisible by remember(origin, choice, waiting, emailStep) { mutableStateOf(false) }
    var regPasswordVisible by remember(origin, choice, waiting, emailStep) { mutableStateOf(false) }
    var regPasswordConfirmVisible by remember(origin, choice, waiting, emailStep) { mutableStateOf(false) }

    var serverOpen by rememberSaveable { mutableStateOf(false) }
    var serverDraft by rememberSaveable { mutableStateOf(origin) }

    val scope = rememberCoroutineScope()

    fun cancelContinue() {
        continueAttempt++
        continueJob?.cancel()
        continueJob = null
        continuingEmail = false
    }

    // Dispose in-flight email continue and wipe registration secrets on origin/branch change or exit.
    DisposableEffect(origin) {
        onDispose { cancelContinue() }
    }
    DisposableEffect(registration) {
        val current = registration
        onDispose { current?.close() }
    }
    LaunchedEffect(choice, waiting) {
        if (choice != null || waiting != null) {
            cancelContinue()
            methodMenuExpanded = false
        }
    }
    LaunchedEffect(origin) {
        onLoadMethods(origin)
    }
    LaunchedEffect(state.busy) {
        if (!state.busy) sendingSms = false
    }

    val methods = if (state.loginMethodsFor == origin) state.loginMethods else emptyList()
    val availableMethods = remember(methods) {
        buildList {
            val hasSms = ModeSms in methods
            val hasGoogle = "browser:google" in methods
            val hasApple = "browser:apple" in methods
            val hasPassword = ModePassword in methods || (!hasSms && !hasGoogle && !hasApple)
            if (hasPassword) add(AuthMethod.Email)
            if (hasSms) add(AuthMethod.Phone)
            if (hasGoogle) add(AuthMethod.Google)
            if (hasApple) add(AuthMethod.Apple)
        }
    }
    val selectedMethod = selectedMethodOverride?.takeIf { it in availableMethods } ?: availableMethods.first()

    val draft = registration?.takeIf { emailStep == EmailStep.Register }
    val busy = state.busy || continuingEmail || draft?.busy == true

    LaunchedEffect(busy) {
        if (busy) methodMenuExpanded = false
    }

    fun returnToEntry(clearSms: Boolean = false) {
        cancelContinue()
        registration?.close()
        registration = null
        password = ""
        loginPasswordVisible = false
        regPasswordVisible = false
        regPasswordConfirmVisible = false
        continueError = null
        phoneError = null
        autoLoginNotice = null
        if (clearSms) {
            smsCode = ""
            sendingSms = false
        }
        emailStep = EmailStep.Entry
        onResetAuthForm(clearSms)
    }

    BackHandler(enabled = choice == null && !serverOpen && (waiting != null || emailStep != EmailStep.Entry)) {
        when {
            waiting != null -> onCancelBrowser()
            !busy && emailStep != EmailStep.Entry -> returnToEntry(clearSms = false)
        }
    }

    val sms = state.sms
    val activeSms = sms?.takeIf {
        it.origin == origin && normalizeChinaPhone(it.account) == normalizeChinaPhone(phone)
    }
    val resendAt = when {
        draft != null -> draft.resendAt
        emailStep == EmailStep.Entry && selectedMethod == AuthMethod.Phone -> activeSms?.resendAt
        else -> null
    }
    val smsCodeSent = activeSms != null
    var now by remember(resendAt) { mutableLongStateOf(System.currentTimeMillis()) }
    LaunchedEffect(resendAt) {
        val until = resendAt ?: return@LaunchedEffect
        while (now < until) {
            delay(1_000)
            now = System.currentTimeMillis()
        }
    }
    val resendIn = ((resendAt ?: 0L) - now + 999).coerceAtLeast(0L) / 1_000

    val canSendSms = !busy && resendIn == 0L
    val canResendEmail = !busy && resendIn == 0L && draft?.canSend == true

    fun submitEmailContinue() {
        if (busy) return
        val address = account.trim().lowercase(Locale.ROOT)
        if (!isValidEmail(address)) {
            continueError = "请输入有效的邮箱地址"
            return
        }
        account = address
        continueError = null
        phoneError = null
        autoLoginNotice = null
        onResetAuthForm(false)
        val targetOrigin = origin
        val attempt = ++continueAttempt
        continuingEmail = true
        continueJob?.cancel()
        continueJob = scope.launch {
            try {
                val result = onContinueEmail(targetOrigin, address)
                ensureActive()
                if (attempt != continueAttempt || origin != targetOrigin) return@launch
                account = result.email
                activeEmail = result.email
                password = ""
                loginPasswordVisible = false
                when (result) {
                    is EmailContinueResult.Login -> {
                        registration?.close()
                        registration = null
                        emailStep = EmailStep.Login
                    }
                    is EmailContinueResult.Register -> {
                        registration?.close()
                        registration = EmailRegistration(
                            email = result.email,
                            initialResendAt = System.currentTimeMillis() + result.resendAfterSeconds.coerceAtLeast(0) * 1_000L,
                        )
                        regPasswordVisible = false
                        regPasswordConfirmVisible = false
                        emailStep = EmailStep.Register
                    }
                }
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: CoreException) {
                if (attempt == continueAttempt && origin == targetOrigin) {
                    continueError = failure.message
                }
            } catch (_: Exception) {
                if (attempt == continueAttempt && origin == targetOrigin) {
                    continueError = "无法连接 Core，请检查地址与网络"
                }
            } finally {
                if (attempt == continueAttempt) {
                    continuingEmail = false
                    continueJob = null
                }
            }
        }
    }

    fun submitEmailLogin() {
        if (busy || password.isEmpty()) return
        loginPasswordVisible = false
        autoLoginNotice = null
        onLogin(origin, activeEmail.ifBlank { account.trim() }, password)
    }

    fun resendEmailCode() {
        val currentDraft = draft ?: return
        if (!canResendEmail) return
        regPasswordVisible = false
        regPasswordConfirmVisible = false
        val targetOrigin = origin
        currentDraft.sendCode(scope) { address -> onRequestRegistrationCode(targetOrigin, address) }
    }

    fun submitEmailRegister() {
        val currentDraft = draft ?: return
        if (busy) return
        regPasswordVisible = false
        regPasswordConfirmVisible = false
        val targetOrigin = origin
        currentDraft.create(
            scope = scope,
            register = { address, otp, secret, confirm ->
                onRegisterEmail(targetOrigin, address, otp, secret, confirm)
            },
        ) { result ->
            if (origin != targetOrigin) return@create
            when (result) {
                is EmailRegisterResult.SignedIn -> {
                    currentDraft.close()
                    registration = null
                }
                EmailRegisterResult.AutoLoginFailed -> {
                    val confirmedEmail = currentDraft.email
                    currentDraft.close()
                    registration = null
                    account = confirmedEmail
                    activeEmail = confirmedEmail
                    password = ""
                    loginPasswordVisible = false
                    autoLoginNotice = AutoLoginFailedMessage
                    emailStep = EmailStep.Login
                    onResetAuthForm(false)
                }
                is EmailRegisterResult.LocalLoginFailed -> {
                    val confirmedEmail = currentDraft.email
                    currentDraft.close()
                    registration = null
                    account = confirmedEmail
                    activeEmail = confirmedEmail
                    password = ""
                    loginPasswordVisible = false
                    autoLoginNotice = result.message
                    emailStep = EmailStep.Login
                    if (!result.needsCleanupRetry) {
                        onResetAuthForm(false)
                    }
                }
            }
        }
    }

    fun validatePhone(): String? {
        val digits = normalizeChinaPhone(phone)
        if (!isValidChinaPhone(digits)) {
            phoneError = "请输入有效的 11 位中国大陆手机号"
            return null
        }
        phone = digits
        phoneError = null
        return digits
    }

    fun sendSms() {
        if (!canSendSms) return
        val digits = validatePhone() ?: return
        if (state.error != null) onResetAuthForm(false)
        sendingSms = true
        smsCode = ""
        onSendCode(origin, digits)
    }

    fun submitPhone() {
        if (busy) return
        val digits = validatePhone() ?: return
        if (!smsCodeSent) {
            sendSms()
            return
        }
        val trimmedCode = smsCode.trim()
        if (trimmedCode.length != 6 || !trimmedCode.all { it in '0'..'9' }) {
            phoneError = "请输入 6 位短信验证码"
            return
        }
        if (state.error != null) onResetAuthForm(false)
        sendingSms = false
        onVerifyCode(origin, digits, trimmedCode)
    }

    val openTerms = { runCatching { uriHandler.openUri(legalUrl(origin, "/terms.html")) }; Unit }
    val openPrivacy = { runCatching { uriHandler.openUri(legalUrl(origin, "/privacy.html")) }; Unit }

    val scroll = rememberScrollState()
    LaunchedEffect(emailStep, choice, waiting, origin) { scroll.scrollTo(0) }

    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(extra.loginBackground)
            .safeDrawingPadding()
            .imePadding(),
        contentAlignment = Alignment.Center,
    ) {
        Column(
            modifier = Modifier
                .verticalScroll(scroll)
                .padding(horizontal = 24.dp, vertical = 32.dp)
                .widthIn(max = 410.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Surface(
                shape = RoundedCornerShape(22.dp),
                color = MaterialTheme.colorScheme.surface,
                border = BorderStroke(1.dp, MaterialTheme.colorScheme.outline),
                shadowElevation = 8.dp,
                modifier = Modifier.fillMaxWidth(),
            ) {
                Column(modifier = Modifier.padding(horizontal = 24.dp, vertical = 26.dp)) card@{
                    if (choice != null) {
                        AccountChoiceForm(
                            provider = choice,
                            verifiedDisplay = state.choiceDisplay,
                            initialEmail = account,
                            busy = state.busy,
                            error = state.error,
                            isDark = isDark,
                            serverOpen = serverOpen,
                            inputShape = inputShape,
                            inputBorder = inputBorder,
                            inputBackground = inputBackground,
                            onLink = onLinkAccount,
                            onRegister = onRegisterAccount,
                            onCancel = onCancelChoice,
                        )
                        return@card
                    }

                    if (waiting != null) {
                        BrowserWait(
                            provider = waiting,
                            inputShape = inputShape,
                            inputBorder = inputBorder,
                            onCancel = onCancelBrowser,
                        )
                        return@card
                    }

                    when (emailStep) {
                        EmailStep.Entry -> {
                            Row(
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(11.dp),
                            ) {
                                NexMark(38.dp)
                                Text(
                                    "登录或注册 NexBot",
                                    fontSize = 21.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    color = MaterialTheme.colorScheme.onBackground,
                                    modifier = Modifier.semantics { heading() },
                                )
                            }

                            if (state.phase == Repository.Phase.Starting) {
                                Spacer(Modifier.height(14.dp))
                                Row(verticalAlignment = Alignment.CenterVertically) {
                                    CircularProgressIndicator(modifier = Modifier.size(12.dp), strokeWidth = 1.5.dp)
                                    Spacer(Modifier.size(8.dp))
                                    Text(
                                        "正在检查登录状态…",
                                        fontSize = 12.sp,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                }
                            }
                            state.notice?.let { notice ->
                                Spacer(Modifier.height(12.dp))
                                AuthErrorBanner(notice, isDark)
                            }

                            Spacer(Modifier.height(18.dp))

                            if (availableMethods.size > 1) {
                                AuthMethodDropdown(
                                    methods = availableMethods,
                                    selected = selectedMethod,
                                    expanded = methodMenuExpanded,
                                    enabled = !busy,
                                    isDark = isDark,
                                    shape = inputShape,
                                    borderColor = inputBorder,
                                    containerColor = inputBackground,
                                    onExpandedChange = { methodMenuExpanded = it },
                                    onSelect = { next ->
                                        methodMenuExpanded = false
                                        if (next != selectedMethod) {
                                            selectedMethodOverride = next
                                            continueError = null
                                            phoneError = null
                                            onResetAuthForm(false)
                                        }
                                    },
                                )
                                Spacer(Modifier.height(14.dp))
                            }

                            val entryError = when (selectedMethod) {
                                AuthMethod.Email -> continueError
                                AuthMethod.Phone -> phoneError
                                else -> null
                            } ?: state.error
                                ?: if (state.hasPendingCleanupRetry) "退出清理未完成，请重试" else null

                            when (selectedMethod) {
                                AuthMethod.Email -> {
                                    NexField(
                                        value = account,
                                        onValueChange = {
                                            account = it
                                            continueError = null
                                            autoLoginNotice = null
                                            if (state.error != null) onResetAuthForm(false)
                                        },
                                        label = "邮箱",
                                        placeholder = "输入邮箱地址",
                                        enabled = !busy,
                                        shape = inputShape,
                                        borderColor = if (continueError != null) MaterialTheme.colorScheme.error else inputBorder,
                                        containerColor = inputBackground,
                                        keyboardOptions = KeyboardOptions(
                                            keyboardType = KeyboardType.Email,
                                            imeAction = ImeAction.Done,
                                        ),
                                        keyboardActions = KeyboardActions(onDone = { submitEmailContinue() }),
                                    )
                                    entryError?.let { error ->
                                        Spacer(Modifier.height(14.dp))
                                        AuthErrorBanner(error, isDark)
                                    }
                                    Spacer(Modifier.height(16.dp))
                                    NexButton(
                                        text = if (continuingEmail) "正在继续…" else "继续",
                                        onClick = { submitEmailContinue() },
                                        enabled = !busy,
                                        shape = inputShape,
                                        modifier = Modifier.fillMaxWidth(),
                                    )
                                }

                                AuthMethod.Phone -> {
                                    NexField(
                                        value = phone,
                                        onValueChange = { value ->
                                            val next = normalizeChinaPhone(value)
                                            if (sms != null && normalizeChinaPhone(sms.account) != next) smsCode = ""
                                            phone = next
                                            phoneError = null
                                            if (state.error != null) onResetAuthForm(false)
                                        },
                                        label = "手机号",
                                        placeholder = "输入手机号",
                                        enabled = !busy,
                                        shape = inputShape,
                                        borderColor = if (phoneError != null && !isValidChinaPhone(normalizeChinaPhone(phone))) {
                                            MaterialTheme.colorScheme.error
                                        } else {
                                            inputBorder
                                        },
                                        containerColor = inputBackground,
                                        leading = {
                                            Row(
                                                verticalAlignment = Alignment.CenterVertically,
                                                modifier = Modifier.padding(start = 14.dp),
                                            ) {
                                                Text(
                                                    "+86",
                                                    fontSize = 14.sp,
                                                    fontWeight = FontWeight.Medium,
                                                    color = MaterialTheme.colorScheme.onSurface,
                                                )
                                                Spacer(Modifier.width(12.dp))
                                                Box(
                                                    Modifier
                                                        .width(1.dp)
                                                        .height(18.dp)
                                                        .background(inputBorder),
                                                )
                                            }
                                        },
                                        keyboardOptions = KeyboardOptions(
                                            keyboardType = KeyboardType.Phone,
                                            imeAction = ImeAction.Next,
                                        ),
                                    )
                                    Spacer(Modifier.height(14.dp))
                                    NexField(
                                        value = smsCode,
                                        onValueChange = { value ->
                                            smsCode = value.filter { it in '0'..'9' }.take(6)
                                            phoneError = null
                                            if (state.error != null) onResetAuthForm(false)
                                        },
                                        label = "短信验证码",
                                        placeholder = "输入 6 位验证码",
                                        enabled = !busy,
                                        shape = inputShape,
                                        borderColor = inputBorder,
                                        containerColor = inputBackground,
                                        trailing = {
                                            CodeActionTrailing(
                                                text = when {
                                                    state.busy && sendingSms -> "正在发送…"
                                                    smsCodeSent && resendIn > 0 -> "$resendIn 秒后重发"
                                                    smsCodeSent -> "重新获取"
                                                    else -> "获取验证码"
                                                },
                                                enabled = canSendSms,
                                                dividerColor = inputBorder,
                                                onClick = { sendSms() },
                                            )
                                        },
                                        keyboardOptions = KeyboardOptions(
                                            keyboardType = KeyboardType.NumberPassword,
                                            imeAction = ImeAction.Done,
                                        ),
                                        keyboardActions = KeyboardActions(onDone = { submitPhone() }),
                                    )
                                    entryError?.let { error ->
                                        Spacer(Modifier.height(14.dp))
                                        AuthErrorBanner(error, isDark)
                                    }
                                    Spacer(Modifier.height(16.dp))
                                    NexButton(
                                        text = when {
                                            state.busy && sendingSms -> "正在发送…"
                                            state.busy -> "正在验证…"
                                            else -> "继续"
                                        },
                                        onClick = { submitPhone() },
                                        enabled = !busy,
                                        shape = inputShape,
                                        modifier = Modifier.fillMaxWidth(),
                                    )
                                }

                                AuthMethod.Google -> {
                                    entryError?.let { error ->
                                        AuthErrorBanner(error, isDark)
                                        Spacer(Modifier.height(14.dp))
                                    }
                                    GoogleContinueButton(
                                        enabled = !busy,
                                        shape = inputShape,
                                        borderColor = inputBorder,
                                        onClick = {
                                            sendingSms = false
                                            continueError = null
                                            onBrowserLogin(origin, "google")
                                        },
                                    )
                                }

                                AuthMethod.Apple -> {
                                    entryError?.let { error ->
                                        AuthErrorBanner(error, isDark)
                                        Spacer(Modifier.height(14.dp))
                                    }
                                    AppleContinueButton(
                                        isDark = isDark,
                                        enabled = !busy,
                                        shape = inputShape,
                                        onClick = {
                                            sendingSms = false
                                            continueError = null
                                            onBrowserLogin(origin, "apple")
                                        },
                                    )
                                }
                            }

                            if (state.hasPendingCleanupRetry) {
                                Spacer(Modifier.height(10.dp))
                                NexOutlineButton(
                                    text = "重试清理",
                                    onClick = onRetryCleanup,
                                    enabled = !busy,
                                    shape = inputShape,
                                    borderColor = inputBorder,
                                    modifier = Modifier.fillMaxWidth(),
                                    height = 44.dp,
                                )
                            }

                            Spacer(Modifier.height(18.dp))
                            LegalFooter(onTerms = openTerms, onPrivacy = openPrivacy)
                        }

                        EmailStep.Login -> {
                            CardBackButton(
                                enabled = !busy,
                                onClick = { returnToEntry(clearSms = false) },
                            )
                            Spacer(Modifier.height(10.dp))
                            Text(
                                "输入密码",
                                fontSize = 21.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = MaterialTheme.colorScheme.onBackground,
                                modifier = Modifier.semantics { heading() },
                            )
                            Spacer(Modifier.height(14.dp))
                            IdentityPill(
                                text = activeEmail.ifBlank { account.trim() },
                                icon = { EmailGlyph(size = 17.dp, color = MaterialTheme.colorScheme.onSurfaceVariant) },
                            )
                            autoLoginNotice?.let { notice ->
                                Spacer(Modifier.height(14.dp))
                                AuthInfoBanner(notice)
                            }
                            Spacer(Modifier.height(16.dp))
                            NexField(
                                value = password,
                                onValueChange = {
                                    password = it
                                    if (state.error != null && !state.hasPendingCleanupRetry) onResetAuthForm(false)
                                },
                                label = "密码",
                                placeholder = "输入密码",
                                enabled = !busy,
                                password = !loginPasswordVisible,
                                shape = inputShape,
                                borderColor = if (state.error != null) MaterialTheme.colorScheme.error else inputBorder,
                                containerColor = inputBackground,
                                trailing = {
                                    PasswordEyeButton(
                                        visible = loginPasswordVisible,
                                        enabled = !busy,
                                        showDescription = "显示密码",
                                        hideDescription = "隐藏密码",
                                        onToggle = { loginPasswordVisible = !loginPasswordVisible },
                                    )
                                },
                                keyboardOptions = KeyboardOptions(
                                    keyboardType = KeyboardType.Password,
                                    imeAction = ImeAction.Done,
                                ),
                                keyboardActions = KeyboardActions(onDone = { submitEmailLogin() }),
                            )
                            val loginError = state.error ?: if (state.hasPendingCleanupRetry) "退出清理未完成，请重试" else null
                            loginError?.let { error ->
                                Spacer(Modifier.height(14.dp))
                                AuthErrorBanner(error, isDark)
                            }
                            Spacer(Modifier.height(16.dp))
                            NexButton(
                                text = if (state.busy) "正在登录…" else "登录",
                                onClick = { submitEmailLogin() },
                                enabled = !busy && password.isNotEmpty(),
                                shape = inputShape,
                                modifier = Modifier.fillMaxWidth(),
                            )
                            if (state.hasPendingCleanupRetry) {
                                Spacer(Modifier.height(10.dp))
                                NexOutlineButton(
                                    text = "重试清理",
                                    onClick = onRetryCleanup,
                                    enabled = !busy,
                                    shape = inputShape,
                                    borderColor = inputBorder,
                                    modifier = Modifier.fillMaxWidth(),
                                    height = 44.dp,
                                )
                            }
                        }

                        EmailStep.Register -> {
                            val currentDraft = draft
                            if (currentDraft == null) {
                                LaunchedEffect(Unit) { emailStep = EmailStep.Entry }
                                return@card
                            }
                            CardBackButton(
                                enabled = !busy,
                                onClick = { returnToEntry(clearSms = false) },
                            )
                            Spacer(Modifier.height(10.dp))
                            Text(
                                "创建账号",
                                fontSize = 21.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = MaterialTheme.colorScheme.onBackground,
                                modifier = Modifier.semantics { heading() },
                            )
                            Spacer(Modifier.height(14.dp))
                            IdentityPill(
                                text = currentDraft.email,
                                icon = { EmailGlyph(size = 17.dp, color = MaterialTheme.colorScheme.onSurfaceVariant) },
                            )
                            Spacer(Modifier.height(16.dp))
                            NexField(
                                value = currentDraft.code,
                                onValueChange = { value ->
                                    currentDraft.code = value.filter { it in '0'..'9' }.take(6)
                                    currentDraft.error = null
                                },
                                label = "邮箱验证码",
                                placeholder = "输入 6 位验证码",
                                enabled = !busy,
                                shape = inputShape,
                                borderColor = inputBorder,
                                containerColor = inputBackground,
                                trailing = {
                                    CodeActionTrailing(
                                        text = when {
                                            currentDraft.operation == EmailRegistration.Operation.SendCode -> "正在发送…"
                                            resendIn > 0 -> "$resendIn 秒后重发"
                                            else -> "重新获取"
                                        },
                                        enabled = canResendEmail,
                                        dividerColor = inputBorder,
                                        onClick = { resendEmailCode() },
                                    )
                                },
                                keyboardOptions = KeyboardOptions(
                                    keyboardType = KeyboardType.NumberPassword,
                                    imeAction = ImeAction.Next,
                                ),
                            )
                            Spacer(Modifier.height(6.dp))
                            Text(
                                "验证码已发送，10 分钟内有效",
                                fontSize = 12.sp,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                            Spacer(Modifier.height(14.dp))
                            NexField(
                                value = currentDraft.password,
                                onValueChange = {
                                    currentDraft.password = it
                                    currentDraft.error = null
                                },
                                label = "设置密码",
                                placeholder = "至少 8 个字符",
                                enabled = !busy,
                                password = !regPasswordVisible,
                                shape = inputShape,
                                borderColor = inputBorder,
                                containerColor = inputBackground,
                                trailing = {
                                    PasswordEyeButton(
                                        visible = regPasswordVisible,
                                        enabled = !busy,
                                        showDescription = "显示密码",
                                        hideDescription = "隐藏密码",
                                        onToggle = { regPasswordVisible = !regPasswordVisible },
                                    )
                                },
                                keyboardOptions = KeyboardOptions(
                                    keyboardType = KeyboardType.Password,
                                    imeAction = ImeAction.Next,
                                ),
                            )
                            Spacer(Modifier.height(14.dp))
                            NexField(
                                value = currentDraft.passwordConfirm,
                                onValueChange = {
                                    currentDraft.passwordConfirm = it
                                    currentDraft.error = null
                                },
                                label = "确认密码",
                                placeholder = "再次输入密码",
                                enabled = !busy,
                                password = !regPasswordConfirmVisible,
                                shape = inputShape,
                                borderColor = inputBorder,
                                containerColor = inputBackground,
                                trailing = {
                                    PasswordEyeButton(
                                        visible = regPasswordConfirmVisible,
                                        enabled = !busy,
                                        showDescription = "显示确认密码",
                                        hideDescription = "隐藏确认密码",
                                        onToggle = { regPasswordConfirmVisible = !regPasswordConfirmVisible },
                                    )
                                },
                                keyboardOptions = KeyboardOptions(
                                    keyboardType = KeyboardType.Password,
                                    imeAction = ImeAction.Done,
                                ),
                                keyboardActions = KeyboardActions(onDone = {
                                    if (currentDraft.canCreate && !busy) submitEmailRegister()
                                }),
                            )
                            val regError = currentDraft.error ?: state.error
                            regError?.let { error ->
                                Spacer(Modifier.height(14.dp))
                                AuthErrorBanner(error, isDark)
                            }
                            Spacer(Modifier.height(16.dp))
                            NexButton(
                                text = if (currentDraft.operation == EmailRegistration.Operation.Create) "正在创建…" else "创建账号",
                                onClick = { submitEmailRegister() },
                                enabled = !busy && currentDraft.canCreate,
                                shape = inputShape,
                                modifier = Modifier.fillMaxWidth(),
                            )
                            Spacer(Modifier.height(18.dp))
                            LegalFooter(onTerms = openTerms, onPrivacy = openPrivacy)
                        }
                    }
                }
            }

            Spacer(Modifier.height(14.dp))
            Text(
                "服务器：${originLabel(origin)}",
                fontSize = 12.sp,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                textAlign = TextAlign.Center,
                modifier = Modifier
                    .semantics { contentDescription = "服务器设置" }
                    .clickable(enabled = !busy && waiting == null && choice == null) {
                        serverDraft = origin
                        serverOpen = true
                    }
                    .padding(horizontal = 8.dp, vertical = 4.dp),
            )
        }
    }

    if (serverOpen) {
        AlertDialog(
            onDismissRequest = { serverOpen = false },
            title = { Text("服务器地址", fontSize = 16.sp) },
            text = {
                NexField(
                    value = serverDraft,
                    onValueChange = { serverDraft = it },
                    label = "地址",
                    placeholder = DefaultOrigin,
                    shape = inputShape,
                    borderColor = inputBorder,
                    containerColor = inputBackground,
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri, imeAction = ImeAction.Done),
                )
            },
            confirmButton = {
                TextButton(onClick = {
                    val next = serverDraft.trim().trimEnd('/').ifEmpty { DefaultOrigin }
                    if (next != origin) {
                        returnToEntry(clearSms = true)
                        selectedMethodOverride = null
                        methodMenuExpanded = false
                        origin = next
                    }
                    serverOpen = false
                }) { Text("保存") }
            },
            dismissButton = {
                TextButton(onClick = { serverOpen = false }) { Text("取消") }
            },
        )
    }
}

@Composable
private fun AuthMethodDropdown(
    methods: List<AuthMethod>,
    selected: AuthMethod,
    expanded: Boolean,
    enabled: Boolean,
    isDark: Boolean,
    shape: RoundedCornerShape,
    borderColor: Color,
    containerColor: Color,
    onExpandedChange: (Boolean) -> Unit,
    onSelect: (AuthMethod) -> Unit,
) {
    val extra = LocalNexExtra.current
    val density = LocalDensity.current
    var triggerWidthPx by remember { mutableIntStateOf(0) }
    val activeBorder = if (expanded) MaterialTheme.colorScheme.primary else borderColor
    val popoverColor = if (isDark) Color(0xFF232327) else MaterialTheme.colorScheme.surface

    Column(Modifier.fillMaxWidth()) {
        FieldLabel("登录方式")
        Spacer(Modifier.height(6.dp))
        Box(Modifier.fillMaxWidth()) {
            Surface(
                shape = shape,
                color = containerColor,
                border = BorderStroke(1.dp, activeBorder),
                modifier = Modifier
                    .fillMaxWidth()
                    .height(44.dp)
                    .onGloballyPositioned { triggerWidthPx = it.size.width }
                    .clip(shape)
                    .semantics {
                        contentDescription = "登录方式"
                        stateDescription = if (expanded) "已展开" else "已收起"
                    }
                    .clickable(enabled = enabled, role = Role.DropdownList) {
                        onExpandedChange(!expanded)
                    },
            ) {
                Row(
                    modifier = Modifier
                        .fillMaxSize()
                        .padding(start = 13.dp, end = 12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(9.dp),
                    ) {
                        AuthMethodIcon(
                            method = selected,
                            color = MaterialTheme.colorScheme.onSurface,
                            size = 17.dp,
                        )
                        Text(
                            text = selected.label,
                            fontSize = 14.sp,
                            fontWeight = FontWeight.Medium,
                            color = MaterialTheme.colorScheme.onSurface,
                        )
                    }
                    Box(Modifier.graphicsLayer { rotationZ = if (expanded) 180f else 0f }) {
                        ChevronDown(size = 15.dp, color = MaterialTheme.colorScheme.onSurfaceVariant)
                    }
                }
            }

            DropdownMenu(
                expanded = expanded,
                onDismissRequest = { onExpandedChange(false) },
                offset = DpOffset(0.dp, 6.dp),
                shape = shape,
                containerColor = popoverColor,
                tonalElevation = 0.dp,
                shadowElevation = 8.dp,
                border = BorderStroke(1.dp, MaterialTheme.colorScheme.outline),
                modifier = if (triggerWidthPx > 0) {
                    Modifier.width(with(density) { triggerWidthPx.toDp() })
                } else {
                    Modifier
                },
            ) {
                Column(
                    modifier = Modifier.padding(horizontal = 6.dp),
                    verticalArrangement = Arrangement.spacedBy(2.dp),
                ) {
                    methods.forEach { method ->
                        val isSelected = method == selected
                        val itemBg = if (isSelected) MaterialTheme.colorScheme.primaryContainer else Color.Transparent
                        val itemFg = if (isSelected) extra.link else MaterialTheme.colorScheme.onSurface
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .heightIn(min = 40.dp)
                                .clip(RoundedCornerShape(8.dp))
                                .background(itemBg)
                                .selectable(
                                    selected = isSelected,
                                    enabled = enabled,
                                    role = Role.RadioButton,
                                    onClick = { onSelect(method) },
                                )
                                .padding(horizontal = 10.dp, vertical = 8.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(10.dp),
                        ) {
                            AuthMethodIcon(method = method, color = itemFg, size = 17.dp)
                            Text(
                                text = method.label,
                                fontSize = 14.sp,
                                fontWeight = if (isSelected) FontWeight.Medium else FontWeight.Normal,
                                color = itemFg,
                                modifier = Modifier.weight(1f),
                            )
                            if (isSelected) {
                                CheckGlyph(size = 16.dp, color = extra.link)
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun AccountChoiceForm(
    provider: String,
    verifiedDisplay: String?,
    initialEmail: String,
    busy: Boolean,
    error: String?,
    isDark: Boolean,
    serverOpen: Boolean,
    inputShape: RoundedCornerShape,
    inputBorder: Color,
    inputBackground: Color,
    onLink: (String, String) -> Unit,
    onRegister: () -> Unit,
    onCancel: () -> Unit,
) {
    var page by remember(provider) { mutableStateOf(ChoicePage.Choose) }
    var email by remember(provider) { mutableStateOf(initialEmail) }
    var password by remember(provider, page) { mutableStateOf("") }
    var passwordVisible by remember(provider, page) { mutableStateOf(false) }
    var submitted by remember(provider, page) { mutableStateOf(false) }
    val canLink = !busy && email.isNotBlank() && password.isNotEmpty()

    val submitLink = {
        if (canLink) {
            passwordVisible = false
            submitted = true
            onLink(email, password)
            password = ""
        }
    }

    val handleBack: () -> Unit = {
        if (!busy) {
            when (page) {
                ChoicePage.Link -> {
                    passwordVisible = false
                    password = ""
                    submitted = false
                    page = ChoicePage.Choose
                }
                ChoicePage.Choose -> onCancel()
            }
        }
    }

    BackHandler(enabled = !serverOpen) { handleBack() }

    CardBackButton(enabled = !busy, onClick = handleBack)
    Spacer(Modifier.height(10.dp))

    when (page) {
        ChoicePage.Choose -> {
            val title = when (provider) {
                "phone" -> "首次使用此手机号"
                "google" -> "首次使用此 Google 账号"
                "apple" -> "首次使用此 Apple 账号"
                else -> "首次使用此 ${providerName(provider)} 账号"
            }
            Text(
                title,
                fontSize = 21.sp,
                fontWeight = FontWeight.SemiBold,
                color = MaterialTheme.colorScheme.onBackground,
                modifier = Modifier.semantics { heading() },
            )
            Spacer(Modifier.height(14.dp))
            IdentityPill(
                text = verifiedIdentityLabel(provider, verifiedDisplay),
                icon = {
                    when (provider) {
                        "phone" -> PhoneGlyph(size = 17.dp, color = MaterialTheme.colorScheme.onSurfaceVariant)
                        "google" -> GoogleGlyph(size = 17.dp)
                        "apple" -> AppleGlyph(size = 17.dp, color = MaterialTheme.colorScheme.onSurface)
                        else -> EmailGlyph(size = 17.dp, color = MaterialTheme.colorScheme.onSurfaceVariant)
                    }
                },
            )
            Spacer(Modifier.height(12.dp))
            Text(
                "创建新账号会开启独立工作区，已有邮箱账号可选择绑定。",
                fontSize = 13.5.sp,
                lineHeight = 20.sp,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            if (submitted && error != null) {
                Spacer(Modifier.height(14.dp))
                AuthErrorBanner(error, isDark)
            }
            Spacer(Modifier.height(18.dp))
            NexButton(
                text = if (busy) "正在创建…" else "创建新账号",
                onClick = {
                    submitted = true
                    onRegister()
                },
                enabled = !busy,
                shape = inputShape,
                modifier = Modifier.fillMaxWidth(),
            )
            Spacer(Modifier.height(10.dp))
            NexOutlineButton(
                text = "绑定已有邮箱账号",
                onClick = {
                    submitted = false
                    page = ChoicePage.Link
                },
                enabled = !busy,
                height = 44.dp,
                shape = inputShape,
                borderColor = inputBorder,
                modifier = Modifier.fillMaxWidth(),
            )
        }

        ChoicePage.Link -> {
            Text(
                "绑定已有邮箱账号",
                fontSize = 21.sp,
                fontWeight = FontWeight.SemiBold,
                color = MaterialTheme.colorScheme.onBackground,
                modifier = Modifier.semantics { heading() },
            )
            Spacer(Modifier.height(16.dp))
            NexField(
                value = email,
                onValueChange = {
                    email = it
                    submitted = false
                },
                label = "原账号邮箱",
                placeholder = "输入原账号邮箱",
                enabled = !busy,
                shape = inputShape,
                borderColor = inputBorder,
                containerColor = inputBackground,
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Email, imeAction = ImeAction.Next),
            )
            Spacer(Modifier.height(14.dp))
            NexField(
                value = password,
                onValueChange = {
                    password = it
                    submitted = false
                },
                label = "原账号密码",
                placeholder = "输入原账号密码",
                enabled = !busy,
                password = !passwordVisible,
                shape = inputShape,
                borderColor = inputBorder,
                containerColor = inputBackground,
                trailing = {
                    PasswordEyeButton(
                        visible = passwordVisible,
                        enabled = !busy,
                        showDescription = "显示密码",
                        hideDescription = "隐藏密码",
                        onToggle = { passwordVisible = !passwordVisible },
                    )
                },
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password, imeAction = ImeAction.Done),
                keyboardActions = KeyboardActions(onDone = { submitLink() }),
            )
            if (submitted && error != null) {
                Spacer(Modifier.height(14.dp))
                AuthErrorBanner(error, isDark)
            }
            Spacer(Modifier.height(16.dp))
            NexButton(
                text = if (busy) "正在绑定…" else "验证并绑定",
                onClick = submitLink,
                enabled = canLink,
                shape = inputShape,
                modifier = Modifier.fillMaxWidth(),
            )
        }
    }
}

/** A browser login in progress: the app polls Core until it finishes, fails, or is cancelled. */
@Composable
private fun BrowserWait(
    provider: String,
    inputShape: RoundedCornerShape,
    inputBorder: Color,
    onCancel: () -> Unit,
) {
    val label = providerName(provider)
    Row(
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(11.dp),
    ) {
        NexMark(36.dp)
        Text(
            "$label 授权",
            fontSize = 21.sp,
            fontWeight = FontWeight.SemiBold,
            color = MaterialTheme.colorScheme.onBackground,
            modifier = Modifier.semantics { heading() },
        )
    }
    Spacer(Modifier.height(22.dp))
    Column(
        modifier = Modifier.fillMaxWidth(),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        CircularProgressIndicator(modifier = Modifier.size(28.dp), strokeWidth = 2.5.dp)
        Spacer(Modifier.height(14.dp))
        Text(
            "请在浏览器中完成 $label 授权",
            fontSize = 13.5.sp,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            textAlign = TextAlign.Center,
        )
        Spacer(Modifier.height(22.dp))
        NexOutlineButton(
            text = "取消",
            onClick = onCancel,
            modifier = Modifier.fillMaxWidth(),
            height = 44.dp,
            shape = inputShape,
            borderColor = inputBorder,
        )
    }
}

@Composable
private fun CardBackButton(enabled: Boolean, onClick: () -> Unit) {
    Row(
        modifier = Modifier
            .clip(RoundedCornerShape(8.dp))
            .clickable(enabled = enabled, role = Role.Button, onClick = onClick)
            .padding(end = 8.dp, top = 4.dp, bottom = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        BackChevron(size = 16.dp, color = MaterialTheme.colorScheme.onSurfaceVariant)
        Text(
            "返回",
            fontSize = 13.sp,
            fontWeight = FontWeight.Medium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
}

@Composable
private fun IdentityPill(text: String, icon: @Composable () -> Unit) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(10.dp))
            .background(MaterialTheme.colorScheme.surfaceVariant)
            .padding(horizontal = 12.dp, vertical = 9.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        icon()
        Text(
            text = text,
            fontSize = 13.5.sp,
            fontWeight = FontWeight.Medium,
            color = MaterialTheme.colorScheme.onSurface,
        )
    }
}

@Composable
private fun CodeActionTrailing(
    text: String,
    enabled: Boolean,
    dividerColor: Color,
    onClick: () -> Unit,
) {
    val extra = LocalNexExtra.current
    Row(
        verticalAlignment = Alignment.CenterVertically,
        modifier = Modifier.height(44.dp),
    ) {
        Box(
            Modifier
                .width(1.dp)
                .height(18.dp)
                .background(dividerColor),
        )
        Box(
            modifier = Modifier
                .fillMaxHeight()
                .clickable(enabled = enabled, role = Role.Button, onClick = onClick)
                .padding(horizontal = 13.dp),
            contentAlignment = Alignment.Center,
        ) {
            Text(
                text = text,
                fontSize = 13.sp,
                fontWeight = FontWeight.Medium,
                color = if (enabled) extra.link else MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 1,
            )
        }
    }
}

@Composable
private fun PasswordEyeButton(
    visible: Boolean,
    enabled: Boolean,
    showDescription: String,
    hideDescription: String,
    onToggle: () -> Unit,
) {
    Box(
        modifier = Modifier
            .size(44.dp)
            .semantics { contentDescription = if (visible) hideDescription else showDescription }
            .clickable(enabled = enabled, role = Role.Button, onClick = onToggle),
        contentAlignment = Alignment.Center,
    ) {
        EyeGlyph(MaterialTheme.colorScheme.onSurfaceVariant, crossed = visible)
    }
}

@Composable
private fun GoogleContinueButton(
    enabled: Boolean,
    shape: RoundedCornerShape,
    borderColor: Color,
    onClick: () -> Unit,
) {
    Surface(
        shape = shape,
        color = MaterialTheme.colorScheme.surface,
        border = BorderStroke(1.dp, borderColor),
        modifier = Modifier
            .fillMaxWidth()
            .height(44.dp)
            .clip(shape)
            .clickable(enabled = enabled, role = Role.Button, onClick = onClick),
    ) {
        Row(
            modifier = Modifier.fillMaxSize().padding(horizontal = 16.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.Center,
        ) {
            GoogleGlyph(size = 17.dp)
            Spacer(Modifier.width(9.dp))
            Text(
                "使用 Google 继续",
                fontSize = 14.sp,
                fontWeight = FontWeight.Medium,
                color = if (enabled) MaterialTheme.colorScheme.onSurface else MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}

@Composable
private fun AppleContinueButton(
    isDark: Boolean,
    enabled: Boolean,
    shape: RoundedCornerShape,
    onClick: () -> Unit,
) {
    val container = if (isDark) Color(0xFFFFFFFF) else Color(0xFF131417)
    val content = if (isDark) Color(0xFF131417) else Color(0xFFFFFFFF)
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .height(44.dp)
            .clip(shape)
            .background(if (enabled) container else container.copy(alpha = 0.45f))
            .clickable(enabled = enabled, role = Role.Button, onClick = onClick)
            .padding(horizontal = 16.dp),
        contentAlignment = Alignment.Center,
    ) {
        Row(
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.Center,
        ) {
            AppleGlyph(size = 17.dp, color = content)
            Spacer(Modifier.width(9.dp))
            Text(
                "使用 Apple 继续",
                fontSize = 14.sp,
                fontWeight = FontWeight.Medium,
                color = content,
            )
        }
    }
}

@Composable
private fun AuthErrorBanner(message: String, isDark: Boolean) {
    val bg = MaterialTheme.colorScheme.error.copy(alpha = if (isDark) 0.12f else 0.08f)
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(10.dp))
            .background(bg)
            .padding(horizontal = 12.dp, vertical = 9.dp),
    ) {
        Text(
            text = message,
            fontSize = 13.sp,
            lineHeight = 19.sp,
            color = MaterialTheme.colorScheme.error,
        )
    }
}

@Composable
private fun AuthInfoBanner(message: String) {
    val extra = LocalNexExtra.current
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(10.dp))
            .background(MaterialTheme.colorScheme.primaryContainer)
            .padding(horizontal = 12.dp, vertical = 9.dp),
    ) {
        Text(
            text = message,
            fontSize = 13.sp,
            lineHeight = 19.sp,
            color = extra.link,
        )
    }
}

@Composable
private fun LegalFooter(onTerms: () -> Unit, onPrivacy: () -> Unit) {
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.Center,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text("继续即同意 ", fontSize = 12.sp, color = muted)
        Text(
            "服务条款",
            fontSize = 12.sp,
            color = muted,
            textDecoration = TextDecoration.Underline,
            modifier = Modifier
                .clickable(role = Role.Button, onClick = onTerms)
                .padding(vertical = 2.dp),
        )
        Text(" 和 ", fontSize = 12.sp, color = muted)
        Text(
            "隐私政策",
            fontSize = 12.sp,
            color = muted,
            textDecoration = TextDecoration.Underline,
            modifier = Modifier
                .clickable(role = Role.Button, onClick = onPrivacy)
                .padding(vertical = 2.dp),
        )
    }
}

@Composable
private fun AuthMethodIcon(method: AuthMethod, color: Color, size: Dp) {
    when (method) {
        AuthMethod.Email -> EmailGlyph(size = size, color = color)
        AuthMethod.Phone -> PhoneGlyph(size = size, color = color)
        AuthMethod.Google -> GoogleGlyph(size = size)
        AuthMethod.Apple -> AppleGlyph(size = size, color = color)
    }
}

@Composable
private fun EmailGlyph(size: Dp, color: Color) {
    Canvas(Modifier.size(size)) {
        val w = this.size.width
        val h = this.size.height
        val stroke = Stroke(width = w * 0.08f, cap = StrokeCap.Round, join = StrokeJoin.Round)
        drawRoundRect(
            color = color,
            topLeft = Offset(w * 0.125f, h * 0.21f),
            size = Size(w * 0.75f, h * 0.58f),
            cornerRadius = CornerRadius(w * 0.105f),
            style = stroke,
        )
        val flap = Path().apply {
            moveTo(w * 0.17f, h * 0.29f)
            lineTo(w * 0.5f, h * 0.54f)
            lineTo(w * 0.83f, h * 0.29f)
        }
        drawPath(flap, color, style = stroke)
    }
}

@Composable
private fun PhoneGlyph(size: Dp, color: Color) {
    Canvas(Modifier.size(size)) {
        val w = this.size.width
        val h = this.size.height
        val stroke = Stroke(width = w * 0.08f, cap = StrokeCap.Round, join = StrokeJoin.Round)
        drawRoundRect(
            color = color,
            topLeft = Offset(w * 0.25f, h * 0.105f),
            size = Size(w * 0.5f, h * 0.79f),
            cornerRadius = CornerRadius(w * 0.105f),
            style = stroke,
        )
        drawLine(
            color = color,
            start = Offset(w * 0.435f, h * 0.75f),
            end = Offset(w * 0.565f, h * 0.75f),
            strokeWidth = w * 0.08f,
            cap = StrokeCap.Round,
        )
    }
}

@Composable
private fun CheckGlyph(size: Dp, color: Color) {
    Canvas(Modifier.size(size)) {
        val w = this.size.width
        val h = this.size.height
        val path = Path().apply {
            moveTo(w * 0.17f, h * 0.52f)
            lineTo(w * 0.39f, h * 0.73f)
            lineTo(w * 0.83f, h * 0.27f)
        }
        drawPath(
            path,
            color,
            style = Stroke(width = w * 0.1f, cap = StrokeCap.Round, join = StrokeJoin.Round),
        )
    }
}

@Composable
private fun GoogleGlyph(size: Dp) {
    val yellow = remember {
        PathParser().parsePathString(
            "M43.611 20.083H42V20H24v8h11.303c-1.649 4.657-6.08 8-11.303 8-6.627 0-12-5.373-12-12s5.373-12 12-12c3.059 0 5.842 1.154 7.961 3.039l5.657-5.657C34.046 6.053 29.268 4 24 4 12.955 4 4 12.955 4 24s8.955 20 20 20 20-8.955 20-20c0-1.341-.138-2.65-.389-3.917z",
        ).toPath()
    }
    val red = remember {
        PathParser().parsePathString(
            "M6.306 14.691l6.571 4.819C14.655 15.108 18.961 12 24 12c3.059 0 5.842 1.154 7.961 3.039l5.657-5.657C34.046 6.053 29.268 4 24 4 16.318 4 9.656 8.337 6.306 14.691z",
        ).toPath()
    }
    val green = remember {
        PathParser().parsePathString(
            "M24 44c5.166 0 9.86-1.977 13.409-5.192l-6.19-5.238C29.211 35.091 26.715 36 24 36c-5.202 0-9.619-3.317-11.283-7.946l-6.522 5.025C9.505 39.556 16.227 44 24 44z",
        ).toPath()
    }
    val blue = remember {
        PathParser().parsePathString(
            "M43.611 20.083H42V20H24v8h11.303c-.792 2.237-2.231 4.166-4.087 5.571l.003-.002 6.19 5.238C36.971 39.205 44 34 44 24c0-1.341-.138-2.65-.389-3.917z",
        ).toPath()
    }
    Canvas(Modifier.size(size)) {
        scale(scaleX = this.size.width / 48f, scaleY = this.size.height / 48f, pivot = Offset.Zero) {
            drawPath(yellow, Color(0xFFFBBC05))
            drawPath(red, Color(0xFFEA4335))
            drawPath(green, Color(0xFF34A853))
            drawPath(blue, Color(0xFF4285F4))
        }
    }
}

@Composable
private fun AppleGlyph(size: Dp, color: Color) {
    val apple = remember {
        PathParser().parsePathString(
            "M12.152 6.896c-.948 0-2.415-1.078-3.96-1.04-2.04.027-3.91 1.183-4.961 3.014-2.117 3.675-.546 9.103 1.519 12.09 1.013 1.454 2.208 3.09 3.792 3.039 1.52-.065 2.09-.987 3.935-.987 1.831 0 2.35.987 3.96.948 1.637-.026 2.676-1.48 3.676-2.948 1.156-1.688 1.636-3.325 1.662-3.415-.039-.013-3.182-1.221-3.22-4.857-.026-3.04 2.48-4.494 2.597-4.559-1.429-2.09-3.623-2.324-4.39-2.376-2-.156-3.675 1.09-4.61 1.09zM15.53 3.83c.843-1.012 1.4-2.427 1.245-3.83-1.207.052-2.662.805-3.532 1.818-.78.896-1.454 2.338-1.273 3.714 1.338.104 2.715-.688 3.559-1.701z",
        ).toPath()
    }
    Canvas(Modifier.size(size)) {
        scale(scaleX = this.size.width / 24f, scaleY = this.size.height / 24f, pivot = Offset.Zero) {
            drawPath(apple, color)
        }
    }
}

private fun providerName(provider: String): String = when (provider) {
    "google" -> "Google"
    "apple" -> "Apple"
    else -> provider
}

private fun verifiedIdentityLabel(provider: String, verifiedDisplay: String?): String = when (provider) {
    "phone" -> verifiedDisplay?.takeIf { it.isNotBlank() } ?: "已验证手机号"
    "google" -> verifiedDisplay?.takeIf { it.isNotBlank() } ?: "已验证 Google 账号"
    "apple" -> verifiedDisplay?.takeIf { it.isNotBlank() } ?: "已验证 Apple 账号"
    else -> verifiedDisplay?.takeIf { it.isNotBlank() } ?: "已验证 ${providerName(provider)} 账号"
}

private fun originLabel(origin: String): String =
    origin.substringAfter("://").trimEnd('/').ifEmpty { origin }

private fun legalUrl(origin: String, path: String): String {
    val base = when (val parsed = CoreOrigin.parse(origin)) {
        is CoreOrigin.Result.Valid -> parsed.origin
        is CoreOrigin.Result.Invalid -> DefaultOrigin
    }
    return "${base.trimEnd('/')}$path"
}
