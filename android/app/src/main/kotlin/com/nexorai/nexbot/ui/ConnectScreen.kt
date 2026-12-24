package com.nexorai.nexbot.ui

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.BorderStroke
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
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.nexorai.nexbot.core.CoreOrigin
import com.nexorai.nexbot.sync.Repository
import kotlinx.coroutines.delay

const val DefaultOrigin = "https://bot.nexorai.com.cn"

private const val ModeSms = "sms"
private const val ModePassword = "password"

/** Browser sign-in this app offers, in button order. Native `apple` belongs to the Apple apps. */
private val BrowserProviders = listOf("google", "apple")

/**
 * The web login card from `doc/ui/login-light.png`: mark, title, the form and
 * one blue button. Core lists the methods: a texted code (first when offered),
 * email and password, and Google/Apple in the system browser. Until Core
 * answers, the password form shows as it always did. The Core address is not a
 * field (the web gets it from the desktop shell); it lives behind the small
 * footer line so a self-hosted Core is still reachable.
 */
@Composable
fun ConnectScreen(
    state: Repository.UiState,
    onLogin: (String, String, String) -> Unit,
    onLoadMethods: (String) -> Unit = {},
    onSendCode: (String, String) -> Unit = { _, _ -> },
    onVerifyCode: (String, String, String) -> Unit = { _, _, _ -> },
    onBrowserLogin: (String, String) -> Unit = { _, _ -> },
    onCancelBrowser: () -> Unit = {},
    onLinkAccount: (String, String) -> Unit = { _, _ -> },
    onRegisterAccount: () -> Unit = {},
    onCancelChoice: () -> Unit = {},
    onRetryCleanup: () -> Unit = {},
) {
    val extra = LocalNexExtra.current
    val uriHandler = LocalUriHandler.current
    val savedAccount = state.connection?.account.orEmpty()
    val savedEmail = '@' in savedAccount
    var origin by rememberSaveable { mutableStateOf(state.connection?.origin?.takeIf { it.isNotBlank() } ?: DefaultOrigin) }
    var account by rememberSaveable { mutableStateOf(if (savedEmail) savedAccount else "") }
    val choice = state.choiceProvider
    var password by remember(origin, choice) { mutableStateOf("") }
    var phone by rememberSaveable { mutableStateOf(if (savedEmail) "" else savedAccount) }
    var code by remember(origin, choice) { mutableStateOf("") }
    var chosenMode by rememberSaveable { mutableStateOf<String?>(null) }
    var sending by rememberSaveable { mutableStateOf(false) }
    var serverOpen by rememberSaveable { mutableStateOf(false) }
    var serverDraft by rememberSaveable { mutableStateOf(origin) }

    LaunchedEffect(origin) { onLoadMethods(origin) }

    val methods = if (state.loginMethodsFor == origin) state.loginMethods else emptyList()
    val providers = BrowserProviders.filter { "browser:$it" in methods }
    val hasSms = ModeSms in methods
    // An unknown, empty or unfamiliar list keeps the password form.
    val hasPassword = ModePassword in methods || (!hasSms && providers.isEmpty())
    val hasTypedEmailOrPassword = account.isNotEmpty() || password.isNotEmpty()
    val hasTypedPhoneOrCode = phone.isNotEmpty() || code.isNotEmpty()
    val mode = chosenMode?.takeIf { (it == ModeSms && hasSms) || (it == ModePassword && hasPassword) }
        ?: when {
            hasTypedEmailOrPassword && hasPassword -> ModePassword
            hasTypedPhoneOrCode && hasSms -> ModeSms
            hasSms && !(savedEmail && hasPassword) -> ModeSms
            else -> ModePassword
        }
    val showForm = (mode == ModeSms && hasSms) || (mode == ModePassword && hasPassword)

    val sms = state.sms
    val codeSent = sms != null && sms.origin == origin && sms.account == phone.trim()
    var now by remember { mutableLongStateOf(System.currentTimeMillis()) }
    LaunchedEffect(sms?.resendAt) {
        now = System.currentTimeMillis()
        val until = sms?.resendAt ?: return@LaunchedEffect
        while (now < until) {
            delay(1_000)
            now = System.currentTimeMillis()
        }
    }
    val resendIn = sms?.takeIf { codeSent }?.let { ((it.resendAt - now + 999) / 1_000).coerceAtLeast(0L) } ?: 0L

    val canSubmit = !state.busy && account.isNotBlank() && password.isNotEmpty()
    val canSend = !state.busy && phone.isNotBlank() && (!codeSent || resendIn == 0L)
    val canVerify = !state.busy && codeSent && code.length == 6
    val sendCode = {
        sending = true
        code = ""
        onSendCode(origin, phone)
    }
    val verifyCode = {
        sending = false
        onVerifyCode(origin, phone, code)
    }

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
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 24.dp, vertical = 32.dp)
                .widthIn(max = 420.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Surface(
                shape = RoundedCornerShape(22.dp),
                color = MaterialTheme.colorScheme.surface,
                border = BorderStroke(1.dp, MaterialTheme.colorScheme.outline),
                shadowElevation = 8.dp,
                modifier = Modifier.fillMaxWidth(),
            ) {
                Column(modifier = Modifier.padding(32.dp)) card@{
                    NexMark(56.dp)
                    Spacer(Modifier.height(24.dp))
                    if (choice != null) {
                        AccountChoiceForm(
                            choice, phone.trim(), account, state.busy, state.error,
                            onLinkAccount, onRegisterAccount, onCancelChoice,
                        )
                        return@card
                    }
                    Text(
                        "登录 NexBot",
                        fontSize = 24.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = MaterialTheme.colorScheme.onBackground,
                    )

                    if (state.phase == Repository.Phase.Starting) {
                        Spacer(Modifier.height(16.dp))
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            CircularProgressIndicator(modifier = Modifier.size(12.dp), strokeWidth = 1.5.dp)
                            Spacer(Modifier.size(8.dp))
                            Text("正在检查登录状态…", fontSize = 12.sp, color = MaterialTheme.colorScheme.onSurfaceVariant)
                        }
                    }
                    state.notice?.let { notice ->
                        Spacer(Modifier.height(12.dp))
                        Text(notice, fontSize = 12.sp, color = MaterialTheme.colorScheme.error)
                    }

                    val waiting = state.browserLogin
                    if (waiting != null) {
                        BrowserWait(waiting, onCancelBrowser)
                    } else {
                        if (hasSms && hasPassword) {
                            Spacer(Modifier.height(22.dp))
                            ModeTabs(mode, enabled = !state.busy) { chosenMode = it }
                        }
                        if (showForm) {
                            Spacer(Modifier.height(if (hasSms && hasPassword) 18.dp else 26.dp))
                        }
                        if (showForm && mode == ModeSms) {
                            NexField(
                                value = phone,
                                onValueChange = {
                                    phone = it
                                    if (chosenMode == null) chosenMode = ModeSms
                                },
                                label = "手机号",
                                placeholder = "输入手机号",
                                enabled = !state.busy,
                                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Phone, imeAction = ImeAction.Next),
                            )
                            Spacer(Modifier.height(14.dp))
                            Row(verticalAlignment = Alignment.Bottom) {
                                Box(Modifier.weight(1f)) {
                                    NexField(
                                        value = code,
                                        onValueChange = { value ->
                                            code = value.filter { it.isDigit() }.take(6)
                                            if (chosenMode == null) chosenMode = ModeSms
                                        },
                                        label = "验证码",
                                        placeholder = "6 位验证码",
                                        enabled = !state.busy,
                                        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number, imeAction = ImeAction.Done),
                                        keyboardActions = KeyboardActions(onDone = { if (canVerify) verifyCode() }),
                                    )
                                }
                                Spacer(Modifier.size(8.dp))
                                NexOutlineButton(
                                    text = when {
                                        state.busy && sending -> "发送中…"
                                        codeSent && resendIn > 0 -> "$resendIn 秒后重发"
                                        codeSent -> "重新获取"
                                        else -> "获取验证码"
                                    },
                                    onClick = sendCode,
                                    enabled = canSend,
                                    height = 44.dp,
                                )
                            }
                        } else if (showForm) {
                            NexField(
                                value = account,
                                onValueChange = {
                                    account = it
                                    if (chosenMode == null) chosenMode = ModePassword
                                },
                                label = "邮箱",
                                placeholder = "输入你的邮箱",
                                enabled = !state.busy,
                                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Email, imeAction = ImeAction.Next),
                            )
                            Spacer(Modifier.height(14.dp))
                            NexField(
                                value = password,
                                onValueChange = {
                                    password = it
                                    if (chosenMode == null) chosenMode = ModePassword
                                },
                                label = "密码",
                                placeholder = "输入密码",
                                enabled = !state.busy,
                                password = true,
                                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password, imeAction = ImeAction.Done),
                                keyboardActions = KeyboardActions(onDone = { if (canSubmit) onLogin(origin, account, password) }),
                            )
                        }
                        val displayError = state.error ?: if (state.hasPendingCleanupRetry) "退出清理未完成，请重试" else null
                        displayError?.let { error ->
                            Spacer(Modifier.height(12.dp))
                            Text(error, fontSize = 12.sp, color = MaterialTheme.colorScheme.error)
                        }
                        if (state.hasPendingCleanupRetry) {
                            Spacer(Modifier.height(10.dp))
                            NexOutlineButton(
                                text = "重试清理",
                                onClick = onRetryCleanup,
                                enabled = !state.busy,
                                modifier = Modifier.fillMaxWidth(),
                            )
                        }
                        if (showForm && mode == ModeSms) {
                            Spacer(Modifier.height(20.dp))
                            NexButton(
                                text = if (state.busy && !sending) "正在登录…" else "登录",
                                onClick = verifyCode,
                                enabled = canVerify,
                                modifier = Modifier.fillMaxWidth(),
                            )
                            if (hasPassword) {
                                Spacer(Modifier.height(14.dp))
                                Box(
                                    modifier = Modifier.fillMaxWidth(),
                                    contentAlignment = Alignment.Center,
                                ) {
                                    Text(
                                        "已有邮箱账号？用邮箱登录",
                                        fontSize = 12.sp,
                                        color = extra.link,
                                        modifier = Modifier
                                            .padding(vertical = 2.dp)
                                            .clickable(enabled = !state.busy) { chosenMode = ModePassword },
                                    )
                                }
                            }
                        } else if (showForm) {
                            Spacer(Modifier.height(20.dp))
                            NexButton(
                                text = if (state.busy) "正在登录…" else "登录",
                                onClick = { onLogin(origin, account, password) },
                                enabled = canSubmit,
                                modifier = Modifier.fillMaxWidth(),
                            )
                            Spacer(Modifier.height(16.dp))
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.Center,
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Text("没有账号？", fontSize = 12.sp, color = MaterialTheme.colorScheme.onSurfaceVariant)
                                Spacer(Modifier.size(5.dp))
                                Text(
                                    "去注册",
                                    fontSize = 12.sp,
                                    color = extra.link,
                                    modifier = Modifier
                                        .padding(vertical = 2.dp)
                                        .clickable { runCatching { uriHandler.openUri("https://user.nexorai.com.cn/register/nexbot") } },
                                )
                            }
                        }
                        if (providers.isNotEmpty()) {
                            Spacer(Modifier.height(20.dp))
                            if (showForm) {
                                OrDivider()
                                Spacer(Modifier.height(14.dp))
                            }
                            providers.forEachIndexed { index, provider ->
                                if (index > 0) Spacer(Modifier.height(10.dp))
                                NexOutlineButton(
                                    text = browserButtonLabel(provider),
                                    onClick = {
                                        sending = false
                                        onBrowserLogin(origin, provider)
                                    },
                                    enabled = !state.busy,
                                    modifier = Modifier.fillMaxWidth(),
                                    height = 44.dp,
                                )
                            }
                        }
                    }
                }
            }
            Spacer(Modifier.height(16.dp))
            Row(
                horizontalArrangement = Arrangement.spacedBy(10.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    "服务器：${originLabel(origin)}",
                    fontSize = 12.sp,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    textAlign = TextAlign.Center,
                    modifier = Modifier
                        .weight(1f, fill = false)
                        .semantics { contentDescription = "服务器设置" }
                        .clickable(enabled = !state.busy && state.browserLogin == null && choice == null) {
                            serverDraft = origin
                            serverOpen = true
                        }
                        .padding(vertical = 4.dp),
                )
                Text("·", fontSize = 12.sp, color = MaterialTheme.colorScheme.onSurfaceVariant)
                Text(
                    "隐私政策",
                    fontSize = 12.sp,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier
                        .clickable { runCatching { uriHandler.openUri(privacyUrl(origin)) } }
                        .padding(vertical = 4.dp),
                )
            }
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
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri, imeAction = ImeAction.Done),
                )
            },
            confirmButton = {
                TextButton(onClick = {
                    origin = serverDraft.trim().trimEnd('/').ifEmpty { DefaultOrigin }
                    serverOpen = false
                }) { Text("保存") }
            },
            dismissButton = {
                TextButton(onClick = { serverOpen = false }) { Text("取消") }
            },
        )
    }
}

