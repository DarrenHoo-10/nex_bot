package com.nexorai.nexbot.ui

import android.webkit.WebView
import androidx.compose.foundation.layout.Arrangement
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
            when (root.phase) {
                Repository.Phase.Starting -> {
                    StartingScreen(error = root.startingError, onRetry = repository::retry)
                    if (root.connection != null) WarmWebView()
                }
                Repository.Phase.Login -> LoginRoute(repository)
                Repository.Phase.Ready -> {
                    val workspaceState = remember(root) {
                        Repository.UiState(
                            phase = root.phase,
                            connection = root.connection,
                            selectedBotId = root.selectedBotId,
                            pendingNavigation = root.pendingNavigation,
                        )
                    }
                    WorkspaceScreen(workspaceState, repository)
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
private fun StartingScreen(error: String?, onRetry: () -> Unit) {
    Column(
        modifier = Modifier.fillMaxSize().padding(horizontal = 24.dp),
        verticalArrangement = Arrangement.Center,
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        if (error == null) {
            LaunchMascot()
        } else {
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
}
