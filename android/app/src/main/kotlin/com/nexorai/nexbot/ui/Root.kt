package com.nexorai.nexbot.ui

import android.webkit.WebView
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.SideEffect
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import kotlinx.coroutines.delay
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.nexorai.nexbot.data.StoredConnection
import com.nexorai.nexbot.sync.Repository
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map

private data class RootProjection(
    val phase: Repository.Phase,
    val connection: StoredConnection?,
    val selectedBotId: String?,
    val pendingNavigation: Repository.NavigationRequest?,
    val startingError: String?,
)

private data class LoginProjection(
    val phase: Repository.Phase,
    val connection: StoredConnection?,
    val busy: Boolean,
    val error: String?,
    val notice: String?,
    val hasPendingCleanupRetry: Boolean,
    val loginMethods: List<String>,
    val loginMethodsFor: String?,
    val sms: Repository.SmsCode?,
    val browserLogin: String?,
    val choiceProvider: String?,
    val choiceDisplay: String?,
)

private fun Repository.UiState.toRootProjection(): RootProjection = RootProjection(
    phase = phase,
    connection = connection,
    selectedBotId = selectedBotId,
    pendingNavigation = pendingNavigation,
    startingError = if (phase == Repository.Phase.Starting) error else null,
)

private fun Repository.UiState.toLoginProjection(): LoginProjection = LoginProjection(
    phase = phase,
    connection = connection,
    busy = busy,
    error = error,
    notice = notice,
    hasPendingCleanupRetry = hasPendingCleanupRetry,
    loginMethods = loginMethods,
    loginMethodsFor = loginMethodsFor,
    sms = sms,
    browserLogin = browserLogin,
    choiceProvider = choiceProvider,
    choiceDisplay = choiceDisplay,
)

@Composable
fun NexBotRoot(repository: Repository) {
    val initial = remember(repository) { repository.state.value.toRootProjection() }
    val rootFlow = remember(repository) {
        repository.state.map { it.toRootProjection() }.distinctUntilChanged()
    }
    val root by rootFlow.collectAsStateWithLifecycle(initialValue = initial)
    NexTheme {
        Surface(modifier = Modifier.fillMaxSize(), color = MaterialTheme.colorScheme.background) {
            val stage = remember(repository) { DuoStageState() }
            val ready = root.phase == Repository.Phase.Ready
            var stageVisible by remember(repository) { mutableStateOf(!ready) }
            val starting = root.phase == Repository.Phase.Starting
            LaunchedEffect(ready) {
                if (!ready) {
                    stageVisible = true
                    stage.handingOff = true
                    stage.landing = null
                }
            }
            var showingLaunch by rememberSaveable {
                val state = repository.state.value
                mutableStateOf(!ready && !state.hasPendingCleanupRetry && state.choiceProvider == null &&
                    state.browserLogin == null && state.error == null)
            }
            LaunchedEffect(ready, root.startingError) {
                if (!ready && root.startingError == null && showingLaunch) delay(900)
                showingLaunch = false
            }
            val intro = showingLaunch && animationsAllowed() && root.startingError == null
            CompositionLocalProvider(LocalDuoStage provides stage, LocalDuoIntro provides intro) {
                Box(Modifier.fillMaxSize()) {
                    if (ready) {
                        val workspaceState = remember(root) {
                            Repository.UiState(
                                phase = root.phase,
                                connection = root.connection,
                                selectedBotId = root.selectedBotId,
                                pendingNavigation = root.pendingNavigation,
                            )
                        }
                        WorkspaceScreen(workspaceState, repository)
                    } else if (starting) {
                        SideEffect { stage.scene = null }
                        if (root.connection != null) WarmWebView()
                    }
                    // The same five layers remain mounted while the WebView starts underneath.
                    if (stageVisible) DuoBackdrop(stage, ready) { stageVisible = false }
                    // Start loading the server's methods even before the introduction has finished.
                    if (root.phase == Repository.Phase.Login) LoginRoute(repository)
                    when {
                        ready -> Unit
                        root.startingError != null -> StartingError(root.startingError.orEmpty(), repository::retry)
                        intro || starting -> Box(
                            Modifier.fillMaxSize().semantics { contentDescription = "NexBot 正在启动" }
                                .clickable(enabled = intro, role = Role.Button, onClickLabel = "继续") { showingLaunch = false },
                        )
                        else -> Unit
                    }
                }
            }
        }
    }
}

@Composable
private fun LoginRoute(repository: Repository) {
    val initial = remember(repository) { repository.state.value.toLoginProjection() }
    val loginFlow = remember(repository) {
        repository.state.map { it.toLoginProjection() }.distinctUntilChanged()
    }
    val login by loginFlow.collectAsStateWithLifecycle(initialValue = initial)
    val loginState = remember(login) {
        Repository.UiState(
            phase = login.phase,
            connection = login.connection,
            busy = login.busy,
            error = login.error,
            notice = login.notice,
            hasPendingCleanupRetry = login.hasPendingCleanupRetry,
            loginMethods = login.loginMethods,
            loginMethodsFor = login.loginMethodsFor,
            sms = login.sms,
            browserLogin = login.browserLogin,
            choiceProvider = login.choiceProvider,
            choiceDisplay = login.choiceDisplay,
        )
    }
    ConnectScreen(
        loginState,
        onLogin = repository::login,
        onContinueEmail = repository::continueEmail,
        onRequestRegistrationCode = repository::requestRegistrationCode,
        onRegisterEmail = repository::registerEmail,
        onResetAuthForm = repository::resetAuthForm,
        onLoadMethods = repository::loadLoginMethods,
        onSendCode = repository::sendSmsCode,
        onVerifyCode = repository::verifySmsCode,
        onBrowserLogin = repository::startBrowserLogin,
        onCancelBrowser = repository::cancelBrowserLogin,
        onLinkAccount = repository::linkAccount,
        onRegisterAccount = repository::registerAccount,
        onCancelChoice = repository::cancelAccountChoice,
        onRetryCleanup = repository::retry,
    )
}

/**
 * Loads the WebView engine while the saved login is being confirmed, instead of after it: the first WebView of a process
 * has to map Chromium and start its renderer. This one stays blank, unattached and without scripts or a bridge, and only
 * lives until the workspace has created its own.
 */
@Composable
private fun WarmWebView() {
    val context = LocalContext.current
    var web by remember { mutableStateOf<WebView?>(null) }
    LaunchedEffect(Unit) {
        // Let the launch mascot reach the screen first.
        repeat(2) { withFrameNanos { } }
        web = runCatching { WebView(context) }.getOrNull()
    }
    DisposableEffect(Unit) { onDispose { web?.destroy() } }
}

@Composable
private fun StartingError(error: String, onRetry: () -> Unit) {
    Column(
        modifier = Modifier.fillMaxSize().padding(horizontal = 24.dp, vertical = 36.dp),
        verticalArrangement = Arrangement.Bottom,
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Text(
            error,
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            textAlign = TextAlign.Center,
        )
        Spacer(Modifier.height(16.dp))
        NexButton("重试", onClick = onRetry)
    }
}