private enum class ChoicePage { Choose, Link, ConfirmRegistration }

@Composable
private fun AccountChoiceForm(
    provider: String,
    phone: String,
    initialEmail: String,
    busy: Boolean,
    error: String?,
    onLink: (String, String) -> Unit,
    onRegister: () -> Unit,
    onCancel: () -> Unit,
) {
    var page by remember(provider) { mutableStateOf(ChoicePage.Choose) }
    var email by remember(provider) { mutableStateOf(initialEmail) }
    var password by remember(provider, page) { mutableStateOf("") }
    var submitted by remember(provider, page) { mutableStateOf(false) }
    val canLink = !busy && email.isNotBlank() && password.isNotEmpty()
    val link = {
        if (canLink) {
            submitted = true
            onLink(email, password)
            password = ""
        }
    }
    BackHandler { if (!busy) onCancel() }
    val title = when (page) {
        ChoicePage.Choose -> if (provider == "phone") "这个号码还没有账号" else "此 ${providerName(provider)} 账号尚未绑定"
        ChoicePage.Link -> "绑定原账号"
        ChoicePage.ConfirmRegistration -> "注册独立账号？"
    }
    Text(title, fontSize = 21.sp, fontWeight = FontWeight.SemiBold)
    Spacer(Modifier.height(14.dp))
    when (page) {
        ChoicePage.Choose -> {
            Text("绑定原账号，就能继续使用原来的聊天和记忆。", fontSize = 14.sp, color = MaterialTheme.colorScheme.onSurfaceVariant)
            if (provider == "phone" && phone.isNotEmpty()) {
                Spacer(Modifier.height(12.dp))
                Text(phone, fontSize = 15.sp, fontWeight = FontWeight.Medium)
            }
        }
        ChoicePage.Link -> {
            NexField(
                value = email, onValueChange = { email = it }, label = "原账号邮箱", placeholder = "输入原邮箱",
                enabled = !busy, keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Email, imeAction = ImeAction.Next),
            )
            Spacer(Modifier.height(14.dp))
            NexField(
                value = password, onValueChange = { password = it }, label = "原账号密码", placeholder = "输入密码",
                enabled = !busy, password = true,
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password, imeAction = ImeAction.Done),
                keyboardActions = KeyboardActions(onDone = { link() }),
            )
        }
        ChoicePage.ConfirmRegistration -> Text(
            "新账号将创建空白工作区，不包含原账号的聊天、记忆和文件。",
            fontSize = 14.sp, color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
    if (submitted && error != null) {
        Spacer(Modifier.height(12.dp))
        Text(error, fontSize = 12.sp, color = MaterialTheme.colorScheme.error)
    }
    Spacer(Modifier.height(20.dp))
    if (page == ChoicePage.Link) {
        NexButton(if (busy) "正在绑定…" else "登录并绑定", link, Modifier.fillMaxWidth(), enabled = canLink)
        Spacer(Modifier.height(10.dp))
        NexOutlineButton("返回选择", { page = ChoicePage.Choose }, Modifier.fillMaxWidth(), enabled = !busy, height = 44.dp)
    } else {
        val confirming = page == ChoicePage.ConfirmRegistration
        NexButton(
            if (confirming) "改为绑定原账号" else "用原邮箱登录并绑定",
            { page = ChoicePage.Link }, Modifier.fillMaxWidth(), enabled = !busy,
        )
        Spacer(Modifier.height(10.dp))
        NexOutlineButton(
            text = if (!confirming) "注册新账号" else if (busy) "正在注册…" else "确认注册新账号",
            onClick = {
                if (confirming) {
                    submitted = true
                    onRegister()
                } else page = ChoicePage.ConfirmRegistration
            },
            modifier = Modifier.fillMaxWidth(), enabled = !busy, height = 44.dp,
        )
    }
    TextButton(onClick = onCancel, enabled = !busy, modifier = Modifier.fillMaxWidth()) { Text("取消") }
}

