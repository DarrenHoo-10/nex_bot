package com.nexorai.nexbot.ui

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.key
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.tween
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.runtime.getValue
import androidx.compose.runtime.setValue
import androidx.compose.ui.autofill.ContentType
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentType
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.style.TextOverflow
import com.nexorai.nexbot.R
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.scale
import androidx.compose.ui.graphics.vector.PathParser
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

private enum class SecretField { Login, New, Confirm, Bind }

private enum class ChoicePage { Choose, Link }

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
        }
    }
    LaunchedEffect(origin) {
        onLoadMethods(origin)
    }
    LaunchedEffect(state.busy) {
        if (!state.busy) sendingSms = false
    }

    if (LocalDuoIntro.current) return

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

    var choicePage by remember(choice) { mutableStateOf(ChoicePage.Choose) }
    var linkEmail by remember(choice) { mutableStateOf(account) }
    var linkPassword by remember(choice, choicePage) { mutableStateOf("") }
    var linkVisible by remember(choice, choicePage) { mutableStateOf(false) }
    var submitted by remember(choice, choicePage) { mutableStateOf(false) }
    LaunchedEffect(submitted, busy) {
        // Retain only the masked, frozen submission while the original request is in flight.
        if (submitted && !busy) linkPassword = ""
    }
    val canLink = !busy && linkEmail.isNotBlank() && linkPassword.isNotEmpty()
    fun submitLink() {
        if (!canLink) return
        linkVisible = false
        submitted = true
        onLinkAccount(linkEmail, linkPassword)
    }

    val phoneStep = selectedMethod == AuthMethod.Phone && availableMethods.first() == AuthMethod.Email
    val step = when {
        choice != null -> if (choicePage == ChoicePage.Link) AuthStep.Bind else AuthStep.Identity
        waiting != null -> AuthStep.Wait
        emailStep == EmailStep.Login -> AuthStep.Password
        draft != null -> AuthStep.Register
        selectedMethod == AuthMethod.Phone -> AuthStep.Phone
        availableMethods == listOf(AuthMethod.Email) -> AuthStep.Email
        else -> AuthStep.Entry
    }
    val canGoBack = choice != null || waiting != null || phoneStep || emailStep != EmailStep.Entry
    fun back() {
        when {
            waiting != null -> onCancelBrowser()
            busy -> return
            choice != null && choicePage == ChoicePage.Link -> choicePage = ChoicePage.Choose
            choice != null -> onCancelChoice()
            phoneStep -> {
                selectedMethodOverride = null
                phoneError = null
                onResetAuthForm(false)
            }
            else -> returnToEntry()
        }
    }
    BackHandler(enabled = canGoBack && !serverOpen) { back() }

    val primary = availableMethods.first()
    val alternatives = if (phoneStep) emptyList() else availableMethods.drop(1)
    val cleanup = state.hasPendingCleanupRetry && choice == null && waiting == null && draft == null
    val error = when {
        choice != null -> state.error.takeIf { submitted }
        waiting != null -> null
        else -> draft?.error ?: continueError ?: phoneError ?: state.error ?: if (cleanup) "退出清理未完成，请重试" else null
    }
    val entry = step == AuthStep.Entry || step == AuthStep.Email || step == AuthStep.Phone
    val title = when (step) {
        AuthStep.Password -> "输入密码"
        AuthStep.Register -> "创建账号"
        AuthStep.Phone -> if (phoneStep) stringResource(R.string.auth_phone) else "登录或注册 NexBot"
        AuthStep.Wait -> "${providerName(waiting.orEmpty())} 授权"
        AuthStep.Identity -> if (choice == "phone") "首次使用此手机号" else "首次使用此 ${providerName(choice.orEmpty())} 账号"
        AuthStep.Bind -> "绑定已有邮箱账号"
        else -> "登录或注册 NexBot"
    }
    fun choose(method: AuthMethod) {
        if (busy) return
        continueError = null
        phoneError = null
        if (method != selectedMethod) onResetAuthForm(false)
        when (method) {
            AuthMethod.Phone, AuthMethod.Email -> selectedMethodOverride = method
            AuthMethod.Google, AuthMethod.Apple -> {
                sendingSms = false
                onBrowserLogin(origin, if (method == AuthMethod.Google) "google" else "apple")
            }
        }
    }

    var focusedSecret by remember(step) { mutableStateOf<SecretField?>(null) }
    val shy = when (focusedSecret) {
        SecretField.Login -> !loginPasswordVisible
        SecretField.New -> !regPasswordVisible
        SecretField.Confirm -> !regPasswordConfirmVisible
        SecretField.Bind -> !linkVisible
        null -> false
    }
    AuthPanel(
        step = step, busy = busy, error = error, shy = shy,
        server = if (entry && !phoneStep) originLabel(origin) else null,
        onServer = { serverDraft = origin; serverOpen = true },
    ) {
        val form = this
        if (canGoBack && waiting == null) {
            Row(
                Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                CardBackButton(!busy) { back() }
                if (!short || step != AuthStep.Register || error == null) {
                    when {
                        choice != null && choicePage == ChoicePage.Choose -> IdentityPill(verifiedIdentityLabel(choice, state.choiceDisplay)) {
                            when (choice) {
                                "phone" -> PhoneGlyph(14.dp, muted)
                                "google" -> GoogleGlyph(14.dp)
                                "apple" -> AppleGlyph(14.dp, MaterialTheme.colorScheme.onSurface)
                                else -> EmailGlyph(14.dp, muted)
                            }
                        }
                        !phoneStep && choice == null -> IdentityPill(activeEmail.ifBlank { account.trim() }) {
                            EmailGlyph(14.dp, muted)
                        }
                    }
                }
            }
            Spacer(Modifier.height(if (compact) 0.dp else 2.dp))
        }
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(9.dp)) {
            if (waiting == "google") GoogleGlyph(21.dp)
            if (waiting == "apple") AppleGlyph(21.dp, MaterialTheme.colorScheme.onSurface)
            Text(
                title, fontSize = if (compact) 19.sp else 22.sp, lineHeight = if (compact) 24.sp else 27.5.sp,
                letterSpacing = (-0.5).sp, fontWeight = FontWeight.SemiBold, color = MaterialTheme.colorScheme.onSurface,
                modifier = Modifier.semantics { heading() },
            )
        }
        Spacer(Modifier.height(if (compact) 8.dp else if (step == AuthStep.Identity) 12.dp else 18.dp))
        Column(verticalArrangement = Arrangement.spacedBy(gap)) {
            if (entry) state.notice?.let { AuthErrorBanner(it, isDark) }
            if (step == AuthStep.Password) autoLoginNotice?.let { AuthInfoBanner(it) }

            @Composable
            fun Secret(
                field: SecretField, value: String, label: String, placeholder: String, visible: Boolean, toggle: () -> Unit,
                update: (String) -> Unit, submit: (() -> Unit)?,
            ) {
                val confirm = field == SecretField.Confirm
                form.Field(
                    value, update, label, placeholder,
                    if (step == AuthStep.Register) ContentType.NewPassword else ContentType.Password,
                    KeyboardType.Password, submit, autoFocus = step == AuthStep.Password, masked = !visible,
                    onFocus = { if (it) focusedSecret = field else if (focusedSecret == field) focusedSecret = null },
                    trailing = {
                        PasswordEyeButton(
                            visible, !busy, if (confirm) "显示确认密码" else "显示密码",
                            if (confirm) "隐藏确认密码" else "隐藏密码", toggle,
                        )
                    },
                )
            }

            when (step) {
                AuthStep.Launch, AuthStep.Nickname -> Unit
                AuthStep.Entry, AuthStep.Email -> if (primary == AuthMethod.Email) {
                    form.Field(account, {
                        account = it
                        continueError = null
                        autoLoginNotice = null
                        if (state.error != null) onResetAuthForm(false)
                    }, "邮箱", "输入邮箱地址", ContentType.Username + ContentType.EmailAddress, KeyboardType.Email, ::submitEmailContinue)
                }
                AuthStep.Phone -> {
                    form.Field(phone, {
                        val next = normalizeChinaPhone(it)
                        if (sms != null && normalizeChinaPhone(sms.account) != next) smsCode = ""
                        phone = next
                        phoneError = null
                        if (state.error != null) onResetAuthForm(false)
                    }, "手机号", "输入手机号", ContentType.PhoneNumberNational, KeyboardType.Phone,
                        autoFocus = phoneStep, leading = {
                            Text("+86", Modifier.padding(start = 14.dp), fontSize = 14.sp, fontWeight = FontWeight.Medium)
                            Spacer(Modifier.width(12.dp))
                            Box(Modifier.width(1.dp).height(18.dp).background(inputBorder))
                        },
                    )
                    form.Field(smsCode, {
                        smsCode = it.filter { digit -> digit in '0'..'9' }.take(6)
                        phoneError = null
                        if (state.error != null) onResetAuthForm(false)
                    }, "短信验证码", "输入 6 位验证码", ContentType.SmsOtpCode, KeyboardType.NumberPassword,
                        ::submitPhone, autoFocus = smsCodeSent, trailing = {
                            CodeActionTrailing(
                                when {
                                    state.busy && sendingSms -> "正在发送…"
                                    smsCodeSent && resendIn > 0 -> "$resendIn 秒后重发"
                                    smsCodeSent -> "重新获取"
                                    else -> "获取验证码"
                                }, canSendSms, ::sendSms,
                            )
                        },
                    )
                }
                AuthStep.Password -> Secret(SecretField.Login, password, "密码", "输入密码", loginPasswordVisible,
                    { loginPasswordVisible = !loginPasswordVisible }, {
                        password = it
                        if (state.error != null && !state.hasPendingCleanupRetry) onResetAuthForm(false)
                    }, ::submitEmailLogin)
                AuthStep.Register -> if (draft != null) {
                    Column {
                        form.Field(draft.code, {
                            draft.code = it.filter { digit -> digit in '0'..'9' }.take(6)
                            draft.error = null
                        }, "邮箱验证码", "输入 6 位验证码", ContentType.SmsOtpCode, KeyboardType.NumberPassword,
                            autoFocus = true, trailing = {
                                CodeActionTrailing(
                                    when {
                                        draft.operation == EmailRegistration.Operation.SendCode -> "正在发送…"
                                        resendIn > 0 -> "$resendIn 秒后重发"
                                        else -> "重新获取"
                                    }, canResendEmail, ::resendEmailCode,
                                )
                            },
                        )
                        if (!compact) Text("验证码已发送，10 分钟内有效", Modifier.padding(top = 6.dp),
                            fontSize = 12.sp, lineHeight = 18.sp, color = muted)
                    }
                    Secret(SecretField.New, draft.password, "设置密码", "至少 8 个字符", regPasswordVisible,
                        { regPasswordVisible = !regPasswordVisible }, { draft.password = it; draft.error = null }, null)
                    Secret(SecretField.Confirm, draft.passwordConfirm, "确认密码", "再次输入密码", regPasswordConfirmVisible,
                        { regPasswordConfirmVisible = !regPasswordConfirmVisible },
                        { draft.passwordConfirm = it; draft.error = null },
                        { if (draft.canCreate && !busy) submitEmailRegister() })
                }
                AuthStep.Bind -> {
                    form.Field(linkEmail, { linkEmail = it; submitted = false }, "原账号邮箱", "输入原账号邮箱",
                        ContentType.Username + ContentType.EmailAddress, KeyboardType.Email, autoFocus = true)
                    Secret(SecretField.Bind, linkPassword, "原账号密码", "输入原账号密码", linkVisible,
                        { linkVisible = !linkVisible }, { linkPassword = it; submitted = false }, ::submitLink)
                }
                AuthStep.Identity -> Text("创建新账号会开启独立工作区，已有邮箱账号可选择绑定。",
                    fontSize = 14.sp, lineHeight = 21.sp, color = muted)
                AuthStep.Wait -> Row(
                    Modifier.fillMaxWidth().background(MaterialTheme.colorScheme.surfaceVariant, inputShape).padding(14.dp),
                    verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    AuthSpinner(18.dp, MaterialTheme.colorScheme.primary)
                    Text("请在浏览器中完成 ${providerName(waiting.orEmpty())} 授权", fontSize = 14.sp, lineHeight = 20.sp)
                }
            }
            error?.let { AuthErrorBanner(it, isDark) }
            when (step) {
                AuthStep.Launch, AuthStep.Nickname -> Unit
                AuthStep.Entry, AuthStep.Email -> if (primary == AuthMethod.Email) {
                    form.Action(if (continuingEmail) "正在继续…" else "继续", !busy, ::submitEmailContinue)
                } else {
                    form.Action(if (busy) "正在继续…" else "使用 ${primary.label} 继续", !busy, { choose(primary) },
                        secondary = true, method = primary)
                }
                AuthStep.Phone -> form.Action(when {
                    state.busy && sendingSms -> "正在发送…"
                    state.busy -> "正在验证…"
                    else -> "继续"
                }, !busy, ::submitPhone)
                AuthStep.Password -> form.Action(if (state.busy) "正在登录…" else "登录", !busy && password.isNotEmpty(), ::submitEmailLogin)
                AuthStep.Register -> form.Action(
                    if (draft?.operation == EmailRegistration.Operation.Create) "正在创建…" else "创建账号",
                    !busy && draft?.canCreate == true, ::submitEmailRegister,
                )
                AuthStep.Bind -> form.Action(if (busy) "正在绑定…" else "验证并绑定", canLink, ::submitLink)
                AuthStep.Identity -> {
                    form.Action(if (busy) "正在创建…" else "创建新账号", !busy, { submitted = true; onRegisterAccount() })
                    form.Action("绑定已有邮箱账号", !busy, { choicePage = ChoicePage.Link }, secondary = true)
                }
                AuthStep.Wait -> form.Action("取消", true, onCancelBrowser, secondary = true)
            }
            if (cleanup) form.Action("重试清理", !busy, onRetryCleanup, secondary = true)
        }
        if (entry && alternatives.isNotEmpty()) {
            Spacer(Modifier.height(if (short) 6.dp else 16.dp))
            Text(stringResource(R.string.auth_alternatives), Modifier.fillMaxWidth(), textAlign = TextAlign.Center,
                color = muted, fontSize = 12.sp, lineHeight = 15.sp)
            Spacer(Modifier.height(if (short) 6.dp else 10.dp))
            Row(Modifier.fillMaxWidth().height(IntrinsicSize.Min), horizontalArrangement = Arrangement.spacedBy(if (narrow) 6.dp else 8.dp)) {
                for (method in alternatives) {
                    form.Action(method.label, !busy, { choose(method) }, secondary = true, method = method,
                        modifier = Modifier.weight(1f).fillMaxHeight())
                }
            }
        }
        if ((entry || step == AuthStep.Register) && !(compact && step == AuthStep.Register) && !short) {
            Spacer(Modifier.height(3.dp))
            LegalFooter(openTerms, openPrivacy)
        }
    }

    if (serverOpen) {
        val serverFocus = remember { FocusRequester() }
        AlertDialog(
            onDismissRequest = { serverOpen = false },
            title = { Text("服务器地址", fontSize = 16.sp) },
            text = {
                LaunchedEffect(Unit) { serverFocus.requestFocus() }
                NexField(
                    fieldModifier = Modifier.focusRequester(serverFocus),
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
            modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite },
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
            modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite },
            fontSize = 13.sp,
            lineHeight = 19.sp,
            color = extra.link,
        )
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun LegalFooter(onTerms: () -> Unit, onPrivacy: () -> Unit) {
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    FlowRow(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.Center,
        itemVerticalAlignment = Alignment.CenterVertically,
    ) {
        Text("继续即同意 ", fontSize = 12.sp, color = muted)
        Text(
            "服务条款",
            fontSize = 12.sp,
            color = muted,
            textDecoration = TextDecoration.Underline,
            modifier = Modifier
                .clickable(role = Role.Button, onClick = onTerms)
                .heightIn(min = 44.dp).wrapContentHeight(),
        )
        Text(" 和 ", fontSize = 12.sp, color = muted)
        Text(
            "隐私政策",
            fontSize = 12.sp,
            color = muted,
            textDecoration = TextDecoration.Underline,
            modifier = Modifier
                .clickable(role = Role.Button, onClick = onPrivacy)
                .heightIn(min = 44.dp).wrapContentHeight(),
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

private data class AuthForm(
    val step: AuthStep,
    val busy: Boolean,
    val error: String?,
    val compact: Boolean,
    val narrow: Boolean,
    val short: Boolean,
    val muted: Color,
) {
    val dense = short || (compact && step == AuthStep.Register)
    val control = if (dense) 44.dp else 48.dp
    val gap = when { short -> 6.dp; dense -> 8.dp; else -> 13.dp }
}

@Composable
private fun AuthForm.Field(
    value: String, update: (String) -> Unit, label: String, placeholder: String,
    hint: ContentType, keyboard: KeyboardType, submit: (() -> Unit)? = null,
    autoFocus: Boolean = false, masked: Boolean = false, onFocus: (Boolean) -> Unit = {},
    leading: (@Composable () -> Unit)? = null, trailing: (@Composable () -> Unit)? = null,
) {
    val requester = remember { FocusRequester() }
    var focused by remember { mutableStateOf(false) }
    val colors = MaterialTheme.colorScheme
    val shape = RoundedCornerShape(12.dp)
    val invalid = error != null && when (step) {
        AuthStep.Phone -> if (keyboard == KeyboardType.Phone) !isValidChinaPhone(value) else focused || autoFocus
        AuthStep.Register, AuthStep.Bind -> focused
        else -> true
    }
    val moving = motionEnabled()
    val shake = remember { Animatable(1f) }
    LaunchedEffect(error, moving) {
        if (invalid && moving && (focused || autoFocus)) {
            shake.snapTo(0f)
            shake.animateTo(1f, tween(340, easing = LinearEasing))
        } else shake.snapTo(1f)
    }
    val outline = when {
        invalid -> colors.error
        focused -> colors.primary
        else -> Color.Transparent
    }
    Column {
        if (!short || step !in listOf(AuthStep.Register, AuthStep.Phone, AuthStep.Bind)) {
            Text(label, fontSize = 13.sp, lineHeight = 17.sp,
                fontWeight = FontWeight.Medium, color = colors.onSurface)
            Spacer(Modifier.height(if (compact) 4.dp else 6.dp))
        }
        Row(
            Modifier.fillMaxWidth().heightIn(min = control)
                .graphicsLayer {
                    val f = shake.value
                    translationX = if (f < 1f) -6f * density * (1 - f) * kotlin.math.sin(f * 5 * kotlin.math.PI).toFloat() else 0f
                }
                .drawBehind {
                    if (focused && !invalid) {
                        val glow = 3.dp.toPx()
                        drawRoundRect(
                            color = colors.primary.copy(alpha = .32f),
                            topLeft = Offset(-glow, -glow),
                            size = Size(size.width + glow * 2, size.height + glow * 2),
                            cornerRadius = CornerRadius(15.dp.toPx()),
                        )
                    }
                }
                .background(if (focused || invalid) colors.background else colors.surfaceVariant, shape)
                .border(1.5.dp, outline, shape),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            leading?.invoke()
            BasicTextField(
                value = value,
                onValueChange = { if (!busy) update(it) },
                modifier = Modifier.weight(1f).heightIn(min = control)
                    .focusRequester(requester).onFocusChanged {
                        focused = it.isFocused
                        onFocus(it.isFocused)
                    }
                    .semantics { contentType = hint; contentDescription = label }
                    .padding(start = 14.dp, end = if (trailing == null) 14.dp else 4.dp),
                singleLine = true,
                textStyle = TextStyle(fontSize = 16.sp, color = colors.onSurface),
                cursorBrush = SolidColor(colors.primary),
                visualTransformation = if (masked) PasswordVisualTransformation() else VisualTransformation.None,
                keyboardOptions = KeyboardOptions(keyboardType = keyboard, imeAction = if (submit == null) ImeAction.Next else ImeAction.Done),
                keyboardActions = KeyboardActions(onDone = { if (!busy) submit?.invoke() }),
                decorationBox = { inner ->
                    Box(contentAlignment = Alignment.CenterStart) {
                        if (value.isEmpty()) Text(placeholder, fontSize = 16.sp, lineHeight = 22.sp,
                            color = muted, maxLines = 1, overflow = TextOverflow.Ellipsis)
                        inner()
                    }
                },
            )
            trailing?.invoke()
        }
    }
    LaunchedEffect(autoFocus) { if (autoFocus) requester.requestFocus() }
}

@Composable
private fun AuthForm.Action(
    text: String, enabled: Boolean, onClick: () -> Unit, secondary: Boolean = false,
    method: AuthMethod? = null, modifier: Modifier = Modifier.fillMaxWidth(),
) {
    val colors = MaterialTheme.colorScheme
    val fg = if (secondary) colors.onSurface else colors.onPrimary
    val bg = if (secondary) colors.surfaceVariant else colors.primary
    val stacked = method != null && LocalDensity.current.fontScale > 1.18f
    val size = when {
        method != null -> if (narrow) 12.5.sp else 13.5.sp
        secondary -> 14.sp
        else -> 15.sp
    }
    Box(
        modifier.heightIn(min = if (secondary) 46.dp else control).clip(RoundedCornerShape(12.dp))
            .background(bg.copy(alpha = if (enabled || secondary) 1f else .78f))
            .clickable(enabled = enabled, role = Role.Button, onClick = onClick).padding(horizontal = 4.dp, vertical = 4.dp),
        contentAlignment = Alignment.Center,
    ) {
        if (stacked && method != null) {
            Column(horizontalAlignment = Alignment.CenterHorizontally) {
                AuthMethodIcon(method, fg, 16.dp)
                Text(text, fontSize = size, lineHeight = 18.sp, color = fg, textAlign = TextAlign.Center)
            }
        } else {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(if (narrow) 4.dp else 6.dp)) {
                if (!secondary && busy) AuthSpinner(16.dp, fg)
                if (method != null) AuthMethodIcon(method, fg, 16.dp)
                Text(text, fontSize = size, lineHeight = 20.sp, color = fg, textAlign = TextAlign.Center,
                    fontWeight = if (secondary) FontWeight.Medium else FontWeight.SemiBold)
            }
        }
    }
}

@Composable
private fun CardBackButton(enabled: Boolean, onClick: () -> Unit) {
    Row(
        modifier = Modifier.heightIn(min = 44.dp).clip(RoundedCornerShape(8.dp))
            .clickable(enabled = enabled, role = Role.Button, onClick = onClick).padding(end = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(3.dp),
    ) {
        BackChevron(size = 16.dp, color = MaterialTheme.colorScheme.onSurfaceVariant)
        Text("返回", fontSize = 14.sp, fontWeight = FontWeight.Medium, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

@Composable
private fun IdentityPill(text: String, icon: @Composable () -> Unit) {
    Row(
        Modifier.widthIn(max = 220.dp).background(MaterialTheme.colorScheme.surfaceVariant, RoundedCornerShape(50))
            .heightIn(min = 30.dp).padding(horizontal = 11.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        icon()
        Text(text, fontSize = 12.5.sp, lineHeight = 17.sp, maxLines = 1, overflow = TextOverflow.Ellipsis,
            fontWeight = FontWeight.Medium, color = MaterialTheme.colorScheme.onSurface)
    }
}

@Composable
private fun CodeActionTrailing(text: String, enabled: Boolean, onClick: () -> Unit) {
    Box(
        Modifier.widthIn(max = 132.dp).heightIn(min = 44.dp)
            .clickable(enabled = enabled, role = Role.Button, onClick = onClick).padding(horizontal = 10.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(text, fontSize = 13.sp, lineHeight = 18.sp, fontWeight = FontWeight.Medium, textAlign = TextAlign.Center,
            color = if (enabled) LocalNexExtra.current.link else MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun AuthPanel(
    step: AuthStep, busy: Boolean, error: String?, shy: Boolean, server: String?, onServer: () -> Unit,
    content: @Composable AuthForm.() -> Unit,
) {
    val shared = LocalDuoStage.current
    val stage = shared ?: remember { DuoStageState() }
    if (shared == null) DuoBackdrop(stage)
    val density = LocalDensity.current
    val dark = MaterialTheme.colorScheme.background.luminance() < .5f
    val safe = WindowInsets.safeDrawing.exclude(WindowInsets.ime)
    val target = WindowInsets.imeAnimationTarget
    BoxWithConstraints(Modifier.fillMaxSize().windowInsetsPadding(safe.union(target))) {
        val compact = target.getBottom(density) > 0 || maxHeight < 560.dp
        val short = compact && maxHeight < 445.dp
        val narrow = maxWidth <= 350.dp
        val form = AuthForm(step, busy, error, compact, narrow, short,
            if (dark) Color(0xFF9A9CA4) else Color(0xFF5C616B))
        val side = when { narrow -> 16.dp; form.dense -> 22.dp; else -> 24.dp }
        val top = when { short -> 6.dp; form.dense -> 12.dp; compact -> 16.dp; narrow -> 18.dp; else -> 24.dp }
        val bottom = when { short -> 6.dp; form.dense -> 10.dp; compact -> 12.dp; narrow -> 16.dp; else -> 22.dp }
        val room = when {
            short && maxHeight < 340.dp -> if (server != null) 44.dp else 0.dp
            short -> 44.dp
            compact -> if (step == AuthStep.Register) 60.dp else 76.dp
            else -> maxOf(120.dp, maxHeight * if (step == AuthStep.Register) .23f else .29f)
        }
        val maxPanel = (maxHeight - room).coerceAtLeast(0.dp)
        val minPanel = minOf(maxPanel, maxHeight * if (compact) .55f else .38f)
        var panelHeight by remember { mutableIntStateOf(0) }
        val y = with(density) { safe.getTop(this).toDp() + maxHeight - panelHeight.toDp() }
        SideEffect {
            if (panelHeight > 0) stage.scene = AuthScene(step, y, compact, busy, error != null, shy)
        }
        if (server != null) {
            Box(
                Modifier.align(Alignment.TopEnd).padding(end = 12.dp).heightIn(min = 44.dp)
                    .semantics { contentDescription = "服务器设置"; stateDescription = server }
                    .clickable(enabled = !busy, role = Role.Button, onClick = onServer).padding(horizontal = 11.dp),
                contentAlignment = Alignment.Center,
            ) {
                Text(stringResource(R.string.auth_server),
                    Modifier.background(if (dark) Color(0x8F101626) else Color(0xB8FFFFFF), RoundedCornerShape(50))
                        .padding(horizontal = 10.dp, vertical = 5.dp),
                    fontSize = 12.sp, lineHeight = 18.sp, fontWeight = FontWeight.Medium,
                    color = if (dark) Color(0xFFB8C4DA) else Color(0xFF4B5870))
            }
        }
        val moving = motionEnabled()
        // Enabling more methods in the background must not recreate the email editor.
        val pane = if (step == AuthStep.Email) AuthStep.Entry else step
        val appear = remember(pane) { Animatable(if (moving) 0f else 1f) }
        LaunchedEffect(pane, moving) {
            if (moving) appear.animateTo(1f, tween(240, delayMillis = 110, easing = DuoEase))
            else appear.snapTo(1f)
        }
        val scroll = rememberScrollState()
        LaunchedEffect(pane) { scroll.scrollTo(0) }
        Box(
            Modifier.align(Alignment.BottomCenter).fillMaxWidth().heightIn(minPanel, maxPanel)
                .onSizeChanged { panelHeight = it.height }
                .graphicsLayer {
                    alpha = appear.value
                    translationY = if (moving) (stage.sheet.value - y.value + (1f - appear.value) * 10f) * this.density else 0f
                }
                .verticalScroll(scroll),
            contentAlignment = Alignment.TopCenter,
        ) {
            key(pane) {
                Column(Modifier.widthIn(max = 480.dp).fillMaxWidth()
                    .padding(start = side, end = side, top = top, bottom = bottom)) {
                    form.content()
                }
            }
        }
    }
}

@Composable
private fun AuthSpinner(size: Dp, color: Color) {
    if (motionEnabled()) CircularProgressIndicator(modifier = Modifier.size(size), color = color, strokeWidth = 2.dp)
    else CircularProgressIndicator(progress = { .75f }, modifier = Modifier.size(size), color = color, strokeWidth = 2.dp)
}