/** 手机号 | 邮箱, shown only when Core offers both. */
@Composable
private fun ModeTabs(mode: String, enabled: Boolean, onSelect: (String) -> Unit) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .height(36.dp)
            .clip(RoundedCornerShape(8.dp))
            .background(MaterialTheme.colorScheme.onSurface.copy(alpha = 0.06f))
            .padding(3.dp),
    ) {
        for ((value, label) in listOf(ModeSms to "手机号", ModePassword to "邮箱")) {
            val active = value == mode
            Box(
                modifier = Modifier
                    .weight(1f)
                    .fillMaxHeight()
                    .clip(RoundedCornerShape(6.dp))
                    .background(if (active) MaterialTheme.colorScheme.surface else Color.Transparent)
                    .selectable(selected = active, enabled = enabled, role = Role.Tab, onClick = { onSelect(value) }),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    label,
                    fontSize = 13.sp,
                    fontWeight = if (active) FontWeight.SemiBold else FontWeight.Normal,
                    color = if (active) MaterialTheme.colorScheme.onSurface else MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        }
    }
}

@Composable
private fun OrDivider() {
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
        Box(Modifier.weight(1f).height(1.dp).background(MaterialTheme.colorScheme.outline))
        Text(
            "或",
            fontSize = 12.sp,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.padding(horizontal = 10.dp),
        )
        Box(Modifier.weight(1f).height(1.dp).background(MaterialTheme.colorScheme.outline))
    }
}

/** A browser login in progress: the app polls Core until it finishes, fails or is cancelled. */
@Composable
private fun BrowserWait(provider: String, onCancel: () -> Unit) {
    Spacer(Modifier.height(26.dp))
    Row(verticalAlignment = Alignment.CenterVertically) {
        CircularProgressIndicator(modifier = Modifier.size(14.dp), strokeWidth = 1.5.dp)
        Spacer(Modifier.size(10.dp))
        Text(
            "等待浏览器完成 ${providerName(provider)} 登录…",
            fontSize = 13.sp,
            color = MaterialTheme.colorScheme.onSurface,
        )
    }
    Spacer(Modifier.height(20.dp))
    NexOutlineButton(text = "取消", onClick = onCancel, modifier = Modifier.fillMaxWidth(), height = 44.dp)
}

private fun providerName(provider: String): String = when (provider) {
    "google" -> "Google"
    "apple" -> "Apple"
    else -> provider
}

/** Each provider's own wording for its button. */
private fun browserButtonLabel(provider: String): String = when (provider) {
    "google" -> "使用 Google 账号登录"
    "apple" -> "通过 Apple 登录"
    else -> "使用 ${providerName(provider)} 登录"
}

private fun originLabel(origin: String): String =
    origin.substringAfter("://").trimEnd('/').ifEmpty { origin }

private fun privacyUrl(origin: String): String {
    val parsed = CoreOrigin.parse(origin)
    val base = (parsed as? CoreOrigin.Result.Valid)?.origin
        ?.takeIf { it.startsWith("https://", ignoreCase = true) }
        ?: DefaultOrigin
    return "${base.trimEnd('/')}/privacy.html"
}
