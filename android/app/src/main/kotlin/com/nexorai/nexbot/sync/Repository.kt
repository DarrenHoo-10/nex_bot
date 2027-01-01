package com.nexorai.nexbot.sync

import com.nexorai.nexbot.core.AccountChoice
import com.nexorai.nexbot.core.ApprovalRow
import com.nexorai.nexbot.core.BotRow
import com.nexorai.nexbot.core.BrowserLoginTransaction
import com.nexorai.nexbot.core.Copy
import com.nexorai.nexbot.core.CoreClient
import com.nexorai.nexbot.core.CoreException
import com.nexorai.nexbot.core.CoreOrigin
import com.nexorai.nexbot.core.CoreState
import com.nexorai.nexbot.core.EmailContinueResult
import com.nexorai.nexbot.core.EmailRegisterResult
import com.nexorai.nexbot.core.IdentityInfo
import com.nexorai.nexbot.core.LiveFrame
import com.nexorai.nexbot.core.LoginResult
import com.nexorai.nexbot.core.LoginTransaction
import com.nexorai.nexbot.core.MessageFeed
import com.nexorai.nexbot.core.MessageRow
import com.nexorai.nexbot.core.SessionInfo
import com.nexorai.nexbot.core.ResumedSession
import com.nexorai.nexbot.core.StreamingText
import com.nexorai.nexbot.core.SyncPolicy
import com.nexorai.nexbot.core.SyncState
import com.nexorai.nexbot.core.TaskRow
import com.nexorai.nexbot.core.UploadedAttachment
import com.nexorai.nexbot.data.ConnectionStore
import com.nexorai.nexbot.data.StoredConnection
import com.nexorai.nexbot.notifications.NotificationRequestMeta
import com.nexorai.nexbot.notifications.NotificationRules
import com.nexorai.nexbot.notifications.Notifier
import com.nexorai.nexbot.notifications.notificationAccountDigest
import com.nexorai.nexbot.ui.CompanionLook
import java.io.IOException
import java.net.URI
import java.security.MessageDigest
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.util.Base64
import java.util.UUID
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

/**
 * The phone's session and screen state.
 *
 * Two registries of truth: Core owns bots, messages, tasks and approvals; this
 * class owns exactly one live stream and the coalescing rules that keep a
 * cellular radio from being asked for the whole state on every token. All
 * timing constants come from [SyncPolicy], which is tested on the JVM without
 * an Android runtime.
 *
 * Every public method is fire-and-forget from the UI. State transitions happen
 * inside one [MutableStateFlow]; the composition only reads.
 */
class Repository(
    private val store: ConnectionStore,
    private val notifier: Notifier = Notifier.None,
    private val clientFactory: (String) -> CoreClient = { CoreClient(it) },
    private val scope: CoroutineScope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate),
    private val deviceName: () -> String = { "Android" },
    private val clock: () -> Long = System::currentTimeMillis,
    private val tailDelayMs: Long = SyncPolicy.TAIL_COALESCE_MS,
    private val snapshotMinIntervalMs: Long = SyncPolicy.SNAPSHOT_MIN_INTERVAL_MS,
    private val tickMs: Long = SyncPolicy.SNAPSHOT_TICK_MS,
    private val backgroundGraceMs: Long = 60_000,
    /** Opens a URL in the system browser (never a WebView); false when nothing could open it. */
    private val openBrowser: (String) -> Boolean = { false },
    private val onSessionEnd: () -> Unit = {},
    private val onClearWorkspaceData: suspend (namespaces: List<String>, webOrigins: List<String>) -> Boolean = { _, _ -> true },
    private val persistDispatcher: CoroutineDispatcher = Dispatchers.IO,
    private val onStaleExpireIgnored: () -> Unit = {},
) {
    enum class Phase { Starting, Login, Ready }

    /** A login code sent to [account] through the Core typed as [origin]; another may be asked for at [resendAt]. */
    data class SmsCode(val origin: String, val account: String, val resendAt: Long)

    data class SessionSnapshot(
        val origin: String,
        val sessionId: String,
        val token: String,
        val persistenceGeneration: Long,
        val storageEpoch: Long,
        val streamEpoch: Long,
    )

    internal enum class BridgeInterruptionAction { RECONNECT_IMMEDIATELY, FORWARD_REVOKED, ERROR_BACKOFF, STOP }

    private enum class ExpireOutcome { IGNORED, COMMITTED, PERSIST_FAILED }

    private enum class UnauthorizedOutcome { EXPIRED, IGNORED_ROTATED, DEFERRED_TRANSIENT }

    /** Deep-link target for a notification tap or foreground active-view tracking. */
    sealed interface NotificationTarget {
        data class Bot(val botId: String) : NotificationTarget

        data class CliSession(val sessionKey: String) : NotificationTarget
    }

    /** A monotonic navigation request delivered to the workspace WebView and consumed once handled. */
    data class NavigationRequest(
        val target: NotificationTarget,
        val nonce: Long,
    )

    private data class PendingNotificationOpen(
        val target: NotificationTarget,
        val expectedAccountDigest: String?,
    )

    data class UiState(
        val phase: Phase = Phase.Starting,
        val connection: StoredConnection? = null,
        val bots: List<BotRow> = emptyList(),
        val tasks: List<TaskRow> = emptyList(),
        val approvals: List<ApprovalRow> = emptyList(),
        val messages: List<MessageRow> = emptyList(),
        val streaming: List<StreamingText> = emptyList(),
        val selectedBotId: String? = null,
        val pendingNavigation: NavigationRequest? = null,
        val hasMore: Boolean = false,
        val connected: Boolean = false,
        val busy: Boolean = false,
        val error: String? = null,
        val notice: String? = null,
        /** True when a prior logout/cleanup failed to persist or clear local workspace data and can be retried. */
        val hasPendingCleanupRetry: Boolean = false,
        /** Sign-in methods of the Core typed as [loginMethodsFor] (`GET /api/client/identity`); empty until known. */
        val loginMethods: List<String> = emptyList(),
        val loginMethodsFor: String? = null,
        val sms: SmsCode? = null,
        /** The provider (`google`, `apple`) of a browser login waiting for its result. */
        val browserLogin: String? = null,
        /** Only the verified provider and its masked display label are public. The binding token stays in memory here. */
        val choiceProvider: String? = null,
        val choiceDisplay: String? = null,
    ) {
        val selectedBot: BotRow? get() = bots.firstOrNull { it.id == selectedBotId }

        val activeTasks: List<TaskRow>
            get() = tasks.filter { it.botId == selectedBotId && !Copy.isTerminal(it.status) }

        val pendingApprovals: List<ApprovalRow>
            get() = approvals.filter { it.botId == selectedBotId }

        val streamingText: String? get() = streaming.firstOrNull()?.text?.takeIf { it.isNotBlank() }
    }

    private val _state = MutableStateFlow(UiState())
    val state: StateFlow<UiState> = _state.asStateFlow()

    @Volatile private var client: CoreClient? = null
    private var streamJob: Job? = null
    private var pollJob: Job? = null
    private var reloadJob: Job? = null
    private var refreshJob: Job? = null
    private var backgroundJob: Job? = null
    private var started = false
    @Volatile private var foreground = true
    private val _liveStreamActive = MutableStateFlow(false)
    val liveStreamActive: StateFlow<Boolean> = _liveStreamActive.asStateFlow()
    private val _cliNotificationsEnabled = MutableStateFlow(false) // Wait for the signed-in workspace preference.
    val cliNotificationsEnabled: StateFlow<Boolean> = _cliNotificationsEnabled.asStateFlow()
    private val _notificationRules = MutableStateFlow(NotificationRules.ALL_OFF)
    val notificationRules: StateFlow<NotificationRules> = _notificationRules.asStateFlow()
    @Volatile private var notificationPreferenceExplicit = false
    @Volatile private var activeTarget: NotificationTarget? = null
    @Volatile private var botsAnnounceSeeded = false
    private val announcedBotSeq = mutableMapOf<String, Long>()
    @Volatile private var refreshInFlight = false
    private var refreshDeferred: CompletableDeferred<Unit>? = null
    private val logoutBarrierCounts = mutableMapOf<String, Int>()
    private val streamResumeDeferredByLogout = mutableSetOf<String>()
    @Volatile private var streamGeneration = 0L
    private val _sessionStreamEpoch = MutableStateFlow(0L)
    val sessionStreamEpoch: StateFlow<Long> = _sessionStreamEpoch.asStateFlow()
    private var refreshCeiling = 0L
    private var cursor: String? = null
    @Volatile private var loadedSync: SyncState? = null
    private val syncLock = Any()
    private val persistenceLock = Any()
    @Volatile private var persistenceGeneration = 0L
    private val workspaceStorageGeneration = AtomicLong(0L)
    private data class PendingStoreCommit(
        val epoch: Long,
        val expectedGeneration: Long,
    )
    private data class PendingCleanupSpec(
        val namespaces: List<String>,
        val webOrigins: List<String>,
        val teardown: (suspend () -> Boolean)? = null,
        val pendingStoreCommit: PendingStoreCommit? = null,
    )
    private val cleanupLock = Any()
    private var pendingCleanupJob: Job? = null
    private var failedCleanupSpec: PendingCleanupSpec? = null
    private val workspaceLock = Any()
    private var activeWorkspaceTeardown: (suspend () -> Boolean)? = null
    private data class BridgeStreamHook(
        val onBeforeRefresh: () -> Unit,
        val onAfterRefresh: () -> Unit,
    )
    private val bridgeStreamHooks = mutableListOf<BridgeStreamHook>()
    private var bootstrapJob: Job? = null
    private val bootstrapWake = Channel<Unit>(Channel.CONFLATED)
    private data class SessionOwnership(
        val client: CoreClient,
        val connection: StoredConnection,
        val generation: Long,
    )
    private data class History(val messages: List<MessageRow>, val hasMore: Boolean)
    private val localHistory = LinkedHashMap<String, History>()

    private fun rememberHistory(botId: String) {
        val current = _state.value
        if (current.selectedBotId != botId) return
        val messages = current.messages.takeLast(250)
        localHistory.remove(botId)
        localHistory[botId] = History(messages, current.hasMore || messages.size < current.messages.size)
        if (localHistory.size > 12) localHistory.remove(localHistory.keys.first())
    }

    private var selectedSeq = 0L
    private var lastSnapshotAt: Long? = null
    private var lastStreamFrameAt: Long? = null
    @Volatile private var nativeChatVisible = false
    private var snapshotWanted = false
    private var snapshotUrgent = false
    private var snapshotImmediate = false
    private var snapshotDemandSeq = 0L
    private var snapshotFailureCount = 0
    private var snapshotRetryAt = 0L
    @Volatile private var syncGeneration = 0L
    private var scheduleToken = 0L
    private var pendingRevision: Long? = null
    private var pendingCursor: Long? = null
    private var reloadInFlight = false
    private var reloadInFlightImmediate = false
    private var reloadInFlightGen = 0L
    private var reloadToken = 0L
    private var reloadScheduledAt = Long.MAX_VALUE
    private var reloadScheduledUrgent = false
    private var pendingNotificationOpen: PendingNotificationOpen? = null
    private var navigationNonce = 0L
    private var pendingSend: Pair<Pair<String, String>, String>? = null

    /** A Core that passed the identity checks for one sign-in method. */
    private class Prepared(val origin: String, val core: CoreClient, val identity: IdentityInfo)

    /** The open code transaction behind [UiState.sms]. */
    private class PendingSms(val prepared: Prepared, val code: SmsCode, val transaction: LoginTransaction)

    private var methodsJob: Job? = null
    private var methodsOrigin: String? = null
    private var pendingSms: PendingSms? = null
    private class PendingChoice(val prepared: Prepared, val account: String, val step: AccountChoice)
    private var pendingChoice: PendingChoice? = null
    private var choiceExpiry: Job? = null
    private var browserJob: Job? = null
    /** Bumped by every browser start and cancel, so a cancelled poll cannot touch the screen. */
    private var browserAttempt = 0
    /** Polls a browser login now instead of at its next interval. */
    private val browserWake = Channel<Unit>(Channel.CONFLATED)

    fun start(background: Boolean = false) {
        if (started) return
        started = true
        if (background) foreground = false
        bootstrapJob = scope.launch { bootstrap() }
    }

    // ---- session ---------------------------------------------------------

    private suspend fun bootstrap() {
        val (saved, persistedEpoch, persistedPending) = withContext(persistDispatcher) {
            synchronized(persistenceLock) {
                Triple(store.load(), store.webStorageEpoch(), store.loadPendingCleanupNamespaces())
            }
        }
        if (saved == null || saved.origin.isEmpty() || saved.token.isEmpty()) {
            val cleaned = ensureWorkspaceCleanupComplete()
            _state.update {
                it.copy(
                    phase = Phase.Login,
                    hasPendingCleanupRetry = !cleaned,
                    error = if (cleaned) null else CLEANUP_RETRY_ERROR,
                )
            }
            return
        }
        val savedNamespaces = workspaceCleanupNamespaces(saved)
        val staleSavedConnection = saved.storageEpoch < persistedEpoch ||
            savedNamespaces.any { it in persistedPending }
        if (staleSavedConnection) {
            // An interrupted prior logout left an obsolete credential alongside a bumped epoch
            // or pending cleanup set: never resume it; invalidate atomically and finish cleanup.
            _state.update { it.copy(connection = saved, phase = Phase.Starting, error = null) }
            expire(
                connection = saved,
                message = "登录已过期，请重新登录",
                endedForCleanup = saved,
                clearAccount = true,
                expectedStartingConnection = saved,
            )
            val cleaned = ensureWorkspaceCleanupComplete()
            if (!cleaned) {
                _state.update {
                    if (it.phase == Phase.Login) {
                        it.copy(hasPendingCleanupRetry = true, error = CLEANUP_RETRY_ERROR)
                    } else it
                }
            }
            return
        }
        _state.update { it.copy(connection = saved, phase = Phase.Starting, error = null) }
        if (clock() >= saved.expiresAt) {
            expire(saved, "登录已过期，请重新登录", expectedStartingConnection = saved)
            return
        }
        val core = clientFactory(saved.origin).also { it.useToken(saved.token) }
        var retry = 1_000L
        var resumed: ResumedSession? = null
        var definiteInvalidation = false
        while (clock() < saved.expiresAt) {
            val current = _state.value
            if (current.phase != Phase.Starting || current.connection != saved) return
            try {
                resumed = core.resume(saved.token)
                break
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                if (failure is CoreException && failure.status in listOf(401, 403)) {
                    definiteInvalidation = true
                    break
                }
                // Transient network or 5xx failure: preserve credentials and local workspace data,
                // keep the starting screen recoverable, and retry with backoff or immediate wake.
                _state.update {
                    if (it.phase == Phase.Starting && it.connection == saved) {
                        it.copy(connected = false, error = failure.message ?: "无法连接 Core，正在重试…")
                    } else it
                }
                val remaining = (saved.expiresAt - clock()).coerceAtLeast(0L)
                if (remaining == 0L) break
                withTimeoutOrNull(minOf(retry, remaining)) { bootstrapWake.receive() }
                retry = (retry * 2).coerceAtMost(15_000)
            }
        }
        if (definiteInvalidation) {
            expire(saved, "登录已过期，请重新登录", expectedStartingConnection = saved)
            return
        }
        if (resumed == null) {
            if (clock() >= saved.expiresAt) {
                expire(saved, "登录已过期，请重新登录", expectedStartingConnection = saved)
            }
            return
        }
        if (!resumed.authenticated || resumed.coreId != saved.publicCoreId) {
            expire(saved, null, expectedStartingConnection = saved)
            return
        }
        while (!ensureWorkspaceCleanupComplete()) {
            val current = _state.value
            if (current.phase != Phase.Starting || current.connection != saved) return
            _state.update {
                if (it.phase == Phase.Starting && it.connection == saved) {
                    it.copy(connected = false, error = "清理本地数据超时，请点击重试")
                } else it
            }
            val remaining = (saved.expiresAt - clock()).coerceAtLeast(0L)
            if (remaining == 0L) {
                expire(saved, "登录已过期，请重新登录", expectedStartingConnection = saved)
                return
            }
            withTimeoutOrNull(minOf(retry, remaining)) { bootstrapWake.receive() }
            retry = (retry * 2).coerceAtMost(15_000)
        }
        val renewed = saved.copy(sessionId = resumed.sessionId, expiresAt = resumed.expiresAt)
        val committed = withContext(persistDispatcher) {
            synchronized(persistenceLock) {
                val current = _state.value
                if (current.phase != Phase.Starting || current.connection != saved) {
                    false
                } else {
                    persistenceGeneration++
                    store.save(renewed)
                    client = core
                    _state.update { it.copy(connection = renewed, phase = Phase.Ready, error = null) }
                    true
                }
            }
        }
        if (!committed) return
        enterReady(core)
    }

    // Validates the Core address before any email auth request.
    private fun registrationClient(originInput: String): CoreClient = when (val parsed = CoreOrigin.parse(originInput)) {
        is CoreOrigin.Result.Invalid -> throw CoreException(0, parsed.reason)
        is CoreOrigin.Result.Valid -> clientFactory(parsed.origin)
    }

    suspend fun continueEmail(originInput: String, email: String): EmailContinueResult =
        registrationClient(originInput).continueEmail(email.trim())

    suspend fun requestRegistrationCode(originInput: String, email: String) =
        registrationClient(originInput).requestRegistrationCode(email.trim())

    /**
     * Registers an email account with auto-login enabled. The network call and
     * [finishLogin] run on [scope] so entering [Phase.Ready] and disposing the
     * login UI never interrupts session persistence or live stream startup.
     */
    suspend fun registerEmail(
        originInput: String,
        email: String,
        code: String,
        password: String,
        passwordConfirm: String,
    ): EmailRegisterResult {
        registrationClient(originInput)
        val trimmed = email.trim()
        val job = scope.async<Result<EmailRegisterResult>> {
            var acquired = false
            while (true) {
                val current = _state.value
                if (current.busy || pendingChoice != null || current.browserLogin != null) {
                    break
                }
                if (_state.compareAndSet(current, current.copy(busy = true, error = null))) {
                    acquired = true
                    break
                }
            }
            if (!acquired) return@async Result.failure(CoreException(0, "当前有正在进行的登录操作，请稍候"))
            try {
                val prepared = try {
                    prepare(originInput, "password", "后端不支持密码登录")
                } catch (failure: IllegalStateException) {
                    throw CoreException(0, failure.message ?: "无法连接 Core，请检查地址与网络")
                }
                val result = prepared.core.registerEmail(
                    email = trimmed,
                    code = code,
                    password = password,
                    passwordConfirm = passwordConfirm,
                    name = deviceName(),
                    clientInstanceId = store.clientInstanceId(),
                )
                when (result) {
                    is EmailRegisterResult.SignedIn -> {
                        if (result.session.coreId != prepared.identity.coreId) {
                            throw CoreException(0, "Core 身份在登录期间发生变化")
                        }
                        try {
                            finishLogin(prepared, trimmed, result.session)
                            Result.success(result)
                        } catch (cancelled: CancellationException) {
                            throw cancelled
                        } catch (failure: Exception) {
                            // Core already created the account (201 registered); never route back
                            // to the registration form where a retry would collide with the new account.
                            val hasPendingCleanup = synchronized(cleanupLock) {
                                failedCleanupSpec != null || pendingCleanupJob?.isActive == true
                            } || failure.message == CLEANUP_TIMEOUT_ERROR || runCatching {
                                withContext(persistDispatcher) {
                                    synchronized(persistenceLock) { store.loadPendingCleanupNamespaces().isNotEmpty() }
                                }
                            }.getOrDefault(false)
                            val reason = failure.message?.trim().orEmpty()
                            val message = if (hasPendingCleanup) {
                                "账号已创建，清理上一账号本地数据后请输入密码登录"
                            } else {
                                "账号已创建，本地登录未完成，请输入密码登录"
                            }
                            _state.update {
                                it.copy(
                                    busy = false,
                                    hasPendingCleanupRetry = hasPendingCleanup || it.hasPendingCleanupRetry,
                                    error = if (hasPendingCleanup) reason.ifEmpty { CLEANUP_TIMEOUT_ERROR } else null,
                                )
                            }
                            Result.success(
                                EmailRegisterResult.LocalLoginFailed(
                                    message = message,
                                    needsCleanupRetry = hasPendingCleanup,
                                ),
                            )
                        }
                    }
                    EmailRegisterResult.AutoLoginFailed -> {
                        _state.update { it.copy(busy = false, error = null) }
                        Result.success(result)
                    }
                    is EmailRegisterResult.LocalLoginFailed -> {
                        _state.update { it.copy(busy = false, error = null) }
                        Result.success(result)
                    }
                }
            } catch (cancelled: CancellationException) {
                _state.update { it.copy(busy = false) }
                throw cancelled
            } catch (failure: Exception) {
                _state.update { it.copy(busy = false) }
                Result.failure(failure)
            }
        }
        return job.await().getOrThrow()
    }

    fun resetAuthForm(clearSms: Boolean) {
        if (_state.value.busy || pendingChoice != null || _state.value.browserLogin != null) return
        if (clearSms) pendingSms = null
        _state.update { it.copy(error = null, sms = if (clearSms) null else it.sms) }
    }

    fun login(originInput: String, account: String, password: String) {
        if (password.isEmpty()) {
            _state.update { it.copy(error = "请输入密码") }
            return
        }
        runLogin {
            val prepared = prepare(originInput, "password", "后端不支持密码登录")
            val transaction = prepared.core.startLogin(account.trim(), deviceName(), store.clientInstanceId())
            val session = prepared.core.respondLogin(transaction, password)
            finishLogin(prepared, account.trim(), session)
        }
    }

    /**
     * Asks the Core typed as [originInput] which sign-in methods it offers. A
     * failure leaves the list empty (the password form) and is retried when
     * the app is next brought to the front.
     */
    fun loadLoginMethods(originInput: String) {
        methodsOrigin = originInput
        methodsJob?.cancel()
        val parsed = CoreOrigin.parse(originInput)
        if (parsed !is CoreOrigin.Result.Valid) {
            _state.update { it.copy(loginMethods = emptyList(), loginMethodsFor = originInput) }
            return
        }
        methodsJob = scope.launch {
            val methods = try {
                clientFactory(parsed.origin).identity().loginMethods
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (_: Exception) {
                return@launch
            }
            if (methodsOrigin == originInput) {
                _state.update { it.copy(loginMethods = methods, loginMethodsFor = originInput) }
            }
        }
    }

    /** Requests a verification code. Only a verified account choice can start registration. */
    fun sendSmsCode(originInput: String, phone: String) {
        val account = phone.trim()
        if (account.isEmpty()) {
            _state.update { it.copy(error = "请输入手机号") }
            return
        }
        runLogin {
            val prepared = prepare(originInput, "sms", "后端不支持手机号登录")
            val transaction = prepared.core.startSmsLogin(account, deviceName(), store.clientInstanceId())
            check(transaction.challenge == "sms_otp") { "后端不支持手机号登录" }
            val wait = transaction.resendAfterSeconds.takeIf { it > 0 } ?: DEFAULT_RESEND_SECONDS
            val code = SmsCode(originInput, account, clock() + wait * 1_000L)
            pendingSms = PendingSms(prepared, code, transaction)
            _state.update { it.copy(busy = false, sms = code) }
        }
    }

    /** A wrong code (401) keeps the transaction open, so the person can type it again. */
    fun verifySmsCode(originInput: String, phone: String, code: String) {
        val pending = pendingSms?.takeIf { it.code.origin == originInput && it.code.account == phone.trim() }
        if (pending == null) {
            _state.update { it.copy(error = "请先获取验证码") }
            return
        }
        runLogin {
            val result = pending.prepared.core.respondSmsLogin(pending.transaction, code.trim())
            acceptVerified(pending.prepared, "phone", pending.code.account, result)
        }
    }

    /**
     * Opens [provider]'s login in the system browser and polls Core until it
     * hands over the session, refuses, or the transaction expires. The page
     * returns no credential; `nexbot://auth/complete` and coming back to the
     * app only make the next poll happen now ([wakeBrowserLogin]).
     */
    fun startBrowserLogin(originInput: String, provider: String) {
        if (browserJob?.isActive == true) return
        val attempt = ++browserAttempt
        browserJob = runLogin(isCurrent = { attempt == browserAttempt }) {
            val prepared = prepare(originInput, "browser:$provider", "后端不支持该登录方式")
            val browser = prepared.core.startBrowserLogin(provider, deviceName(), store.clientInstanceId())
            val scheme = runCatching { URI(browser.authorizeUrl).scheme?.lowercase() }.getOrNull()
            check(scheme == "https" || scheme == "http") { "登录地址无效" }
            browserWake.tryReceive()
            check(openBrowser(browser.authorizeUrl)) { "无法打开浏览器" }
            _state.update { it.copy(busy = false, browserLogin = provider) }
            // No account name comes back from the browser; the web workspace shows the profile from Core.
            val result = pollBrowser(prepared, browser)
            if (attempt == browserAttempt) acceptVerified(prepared, provider, "", result)
        }
    }

    /** Stops waiting; Core drops an unclaimed result when the transaction expires. */
    fun cancelBrowserLogin() {
        browserAttempt++
        browserJob?.cancel()
        browserJob = null
        _state.update { it.copy(busy = false, browserLogin = null) }
    }

    /** Back from the browser (`nexbot://auth/complete` or a manual switch): poll now. */
    fun wakeBrowserLogin() {
        if (browserJob?.isActive == true) browserWake.trySend(Unit)
    }

    /** Back in front on the login screen: poll a browser login now and retry a failed method lookup. */
    private fun resumeLogin() {
        expireChoiceIfNeeded()
        wakeBrowserLogin()
        val wanted = methodsOrigin ?: return
        if (_state.value.loginMethodsFor != wanted && methodsJob?.isActive != true) loadLoginMethods(wanted)
    }

    /** Resolves [originInput] and checks that its Core offers [method]; a refusal throws its message. */
    private suspend fun prepare(originInput: String, method: String, unsupported: String): Prepared {
        val origin = when (val parsed = CoreOrigin.parse(originInput)) {
            is CoreOrigin.Result.Invalid -> throw IllegalStateException(parsed.reason)
            is CoreOrigin.Result.Valid -> parsed.origin
        }
        val core = clientFactory(origin)
        val identity = core.identity()
        check(identity.version == 1 && identity.coreId.isNotEmpty()) { "这台 Core 不支持客户端协议 v1" }
        check(identity.loginRequired) { "这台 Core 没有启用账号登录" }
        check(identity.initialized) { "后端尚未关联账号，请先在服务器运行 init" }
        check(method in identity.loginMethods) { unsupported }
        return Prepared(origin, core, identity)
    }

    /**
     * Polls every `pollIntervalSeconds`, or at once when woken. 202 keeps
     * waiting, a session or choice ends it, a terminal 4xx is final and shown as Core worded it;
     * transient 429 and 5xx responses back off for a bounded number of consecutive attempts,
     * and dropped networks (common while switching apps) keep polling until the deadline.
     */
    private suspend fun pollBrowser(prepared: Prepared, login: BrowserLoginTransaction): LoginResult {
        val interval = login.pollIntervalSeconds.coerceIn(1, 30) * 1_000L
        val window = (login.expiresAt - clock()).takeIf { it in 1L..BROWSER_LOGIN_MAX_MS } ?: BROWSER_LOGIN_MAX_MS
        val deadline = clock() + window
        var left = window
        var nextDelay = interval
        var allowWake = true
        var consecutive429 = 0
        var consecutive5xx = 0
        while (left > 0) {
            val wait = minOf(nextDelay, left)
            if (allowWake) {
                withTimeoutOrNull(wait) { browserWake.receive() }
            } else {
                delay(wait)
                browserWake.tryReceive()
            }
            if (clock() >= deadline) break
            allowWake = true
            nextDelay = interval
            val result = try {
                val polled = prepared.core.pollLogin(login)
                consecutive429 = 0
                consecutive5xx = 0
                polled
            } catch (failure: CoreException) {
                when {
                    failure.status == 429 -> {
                        consecutive429++
                        consecutive5xx = 0
                        if (consecutive429 > BROWSER_POLL_MAX_429) throw failure
                        nextDelay = maxOf(interval, (1_000L + consecutive429 * 1_000L).coerceAtMost(4_000L))
                        allowWake = false
                        null
                    }
                    failure.status in 500..599 -> {
                        consecutive5xx++
                        consecutive429 = 0
                        if (consecutive5xx > BROWSER_POLL_MAX_5XX) throw failure
                        nextDelay = maxOf(interval, (consecutive5xx * 2_000L).coerceAtMost(8_000L))
                        allowWake = false
                        null
                    }
                    else -> throw failure
                }
            } catch (_: IOException) {
                null
            }
            if (result != null) return result
            left = deadline - clock()
        }
        throw CoreException(0, "登录已超时，请重试")
    }

    private suspend fun acceptVerified(prepared: Prepared, provider: String, account: String, result: LoginResult) {
        when (result) {
            is SessionInfo -> finishLogin(prepared, account, result)
            is AccountChoice -> {
                check(result.provider == provider) { "登录方式不匹配，请重新登录" }
                pendingSms = null
                browserJob = null
                if (result.expiresAt <= clock()) {
                    _state.update { it.copy(busy = false, sms = null, browserLogin = null, error = CHOICE_EXPIRED) }
                    return
                }
                val pending = PendingChoice(prepared, account, result)
                pendingChoice = pending
                val display = if (provider == "phone") maskVerifiedPhone(pending.account) else null
                _state.update {
                    it.copy(
                        busy = false,
                        sms = null,
                        browserLogin = null,
                        notice = null,
                        choiceProvider = provider,
                        choiceDisplay = display,
                    )
                }
                choiceExpiry = scope.launch {
                    delay(result.expiresAt - clock())
                    if (pendingChoice === pending) expireChoiceIfNeeded()
                }
            }
        }
    }

    fun linkAccount(email: String, password: String) {
        val account = email.trim()
        if (account.isEmpty() || password.isEmpty()) return
        submitChoice(account, isLinkChoice = true) { it.prepared.core.linkAccount(it.step, account, password) }
    }

    fun registerAccount() {
        submitChoice(null, isLinkChoice = false) { it.prepared.core.registerAccount(it.step) }
    }

    private fun submitChoice(
        account: String?,
        isLinkChoice: Boolean,
        respond: suspend (PendingChoice) -> SessionInfo,
    ) {
        val pending = pendingChoice ?: return
        runLogin(choice = pending, isLinkChoice = isLinkChoice) {
            val session = respond(pending)
            finishLogin(pending.prepared, account ?: pending.account, session)
        }
    }

    fun cancelAccountChoice() {
        if (!_state.value.busy && pendingChoice != null) clearChoice(null)
    }

    // Let Core decide an in-flight submission. Recheck on failure and after a background pause.
    private fun expireChoiceIfNeeded() {
        val pending = pendingChoice ?: return
        if (!_state.value.busy && clock() >= pending.step.expiresAt) clearChoice(CHOICE_EXPIRED)
    }

    private fun dropChoice() {
        choiceExpiry?.cancel()
        choiceExpiry = null
        pendingChoice = null
    }

    private fun clearChoice(error: String?) {
        dropChoice()
        _state.update { it.copy(choiceProvider = null, choiceDisplay = null, busy = false, error = error) }
    }

    /** The one ending of every sign-in method: keep the session and open the workspace. */
    private suspend fun finishLogin(prepared: Prepared, account: String, session: SessionInfo) {
        check(session.token.isNotBlank() && session.sessionId.isNotBlank() && session.expiresAt > clock()) { "登录凭证无效或已过期，请重新登录" }
        check(session.coreId == prepared.identity.coreId) { "Core 身份在登录期间发生变化" }
        prepared.core.useToken(session.token)
        val previous = synchronized(persistenceLock) { _state.value.connection }
        if (previous != null && (previous.token.isNotBlank() || previous.sessionId.isNotBlank())) {
            pendingNotificationOpen = null
            activeTarget = null
            botsAnnounceSeeded = false
            announcedBotSeq.clear()
            _cliNotificationsEnabled.value = false
            _notificationRules.value = NotificationRules.ALL_OFF
            notificationPreferenceExplicit = false
            _liveStreamActive.value = false
            notifier.cancelAllMessageNotifications()
            val prevNamespaces = workspaceCleanupNamespaces(previous)
            val (pendingNamespaces, failedCommit) = withContext(persistDispatcher) {
                synchronized(persistenceLock) {
                    val merged = linkedSetOf<String>().apply {
                        addAll(store.loadPendingCleanupNamespaces())
                        addAll(prevNamespaces)
                    }
                    val nextEpoch = maxOf(store.webStorageEpoch(), previous.storageEpoch) + 1L
                    persistenceGeneration++
                    val gen = persistenceGeneration
                    workspaceStorageGeneration.incrementAndGet()
                    val committed = store.clearConnectionAndRecordCleanup(merged, nextEpoch)
                    merged.toList() to (if (committed) null else PendingStoreCommit(nextEpoch, gen))
                }
            }
            scheduleWorkspaceCleanup(pendingNamespaces, failedStoreCommit = failedCommit)
        }
        if (!ensureWorkspaceCleanupComplete()) {
            throw IllegalStateException(CLEANUP_TIMEOUT_ERROR)
        }
        withContext(persistDispatcher) {
            synchronized(persistenceLock) {
                val epoch = store.webStorageEpoch()
                val saved = StoredConnection(
                    origin = prepared.origin,
                    publicCoreId = prepared.identity.coreId,
                    name = deviceName(),
                    account = account,
                    token = session.token,
                    sessionId = session.sessionId,
                    expiresAt = session.expiresAt,
                    storageEpoch = epoch,
                )
                persistenceGeneration++
                store.save(saved)
                client = prepared.core
                _state.update {
                    it.copy(
                        phase = Phase.Ready,
                        connection = saved,
                        busy = false,
                        error = null,
                        notice = null,
                        hasPendingCleanupRetry = false,
                        sms = null,
                        browserLogin = null,
                        choiceProvider = null,
                        choiceDisplay = null,
                    )
                }
            }
        }
        pendingSms = null
        dropChoice()
        enterReady(prepared.core)
    }

    /** One login step with the screen busy; a refusal is shown as Core worded it. */
    private fun runLogin(
        isCurrent: () -> Boolean = { true },
        choice: PendingChoice? = null,
        isLinkChoice: Boolean = false,
        block: suspend () -> Unit,
    ): Job = scope.launch {
        if (choice != null) expireChoiceIfNeeded()
        if (_state.value.busy || pendingChoice !== choice || _state.value.browserLogin != null || !isCurrent()) return@launch
        _state.update { it.copy(busy = true, error = null) }
        try {
            block()
        } catch (cancelled: CancellationException) {
            if (isCurrent()) _state.update { it.copy(busy = false, browserLogin = null) }
            throw cancelled
        } catch (failure: CoreException) {
            if (!isCurrent()) return@launch
            val text = failure.message.trim()
            val hasServerText = text.isNotEmpty() && text != "请求失败（${failure.status}）"
            if (choice != null && failure.status in setOf(401, 409, 410)) {
                val fallback = when (failure.status) {
                    409 -> "此登录方式已绑定其他账号，请重新登录"
                    410 -> CHOICE_EXPIRED
                    else -> "登录事务无效或已过期，请重新登录"
                }
                clearChoice(if (hasServerText) text else fallback)
            } else if (choice != null && isLinkChoice && failure.status == 400) {
                val shown = if (hasServerText) text else "原邮箱或密码不正确，请重新输入"
                _state.update { it.copy(busy = false, browserLogin = null, error = shown) }
            } else {
                _state.update { it.copy(busy = false, browserLogin = null, error = failure.message) }
            }
        } catch (failure: Exception) {
            if (isCurrent()) {
                _state.update {
                    it.copy(busy = false, browserLogin = null, error = failure.message ?: "无法连接 Core，请检查地址与网络")
                }
            }
        } finally {
            if (choice != null) expireChoiceIfNeeded()
        }
    }

    suspend fun phoneTicket(sessionId: String): kotlinx.serialization.json.JsonObject {
        val current = _state.value
        check(current.phase == Phase.Ready && current.connection?.sessionId == sessionId)
        return requireNotNull(client).phoneTicket()
    }

    private fun isLogoutInFlightForLocked(sessionId: String): Boolean =
        (logoutBarrierCounts[sessionId] ?: 0) > 0 || (logoutBarrierCounts[""] ?: 0) > 0

    private fun enterLogoutBarrierLocked(sessionKey: String) {
        logoutBarrierCounts[sessionKey] = (logoutBarrierCounts[sessionKey] ?: 0) + 1
    }

    private fun exitLogoutBarrierLocked(sessionKey: String) {
        val remaining = (logoutBarrierCounts[sessionKey] ?: 0) - 1
        if (remaining > 0) logoutBarrierCounts[sessionKey] = remaining
        else logoutBarrierCounts.remove(sessionKey)
    }

    fun isLogoutInFlight(sessionId: String? = null): Boolean = synchronized(persistenceLock) {
        if (sessionId == null) logoutBarrierCounts.isNotEmpty() else isLogoutInFlightForLocked(sessionId)
    }

    fun logout() {
        val (targetClient, targetSessionId, targetStorageEpoch) = synchronized(persistenceLock) {
            val activeClient = client
            val active = _state.value.connection
            if (activeClient != null && active != null && active.sessionId.isNotEmpty()) {
                enterLogoutBarrierLocked(active.sessionId)
            }
            Triple(activeClient, active?.sessionId, active?.storageEpoch)
        }
        if (targetClient == null || targetSessionId.isNullOrEmpty()) {
            expireInternal(connection = null, message = null, clearAccount = true)
            return
        }
        val launched = scope.launch {
            logoutWithinBarrier(
                targetClient = targetClient,
                targetSessionId = targetSessionId,
                targetStorageEpoch = targetStorageEpoch,
                barrierAlreadyEntered = true,
            )
        }
        if (launched.isCancelled) {
            synchronized(persistenceLock) { exitLogoutBarrierLocked(targetSessionId) }
        }
    }

    internal suspend fun logoutAndAwait(): Boolean {
        val (targetClient, targetSessionId, targetStorageEpoch) = synchronized(persistenceLock) {
            Triple(client, _state.value.connection?.sessionId, _state.value.connection?.storageEpoch)
        }
        if (targetClient == null || targetSessionId.isNullOrEmpty()) {
            return expireInternal(connection = null, message = null, clearAccount = true) == ExpireOutcome.COMMITTED
        }
        return logoutWithinBarrier(
            targetClient = targetClient,
            targetSessionId = targetSessionId,
            targetStorageEpoch = targetStorageEpoch,
            barrierAlreadyEntered = false,
        )
    }

    private suspend fun logoutWithinBarrier(
        targetClient: CoreClient,
        targetSessionId: String,
        targetStorageEpoch: Long?,
        barrierAlreadyEntered: Boolean,
    ): Boolean = withExplicitLogoutBarrier(
        expectedSessionId = targetSessionId,
        barrierAlreadyEntered = barrierAlreadyEntered,
    ) { entered ->
        val activeClient = synchronized(persistenceLock) {
            if (client === targetClient && _state.value.connection?.sessionId == targetSessionId) targetClient else null
        }
        if (activeClient != null) {
            runCatching { activeClient.logout() }
        }
        if (entered != null) {
            revokeIfSessionRotated(entered.sessionId, entered.token)
        }
        expireInternal(
            connection = null,
            message = null,
            clearAccount = true,
            expectedClient = targetClient,
            expectedSessionId = targetSessionId,
            expectedStorageEpoch = targetStorageEpoch,
            fromRefresh = false,
        ) == ExpireOutcome.COMMITTED
    }

    private suspend fun enterReady(expectedClient: CoreClient) {
        if (client !== expectedClient) return
        botsAnnounceSeeded = false
        announcedBotSeq.clear()
        restoreNotificationPreference(_state.value.connection)
        synchronized(syncLock) { syncGeneration++ }
        _state.update {
            if (client === expectedClient) it.copy(connected = false, error = null) else it
        }
        if (foreground) {
            _liveStreamActive.value = true
            reload(forceSnapshot = true)
            if (client !== expectedClient) return
            startStream()
        } else {
            _liveStreamActive.value = false
        }
        if (client !== expectedClient) return
        startPolling()
        pendingNotificationOpen?.let { pending ->
            if (client === expectedClient) {
                pendingNotificationOpen = null
                val currentDigest = currentAccountDigest()
                if (pending.expectedAccountDigest == null || pending.expectedAccountDigest == currentDigest) {
                    val request = NavigationRequest(pending.target, ++navigationNonce)
                    _state.update {
                        it.copy(
                            pendingNavigation = request,
                            selectedBotId = if (pending.target is NotificationTarget.Bot) pending.target.botId else it.selectedBotId,
                        )
                    }
                }
            }
        }
    }

    private fun captureOwnership(): SessionOwnership? = synchronized(persistenceLock) {
        val activeClient = client ?: return@synchronized null
        val current = _state.value
        val activeConnection = current.connection ?: return@synchronized null
        if (current.phase != Phase.Ready) return@synchronized null
        SessionOwnership(activeClient, activeConnection, persistenceGeneration)
    }

    fun currentWorkspaceStorageGeneration(): Long = workspaceStorageGeneration.get()

    fun isRefreshInFlight(): Boolean = refreshInFlight

    suspend fun awaitRefreshIfInFlight() {
        while (true) {
            val waiter = synchronized(persistenceLock) {
                if (refreshInFlight) refreshDeferred else null
            } ?: return
            waiter.await()
        }
    }

    fun currentSessionSnapshot(): SessionSnapshot? = synchronized(persistenceLock) {
        val current = _state.value
        val active = current.connection ?: return@synchronized null
        if (current.phase != Phase.Ready || client == null) return@synchronized null
        SessionSnapshot(
            origin = active.origin,
            sessionId = active.sessionId,
            token = active.token,
            persistenceGeneration = persistenceGeneration,
            storageEpoch = active.storageEpoch,
            streamEpoch = streamGeneration,
        )
    }

    fun isCurrentSession(sessionId: String, token: String, persistenceGeneration: Long): Boolean =
        synchronized(persistenceLock) {
            val current = _state.value
            val active = current.connection
            current.phase == Phase.Ready &&
                client != null &&
                active != null &&
                active.sessionId == sessionId &&
                active.token == token &&
                this.persistenceGeneration == persistenceGeneration
        }

    fun isSameSession(sessionId: String, storageEpoch: Long): Boolean =
        synchronized(persistenceLock) {
            val current = _state.value
            val active = current.connection
            current.phase == Phase.Ready &&
                client != null &&
                active != null &&
                active.sessionId == sessionId &&
                active.storageEpoch == storageEpoch
        }

    fun registerBridgeStreamHooks(
        onBeforeRefresh: () -> Unit,
        onAfterRefresh: () -> Unit,
    ): () -> Unit {
        val hook = BridgeStreamHook(onBeforeRefresh, onAfterRefresh)
        synchronized(workspaceLock) { bridgeStreamHooks.add(hook) }
        return {
            synchronized(workspaceLock) { bridgeStreamHooks.remove(hook) }
        }
    }

    private fun notifyBridgeBeforeRefresh() {
        val hooks = synchronized(workspaceLock) { bridgeStreamHooks.toList() }
        hooks.forEach { runCatching { it.onBeforeRefresh() } }
    }

    private fun notifyBridgeAfterRefresh() {
        val hooks = synchronized(workspaceLock) { bridgeStreamHooks.toList() }
        hooks.forEach { runCatching { it.onAfterRefresh() } }
    }

    internal fun openBridgeEvents(
        cursor: String?,
        query: String,
        expectedSessionId: String,
        expectedStorageEpoch: Long,
    ): Pair<SessionSnapshot, Flow<LiveFrame>>? {
        val pair = synchronized(persistenceLock) {
            if (refreshInFlight) return@synchronized null
            val activeClient = client ?: return@synchronized null
            val current = _state.value
            val active = current.connection ?: return@synchronized null
            if (current.phase != Phase.Ready ||
                active.sessionId != expectedSessionId ||
                active.storageEpoch != expectedStorageEpoch
            ) {
                return@synchronized null
            }
            val snap = SessionSnapshot(
                origin = active.origin,
                sessionId = active.sessionId,
                token = active.token,
                persistenceGeneration = persistenceGeneration,
                storageEpoch = active.storageEpoch,
                streamEpoch = streamGeneration,
            )
            snap to activeClient
        } ?: return null
        return pair.first to pair.second.events(cursor, query)
    }

    internal suspend fun resolveBridgeStreamInterruption(
        snap: SessionSnapshot,
        revoked: Boolean,
    ): BridgeInterruptionAction {
        awaitRefreshIfInFlight()
        if (!isCurrentSession(snap.sessionId, snap.token, snap.persistenceGeneration)) {
            return if (isSameSession(snap.sessionId, snap.storageEpoch)) {
                BridgeInterruptionAction.RECONNECT_IMMEDIATELY
            } else {
                BridgeInterruptionAction.STOP
            }
        }
        return if (revoked) BridgeInterruptionAction.FORWARD_REVOKED else BridgeInterruptionAction.ERROR_BACKOFF
    }

    private fun isSafeReadOnlyMethod(method: String): Boolean =
        method.equals("GET", ignoreCase = true) ||
            method.equals("HEAD", ignoreCase = true) ||
            method.equals("OPTIONS", ignoreCase = true)

    internal suspend fun <T> executeBridgeRequestWithRefreshRetry(
        method: String,
        shouldRetry: (T) -> Boolean,
        execute: suspend () -> T,
    ): Pair<SessionSnapshot?, T> {
        awaitRefreshIfInFlight()
        val before = currentSessionSnapshot()
        val first = execute()
        if (before != null && isSafeReadOnlyMethod(method) && shouldRetry(first)) {
            awaitRefreshIfInFlight()
            val after = currentSessionSnapshot()
            if (after != null &&
                after.sessionId == before.sessionId &&
                after.storageEpoch == before.storageEpoch &&
                (after.token != before.token || after.persistenceGeneration != before.persistenceGeneration)
            ) {
                return after to execute()
            }
        }
        return before to first
    }

    private suspend fun revokeIfSessionRotated(sessionId: String, usedToken: String) {
        val rotatedClient = synchronized(persistenceLock) {
            val activeClient = client ?: return@synchronized null
            val active = _state.value.connection ?: return@synchronized null
            val currentToken = activeClient.token ?: active.token
            if (active.sessionId == sessionId && currentToken.isNotBlank() && currentToken != usedToken) {
                activeClient
            } else {
                null
            }
        } ?: return
        runCatching { rotatedClient.logout() }
    }

    /**
     * Serializes explicit logout/delete requests against token refresh: prevents any new refresh
     * from starting while logout is active, awaits any already-in-flight refresh first, and issues
     * a compensatory logout if the same session's token rotated around the call.
     */
    internal suspend fun <T> withExplicitLogoutBarrier(
        expectedSessionId: String? = null,
        barrierAlreadyEntered: Boolean = false,
        block: suspend (SessionSnapshot?) -> T,
    ): T {
        val sessionKey = expectedSessionId ?: synchronized(persistenceLock) {
            _state.value.connection?.sessionId.orEmpty()
        }
        if (!barrierAlreadyEntered) {
            synchronized(persistenceLock) { enterLogoutBarrierLocked(sessionKey) }
        }
        try {
            awaitRefreshIfInFlight()
            val (entered, usedToken) = synchronized(persistenceLock) {
                val current = _state.value
                val active = current.connection
                val activeClient = client
                if (current.phase == Phase.Ready &&
                    activeClient != null &&
                    active != null &&
                    (expectedSessionId == null || active.sessionId == expectedSessionId)
                ) {
                    val snap = SessionSnapshot(
                        origin = active.origin,
                        sessionId = active.sessionId,
                        token = active.token,
                        persistenceGeneration = persistenceGeneration,
                        storageEpoch = active.storageEpoch,
                        streamEpoch = streamGeneration,
                    )
                    snap to (activeClient.token ?: active.token)
                } else {
                    null to ""
                }
            }
            val result = block(entered)
            awaitRefreshIfInFlight()
            if (entered != null) {
                revokeIfSessionRotated(entered.sessionId, usedToken)
            }
            return result
        } finally {
            var shouldRestartStream = false
            var shouldNotifyBridge = false
            synchronized(persistenceLock) {
                exitLogoutBarrierLocked(sessionKey)
                val barrierCleared = !isLogoutInFlightForLocked(sessionKey)
                if (barrierCleared) {
                    val active = _state.value.connection
                    val sameActiveSession = _state.value.phase == Phase.Ready &&
                        client != null &&
                        active != null &&
                        (sessionKey.isEmpty() || active.sessionId == sessionKey)
                    val activeSessionId = active?.sessionId.orEmpty()
                    val wasDeferred = streamResumeDeferredByLogout.remove(activeSessionId) ||
                        (sessionKey.isNotEmpty() && streamResumeDeferredByLogout.remove(sessionKey))
                    if (sameActiveSession && (wasDeferred || streamJob?.isActive != true)) {
                        shouldRestartStream = foreground && streamJob?.isActive != true
                        shouldNotifyBridge = wasDeferred || shouldRestartStream
                    }
                }
            }
            if (shouldNotifyBridge) notifyBridgeAfterRefresh()
            if (shouldRestartStream) startStream()
        }
    }

    internal fun registerActiveWorkspace(teardown: suspend () -> Boolean): () -> Unit {
        synchronized(workspaceLock) { activeWorkspaceTeardown = teardown }
        return {
            synchronized(workspaceLock) {
                if (activeWorkspaceTeardown === teardown) activeWorkspaceTeardown = null
            }
        }
    }

    private fun clearedConnection(previous: StoredConnection?): StoredConnection? =
        previous?.origin?.takeIf { it.isNotBlank() }?.let { StoredConnection(origin = it) }

    private suspend fun markPendingCleanupCompleted(cleanedNamespaces: Collection<String>): Boolean {
        if (cleanedNamespaces.isEmpty()) return true
        val cleanedSet = cleanedNamespaces.toSet()
        return withContext(persistDispatcher) {
            synchronized(persistenceLock) {
                val current = store.loadPendingCleanupNamespaces()
                val remaining = current - cleanedSet
                if (remaining.size != current.size) {
                    store.savePendingCleanupNamespaces(remaining)
                } else {
                    true
                }
            }
        }
    }

    private suspend fun retryFailedStoreCommitIfNeeded(
        namespaces: Collection<String>,
        pendingCommit: PendingStoreCommit?,
    ): Boolean {
        if (pendingCommit == null) return true
        return withContext(persistDispatcher) {
            synchronized(persistenceLock) {
                if (persistenceGeneration != pendingCommit.expectedGeneration) {
                    false
                } else {
                    val merged = linkedSetOf<String>().apply {
                        addAll(store.loadPendingCleanupNamespaces())
                        addAll(namespaces)
                    }
                    val targetEpoch = maxOf(store.webStorageEpoch(), pendingCommit.epoch)
                    store.clearConnectionAndRecordCleanup(merged, targetEpoch)
                }
            }
        }
    }

    private fun scheduleWorkspaceCleanup(
        namespaces: List<String>,
        failedStoreCommit: PendingStoreCommit? = null,
    ) {
        val teardown = synchronized(workspaceLock) { activeWorkspaceTeardown.also { activeWorkspaceTeardown = null } }
        if (namespaces.isEmpty() && teardown == null && failedStoreCommit == null) return
        val job = synchronized(cleanupLock) {
            val previous = pendingCleanupJob
            val priorFailed = failedCleanupSpec
            val mergedNamespaces = linkedSetOf<String>().apply {
                if (priorFailed != null) addAll(priorFailed.namespaces)
                addAll(namespaces)
            }.toList()
            val mergedOrigins = mergedNamespaces.map(::workspaceWebOrigin)
            val mergedTeardown = teardown ?: priorFailed?.teardown
            val mergedFailedCommit = failedStoreCommit ?: priorFailed?.pendingStoreCommit
            scope.launch(start = CoroutineStart.LAZY) {
                previous?.join()
                val storeCommitOk = retryFailedStoreCommitIfNeeded(mergedNamespaces, mergedFailedCommit)
                val teardownOk = mergedTeardown?.let { runCatching { it() }.getOrDefault(false) } ?: true
                val dataOk = if (mergedNamespaces.isEmpty()) {
                    true
                } else {
                    runCatching { onClearWorkspaceData(mergedNamespaces, mergedOrigins) }.getOrDefault(false)
                }
                val pendingClearedOk = if (storeCommitOk && teardownOk && dataOk) {
                    markPendingCleanupCompleted(mergedNamespaces)
                } else {
                    false
                }
                val completed = storeCommitOk && teardownOk && dataOk && pendingClearedOk
                val cleanedSet = mergedNamespaces.toSet()
                val stillPending = synchronized(cleanupLock) {
                    failedCleanupSpec = if (completed) {
                        val existing = failedCleanupSpec
                        if (existing == null) {
                            null
                        } else {
                            val remainingNs = existing.namespaces.filterNot { it in cleanedSet }
                            val remainingTeardown = if (existing.teardown === mergedTeardown) null else existing.teardown
                            val remainingCommit = if (existing.pendingStoreCommit == mergedFailedCommit) null else existing.pendingStoreCommit
                            if (remainingNs.isEmpty() && remainingTeardown == null && remainingCommit == null) null
                            else PendingCleanupSpec(remainingNs, remainingNs.map(::workspaceWebOrigin), remainingTeardown, remainingCommit)
                        }
                    } else {
                        val existing = failedCleanupSpec
                        val nextNs = linkedSetOf<String>().apply {
                            if (existing != null) addAll(existing.namespaces)
                            addAll(mergedNamespaces)
                        }.toList()
                        val nextTeardown = if (teardownOk) {
                            if (existing?.teardown === mergedTeardown) null else existing?.teardown
                        } else {
                            mergedTeardown ?: existing?.teardown
                        }
                        val nextCommit = if (storeCommitOk) {
                            if (existing?.pendingStoreCommit == mergedFailedCommit) null else existing?.pendingStoreCommit
                        } else {
                            existing?.pendingStoreCommit ?: mergedFailedCommit
                        }
                        PendingCleanupSpec(nextNs, nextNs.map(::workspaceWebOrigin), nextTeardown, nextCommit)
                    }
                    failedCleanupSpec != null
                }
                updateCleanupRetryState(stillPending, storeCommitFailed = !storeCommitOk)
            }.also { pendingCleanupJob = it }
        }
        job.start()
    }

    private suspend fun awaitWorkspaceCleanup() {
        while (true) {
            val job = synchronized(cleanupLock) { pendingCleanupJob } ?: return
            job.join()
            if (synchronized(cleanupLock) { pendingCleanupJob === job }) return
        }
    }

    private suspend fun ensureWorkspaceCleanupComplete(): Boolean {
        awaitWorkspaceCleanup()
        val persisted = withContext(persistDispatcher) {
            synchronized(persistenceLock) { store.loadPendingCleanupNamespaces() }
        }
        val retrySpec = synchronized(cleanupLock) {
            val failed = failedCleanupSpec
            val mergedNamespaces = linkedSetOf<String>().apply {
                addAll(persisted)
                if (failed != null) addAll(failed.namespaces)
            }.toList()
            val pendingTeardown = failed?.teardown
            val pendingCommit = failed?.pendingStoreCommit
            if (mergedNamespaces.isEmpty() && pendingTeardown == null && pendingCommit == null) {
                null
            } else {
                PendingCleanupSpec(mergedNamespaces, mergedNamespaces.map(::workspaceWebOrigin), pendingTeardown, pendingCommit)
            }
        } ?: return true
        val retryJob = synchronized(cleanupLock) {
            val previous = pendingCleanupJob
            scope.launch(start = CoroutineStart.LAZY) {
                previous?.join()
                val storeCommitOk = retryFailedStoreCommitIfNeeded(retrySpec.namespaces, retrySpec.pendingStoreCommit)
                val teardownOk = retrySpec.teardown?.let { runCatching { it() }.getOrDefault(false) } ?: true
                val dataOk = if (retrySpec.namespaces.isEmpty()) {
                    true
                } else {
                    runCatching { onClearWorkspaceData(retrySpec.namespaces, retrySpec.webOrigins) }.getOrDefault(false)
                }
                val pendingClearedOk = if (storeCommitOk && teardownOk && dataOk) {
                    markPendingCleanupCompleted(retrySpec.namespaces)
                } else {
                    false
                }
                val completed = storeCommitOk && teardownOk && dataOk && pendingClearedOk
                val cleanedSet = retrySpec.namespaces.toSet()
                val stillPending = synchronized(cleanupLock) {
                    failedCleanupSpec = if (completed) {
                        val existing = failedCleanupSpec
                        if (existing == null) {
                            null
                        } else {
                            val remainingNs = existing.namespaces.filterNot { it in cleanedSet }
                            val remainingTeardown = if (existing.teardown === retrySpec.teardown) null else existing.teardown
                            val remainingCommit = if (existing.pendingStoreCommit == retrySpec.pendingStoreCommit) null else existing.pendingStoreCommit
                            if (remainingNs.isEmpty() && remainingTeardown == null && remainingCommit == null) null
                            else PendingCleanupSpec(remainingNs, remainingNs.map(::workspaceWebOrigin), remainingTeardown, remainingCommit)
                        }
                    } else {
                        val existing = failedCleanupSpec
                        val nextNs = linkedSetOf<String>().apply {
                            if (existing != null) addAll(existing.namespaces)
                            addAll(retrySpec.namespaces)
                        }.toList()
                        val nextTeardown = if (teardownOk) {
                            if (existing?.teardown === retrySpec.teardown) null else existing?.teardown
                        } else {
                            retrySpec.teardown ?: existing?.teardown
                        }
                        val nextCommit = if (storeCommitOk) {
                            if (existing?.pendingStoreCommit == retrySpec.pendingStoreCommit) null else existing?.pendingStoreCommit
                        } else {
                            existing?.pendingStoreCommit ?: retrySpec.pendingStoreCommit
                        }
                        PendingCleanupSpec(nextNs, nextNs.map(::workspaceWebOrigin), nextTeardown, nextCommit)
                    }
                    failedCleanupSpec != null
                }
                updateCleanupRetryState(stillPending, storeCommitFailed = !storeCommitOk)
            }.also { pendingCleanupJob = it }
        }
        retryJob.start()
        awaitWorkspaceCleanup()
        val remainingPersisted = withContext(persistDispatcher) {
            synchronized(persistenceLock) { store.loadPendingCleanupNamespaces() }
        }
        val allCleared = remainingPersisted.isEmpty() && synchronized(cleanupLock) { failedCleanupSpec == null }
        val commitFailed = synchronized(cleanupLock) { failedCleanupSpec?.pendingStoreCommit != null }
        updateCleanupRetryState(!allCleared, storeCommitFailed = commitFailed)
        return allCleared
    }

    private fun updateCleanupRetryState(stillPending: Boolean, storeCommitFailed: Boolean) {
        _state.update {
            if (it.phase == Phase.Login) {
                val nextError = when {
                    stillPending && !it.busy && it.error.isNullOrBlank() ->
                        if (storeCommitFailed) PERSIST_CLEAR_ERROR else CLEANUP_RETRY_ERROR
                    !stillPending && it.error in setOf(PERSIST_CLEAR_ERROR, CLEANUP_RETRY_ERROR, CLEANUP_TIMEOUT_ERROR) -> null
                    else -> it.error
                }
                it.copy(hasPendingCleanupRetry = stillPending, error = nextError)
            } else {
                it.copy(hasPendingCleanupRetry = stillPending)
            }
        }
    }

    private fun saveConnectionIfCurrent(
        updated: StoredConnection,
        expectedGeneration: Long,
        expectedOrigin: String = updated.origin,
        expectedSessionId: String = updated.sessionId,
        expectedToken: String = updated.token,
    ): Boolean = synchronized(persistenceLock) {
        val current = _state.value
        val active = current.connection
        if (persistenceGeneration != expectedGeneration ||
            current.phase != Phase.Ready ||
            active == null ||
            active.origin != expectedOrigin ||
            active.sessionId != expectedSessionId ||
            active.token != expectedToken
        ) {
            return@synchronized false
        }
        store.save(updated)
        true
    }

    /**
     * Losing the session must not lose the app: state changes first, then the
     * live jobs stop. `stopLive()` cancels the stream this function may be
     * running in, so anything that must happen (clear the token, show login)
     * happens before that cancellation can reach a suspension point.
     */
    private fun expire(
        connection: StoredConnection?,
        message: String?,
        endedForCleanup: StoredConnection? = null,
        clearAccount: Boolean = false,
        expectedClient: CoreClient? = null,
        expectedSessionId: String? = null,
        expectedToken: String? = null,
        expectedGeneration: Long? = null,
        expectedStorageEpoch: Long? = null,
        expectedStreamGeneration: Long? = null,
        expectedStartingConnection: StoredConnection? = null,
        fromRefresh: Boolean = false,
    ): Boolean = expireInternal(
        connection = connection,
        message = message,
        endedForCleanup = endedForCleanup,
        clearAccount = clearAccount,
        expectedClient = expectedClient,
        expectedSessionId = expectedSessionId,
        expectedToken = expectedToken,
        expectedGeneration = expectedGeneration,
        expectedStorageEpoch = expectedStorageEpoch,
        expectedStreamGeneration = expectedStreamGeneration,
        expectedStartingConnection = expectedStartingConnection,
        fromRefresh = fromRefresh,
    ) == ExpireOutcome.COMMITTED

    private fun expireInternal(
        connection: StoredConnection?,
        message: String?,
        endedForCleanup: StoredConnection? = null,
        clearAccount: Boolean = false,
        expectedClient: CoreClient? = null,
        expectedSessionId: String? = null,
        expectedToken: String? = null,
        expectedGeneration: Long? = null,
        expectedStorageEpoch: Long? = null,
        expectedStreamGeneration: Long? = null,
        expectedStartingConnection: StoredConnection? = null,
        fromRefresh: Boolean = false,
    ): ExpireOutcome {
        var ignored = false
        var deferredToComplete: CompletableDeferred<Unit>? = null
        var nextStreamEpoch = 0L
        var failedStoreCommit: PendingStoreCommit? = null
        val cleanupNamespaces = synchronized(persistenceLock) {
            val current = _state.value
            val active = current.connection
            val hasTokenBoundExpectation = expectedClient != null ||
                expectedToken != null ||
                expectedGeneration != null ||
                expectedStreamGeneration != null
            val mismatch = (expectedClient != null && client !== expectedClient) ||
                (expectedSessionId != null && active?.sessionId != expectedSessionId) ||
                (expectedToken != null && active?.token != expectedToken) ||
                (expectedGeneration != null && persistenceGeneration != expectedGeneration) ||
                (expectedStorageEpoch != null && active?.storageEpoch != expectedStorageEpoch) ||
                (expectedStreamGeneration != null && (refreshInFlight || streamGeneration != expectedStreamGeneration)) ||
                (!fromRefresh && hasTokenBoundExpectation && refreshInFlight) ||
                (expectedStartingConnection != null && (current.phase != Phase.Starting || active != expectedStartingConnection))
            if (mismatch) {
                ignored = true
                return@synchronized emptyList<String>()
            }
            val target = endedForCleanup ?: active ?: connection
            val targetNamespaces = target?.let(::workspaceCleanupNamespaces).orEmpty()
            val mergedPending = linkedSetOf<String>().apply {
                addAll(store.loadPendingCleanupNamespaces())
                addAll(targetNamespaces)
            }
            val nextEpoch = maxOf(store.webStorageEpoch(), target?.storageEpoch ?: 0L) + 1L
            persistenceGeneration++
            val currentGen = persistenceGeneration
            nextStreamEpoch = ++streamGeneration
            refreshInFlight = false
            deferredToComplete = refreshDeferred.also { refreshDeferred = null }
            streamResumeDeferredByLogout.clear()
            workspaceStorageGeneration.incrementAndGet()
            // Atomically record pending cleanup namespaces, bump webStorageEpoch, and remove stored
            // credentials in a single SharedPreferences.Editor.commit() before publishing Phase.Login.
            val committed = store.clearConnectionAndRecordCleanup(mergedPending, nextEpoch)
            if (!committed) {
                failedStoreCommit = PendingStoreCommit(nextEpoch, currentGen)
            }
            client = null
            val sanitized = if (clearAccount) clearedConnection(target) else (connection ?: active)?.copy(token = "", sessionId = "")
            val persistError = if (committed) null else PERSIST_CLEAR_ERROR
            _state.value = UiState(
                phase = Phase.Login,
                connection = sanitized,
                notice = message,
                error = persistError,
                hasPendingCleanupRetry = !committed,
            )
            mergedPending.toList()
        }
        if (ignored) {
            onStaleExpireIgnored()
            return ExpireOutcome.IGNORED
        }
        _sessionStreamEpoch.update { maxOf(it, nextStreamEpoch) }
        deferredToComplete?.complete(Unit)
        synchronized(syncLock) {
            loadedSync = null
            localHistory.clear()
            cursor = null
            selectedSeq = 0
            syncGeneration++
        }
        pendingNotificationOpen = null
        activeTarget = null
        botsAnnounceSeeded = false
        announcedBotSeq.clear()
        _cliNotificationsEnabled.value = false
        _notificationRules.value = NotificationRules.ALL_OFF
        notificationPreferenceExplicit = false
        _liveStreamActive.value = false
        notifier.cancelAllMessageNotifications()
        scheduleWorkspaceCleanup(cleanupNamespaces, failedStoreCommit = failedStoreCommit)
        onSessionEnd()
        stopLive()
        return if (failedStoreCommit == null) ExpireOutcome.COMMITTED else ExpireOutcome.PERSIST_FAILED
    }

    private suspend fun handleUnauthorized(
        owner: SessionOwnership,
        expectedStreamGeneration: Long? = null,
    ): UnauthorizedOutcome {
        val sawRefreshInFlight = synchronized(persistenceLock) { refreshInFlight }
        if (sawRefreshInFlight) {
            awaitRefreshIfInFlight()
            val unchangedAfterRefresh = synchronized(persistenceLock) {
                val current = _state.value
                val active = current.connection
                current.phase == Phase.Ready &&
                    client === owner.client &&
                    persistenceGeneration == owner.generation &&
                    active != null &&
                    active.sessionId == owner.connection.sessionId &&
                    active.token == owner.connection.token
            }
            onStaleExpireIgnored()
            return if (unchangedAfterRefresh) {
                UnauthorizedOutcome.DEFERRED_TRANSIENT
            } else {
                UnauthorizedOutcome.IGNORED_ROTATED
            }
        }
        val outcome = expireInternal(
            connection = owner.connection,
            message = "登录已过期，请重新登录",
            expectedClient = owner.client,
            expectedSessionId = owner.connection.sessionId,
            expectedToken = owner.connection.token,
            expectedGeneration = owner.generation,
            expectedStreamGeneration = expectedStreamGeneration,
            fromRefresh = false,
        )
        if (outcome != ExpireOutcome.IGNORED) return UnauthorizedOutcome.EXPIRED
        val refreshNowInFlight = synchronized(persistenceLock) { refreshInFlight }
        if (refreshNowInFlight) {
            awaitRefreshIfInFlight()
            val unchangedAfterRefresh = synchronized(persistenceLock) {
                val current = _state.value
                val active = current.connection
                current.phase == Phase.Ready &&
                    client === owner.client &&
                    persistenceGeneration == owner.generation &&
                    active != null &&
                    active.sessionId == owner.connection.sessionId &&
                    active.token == owner.connection.token
            }
            return if (unchangedAfterRefresh) {
                UnauthorizedOutcome.DEFERRED_TRANSIENT
            } else {
                UnauthorizedOutcome.IGNORED_ROTATED
            }
        }
        return UnauthorizedOutcome.IGNORED_ROTATED
    }

    // ---- screen actions --------------------------------------------------

    /** The bearer, only while the connection this workspace was opened for is still the signed-in one. */
    private fun workspaceToken(saved: StoredConnection): String? {
        val current = _state.value
        return if (current.phase == Phase.Ready && current.connection?.origin == saved.origin &&
            current.connection.account == saved.account &&
            current.connection.sessionId == saved.sessionId &&
            current.connection.storageEpoch == saved.storageEpoch) client?.token else null
    }

    val imagePrivacyEpoch get() = loadedSync?.privacyEpoch

    fun workspaceTransport(): com.nexorai.nexbot.core.WorkspaceTransport {
        val saved = requireNotNull(_state.value.connection)
        val expectedStorageGen = workspaceStorageGeneration.get()
        return com.nexorai.nexbot.core.WorkspaceTransport(
            origin = saved.origin,
            token = { workspaceToken(saved) },
            storageGeneration = { workspaceStorageGeneration.get() },
            expectedStorageGeneration = expectedStorageGen,
        )
    }

    /** Agent mode stream relay with the same bearer rule as [workspaceTransport]. */
    fun workspaceCliStream(sink: com.nexorai.nexbot.core.CliStreamRelay.Sink): com.nexorai.nexbot.core.CliStreamRelay {
        val saved = requireNotNull(_state.value.connection)
        return com.nexorai.nexbot.core.CliStreamRelay(saved.origin, { workspaceToken(saved) }, sink)
    }

    fun workspaceEvents(cursor: String?, query: String) = requireNotNull(client).events(cursor, query)

    fun forgetWorkspace(
        expectedSessionId: String? = null,
        expectedStorageEpoch: Long? = null,
        expectedGeneration: Long? = null,
    ): Boolean {
        if (expectedGeneration != null) {
            val deferUntilRefreshDone = synchronized(persistenceLock) {
                val active = _state.value.connection
                refreshInFlight &&
                    (expectedSessionId == null || active?.sessionId == expectedSessionId) &&
                    (expectedStorageEpoch == null || active?.storageEpoch == expectedStorageEpoch) &&
                    persistenceGeneration == expectedGeneration
            }
            if (deferUntilRefreshDone) {
                scope.launch {
                    awaitRefreshIfInFlight()
                    expire(
                        connection = null,
                        message = null,
                        clearAccount = true,
                        expectedSessionId = expectedSessionId,
                        expectedStorageEpoch = expectedStorageEpoch,
                        expectedGeneration = expectedGeneration,
                        fromRefresh = false,
                    )
                }
                return false
            }
        }
        return expire(
            connection = null,
            message = null,
            clearAccount = true,
            expectedSessionId = expectedSessionId,
            expectedStorageEpoch = expectedStorageEpoch,
            expectedGeneration = expectedGeneration,
            fromRefresh = false,
        )
    }

    fun selectBot(botId: String) {
        nativeChatVisible = true
        scope.launch {
            val cached = localHistory[botId]
            selectedSeq = cached?.messages?.lastOrNull()?.seq ?: 0L
            _state.update {
                it.copy(selectedBotId = botId, messages = cached?.messages.orEmpty(), streaming = emptyList(), hasMore = cached?.hasMore == true, error = null)
            }
            if (cached != null) {
                reload(forceSnapshot = true)
                return@launch
            }
            val core = client ?: return@launch
            try {
                val feed = core.messages(botId, at = loadedSync?.at ?: clock())
                if (client !== core || _state.value.selectedBotId != botId) return@launch
                if (selectedSeq == 0L && matchesHistory(feed)) applyFeed(feed, replace = true)
            } catch (failure: Exception) {
                if (client !== core || _state.value.selectedBotId != botId) return@launch
                markLost(failure.message)
            }
            requestReload(forceSnapshot = true)
        }
    }

    /** A notification tap that arrives before or after the session is ready. */
    fun openBotWhenReady(botId: String) {
        openNotificationTarget(NotificationTarget.Bot(botId), expectedAccountDigest = null)
    }

    /** Routes a Bot or Agent main-session notification tap, enforcing account isolation when a digest is present. */
    fun openNotificationTarget(target: NotificationTarget, expectedAccountDigest: String? = null) {
        val current = _state.value
        when (current.phase) {
            Phase.Ready -> {
                if (expectedAccountDigest != null && expectedAccountDigest != currentAccountDigest()) return
                val request = NavigationRequest(target, ++navigationNonce)
                _state.update {
                    it.copy(
                        pendingNavigation = request,
                        selectedBotId = if (target is NotificationTarget.Bot) target.botId else it.selectedBotId,
                    )
                }
            }
            Phase.Starting -> {
                pendingNotificationOpen = PendingNotificationOpen(target, expectedAccountDigest)
            }
            Phase.Login -> {
                pendingNotificationOpen = null
            }
        }
    }

    fun consumeNavigation(nonce: Long) {
        _state.update { if (it.pendingNavigation?.nonce == nonce) it.copy(pendingNavigation = null) else it }
    }

    fun setActiveNotificationTarget(target: NotificationTarget?) {
        activeTarget = target
        if (!foreground || target == null) return
        when (target) {
            is NotificationTarget.Bot -> notifier.cancelBot(target.botId)
            is NotificationTarget.CliSession -> notifier.cancelCliSession(target.sessionKey)
        }
    }

    fun setCliNotificationsEnabled(enabled: Boolean) {
        val current = _notificationRules.value
        val next = if (!enabled) {
            current.copy(attention = false, completion = NotificationRules.Completion.Off, replies = false)
        } else if (!current.anyEnabled) {
            current.copy(attention = true, completion = NotificationRules.Completion.Always, replies = true)
        } else {
            current
        }
        setNotificationRules(next)
    }

    fun setNotificationRules(rules: NotificationRules) {
        val clamped = rules.clamped
        _notificationRules.value = clamped
        _cliNotificationsEnabled.value = clamped.anyEnabled
        notificationPreferenceExplicit = true
        synchronized(persistenceLock) {
            notificationPreferenceScope(_state.value.connection)?.let { scopeKey ->
                store.saveNotificationRules(scopeKey, clamped.toJson().toString())
                store.saveNotificationPreference(scopeKey, clamped.anyEnabled)
            }
        }
    }

    fun isNotificationPreferenceExplicit(): Boolean = notificationPreferenceExplicit

    private fun notificationPreferenceScope(conn: StoredConnection?): String? {
        if (conn == null || conn.origin.isBlank() || conn.workspaceCoreId.isBlank()) return null
        val digest = MessageDigest.getInstance("SHA-256")
            .digest("${conn.origin}\n${conn.publicCoreId}\n${conn.workspaceCoreId}".toByteArray())
        return digest.take(16).joinToString("") { "%02x".format(it) }
    }

    private fun restoreNotificationPreference(conn: StoredConnection?) {
        synchronized(persistenceLock) {
            val scopeKey = notificationPreferenceScope(conn)
            if (scopeKey == null) {
                if (!notificationPreferenceExplicit) {
                    _notificationRules.value = NotificationRules()
                    _cliNotificationsEnabled.value = true
                }
                return
            }
            if (notificationPreferenceExplicit) {
                val current = _notificationRules.value.clamped
                store.saveNotificationRules(scopeKey, current.toJson().toString())
                store.saveNotificationPreference(scopeKey, current.anyEnabled)
                return
            }
            val savedRules = NotificationRules.fromJsonString(store.loadNotificationRules(scopeKey))
            if (savedRules != null) {
                _notificationRules.value = savedRules.clamped
                _cliNotificationsEnabled.value = savedRules.anyEnabled
                notificationPreferenceExplicit = true
                return
            }
            val savedLegacy = store.loadNotificationPreference(scopeKey)
            val migrated = if (savedLegacy == false) NotificationRules.ALL_OFF else NotificationRules()
            _notificationRules.value = migrated
            _cliNotificationsEnabled.value = migrated.anyEnabled
            notificationPreferenceExplicit = savedLegacy != null
        }
    }

    /** Executes a one-shot CLI permission answer from a notification action (`always` is never sent). */
    suspend fun answerCliRequestFromNotification(requestId: String, allow: Boolean, expectedAccountDigest: String) {
        val core = verifiedClientForNotification(expectedAccountDigest)
        core.cliAnswer(requestId = requestId, allow = allow)
    }

    /** Executes a one-shot Bot approval decision from a notification action (`remember` is always false). */
    suspend fun decideBotApprovalFromNotification(
        approvalId: String,
        argumentHash: String?,
        allow: Boolean,
        expectedAccountDigest: String,
    ) {
        val core = verifiedClientForNotification(expectedAccountDigest)
        val liveApproval = _state.value.approvals.firstOrNull { it.id == approvalId }
            ?: core.state(summary = true).approvals.firstOrNull { it.id == approvalId }
            ?: throw CoreException(404, "该请求已处理或已过期", code = "not_found")
        if (liveApproval.quick != true) {
            throw CoreException(400, "该请求不支持快捷操作", code = "quick_not_allowed")
        }
        val hash = argumentHash?.takeIf { it.isNotBlank() }
            ?: liveApproval.argumentHash.takeIf { it.isNotBlank() }
            ?: throw CoreException(404, "该请求已处理或已过期", code = "not_found")
        core.decide(approvalId = approvalId, argumentHash = hash, allow = allow)
    }

    /** Sends a plain reply to an Agent session from a notification RemoteInput action. */
    suspend fun sendCliReplyFromNotification(sessionKey: String, text: String, expectedAccountDigest: String) {
        val core = verifiedClientForNotification(expectedAccountDigest)
        val id = UUID.randomUUID().toString()
        core.cliSend(sessionKey = sessionKey, text = text, clientMessageId = id, requestId = id)
    }

    /** Sends a plain reply to a Bot via `/api/agents/input` from a notification RemoteInput action. */
    suspend fun sendBotReplyFromNotification(botId: String, text: String, expectedAccountDigest: String) {
        val core = verifiedClientForNotification(expectedAccountDigest)
        core.send(botId = botId, text = text, clientId = UUID.randomUUID().toString())
    }

    private fun savedConnectionForNotification(): StoredConnection? = synchronized(persistenceLock) {
        val current = _state.value
        if (current.phase != Phase.Starting || current.connection != null) return@synchronized null
        val saved = store.load() ?: return@synchronized null
        if (saved.origin.isBlank() || saved.token.isBlank() || clock() >= saved.expiresAt) return@synchronized null
        val persistedEpoch = store.webStorageEpoch()
        val persistedPending = store.loadPendingCleanupNamespaces()
        val stale = saved.storageEpoch < persistedEpoch ||
            workspaceCleanupNamespaces(saved).any { it in persistedPending }
        if (stale) null else saved
    }

    private fun verifiedClientForNotification(expectedAccountDigest: String): CoreClient {
        if (isSameAccountDigest(expectedAccountDigest)) {
            client?.let { return it }
        }
        val saved = savedConnectionForNotification()
            ?: throw CoreException(401, "登录已失效", code = "unauthorized")
        val savedDigest = notificationAccountDigest(saved.origin, saved.publicCoreId, saved.sessionId)
        if (savedDigest != expectedAccountDigest) {
            throw CoreException(401, "登录已失效", code = "unauthorized")
        }
        return clientFactory(saved.origin).also { it.useToken(saved.token) }
    }

    fun areSystemNotificationsEnabled(): Boolean = notifier.isSystemEnabled()

    fun currentAccountDigest(): String? = synchronized(persistenceLock) {
        val current = _state.value
        val active = current.connection ?: return@synchronized null
        if (current.phase != Phase.Ready) return@synchronized null
        notificationAccountDigest(active.origin, active.publicCoreId, active.sessionId)
    }

    fun isSameAccountDigest(digest: String?): Boolean =
        !digest.isNullOrBlank() && digest == currentAccountDigest()

    /**
     * Checks account isolation for notification quick actions, falling back to the persisted
     * connection when the Android process was cold-started solely for a BroadcastReceiver.
     */
    fun isSameAccountDigestForNotification(digest: String?): Boolean {
        if (digest.isNullOrBlank()) return false
        if (isSameAccountDigest(digest)) return true
        val saved = savedConnectionForNotification() ?: return false
        return digest == notificationAccountDigest(saved.origin, saved.publicCoreId, saved.sessionId)
    }

    fun isCliSessionSuppressedInForeground(sessionKey: String): Boolean =
        foreground && (activeTarget as? NotificationTarget.CliSession)?.sessionKey == sessionKey

    fun clearSelection() {
        nativeChatVisible = false
        _state.update { it.copy(selectedBotId = null, messages = emptyList(), streaming = emptyList(), hasMore = false) }
    }

    fun send(text: String, attachmentIds: List<String> = emptyList()) {
        val body = text.trim()
        if (body.isEmpty() && attachmentIds.isEmpty()) return
        val botId = _state.value.selectedBotId ?: return
        val core = client ?: return
        val key = botId to (body + attachmentIds.joinToString("\u0000"))
        val clientId = pendingSend?.takeIf { it.first == key }?.second
            ?: UUID.randomUUID().toString().also { pendingSend = key to it }
        scope.launch {
            _state.update { it.copy(busy = true, error = null) }
            try {
                core.send(botId, body, clientId, attachmentIds)
                pendingSend = null
                _state.update { it.copy(busy = false) }
                requestReload(forceSnapshot = true)
            } catch (failure: CoreException) {
                _state.update { it.copy(busy = false, error = failure.message) }
            } catch (failure: Exception) {
                _state.update { it.copy(busy = false, error = failure.message ?: "发送失败，请重试") }
            }
        }
    }

    /** Uploads one attachment; the caller enforces the five-file, five-megabyte limits. */
    suspend fun uploadAttachment(botId: String, name: String, bytes: ByteArray): UploadedAttachment {
        val core = client ?: throw CoreException(0, "连接已断开")
        return core.uploadAttachment(botId, name, Base64.getEncoder().encodeToString(bytes))
    }

    /** Changes the per-Agent approval mode and refreshes the snapshot for its version. */
    fun setApprovalMode(mode: String) {
        val bot = _state.value.selectedBot ?: return
        val core = client ?: return
        scope.launch {
            _state.update { it.copy(busy = true, error = null) }
            try {
                core.setApprovalMode(bot.id, mode, bot.approvalSettingVersion)
                _state.update { it.copy(busy = false) }
                requestReload(forceSnapshot = true)
            } catch (failure: CoreException) {
                _state.update { it.copy(busy = false, error = failure.message) }
            } catch (failure: Exception) {
                _state.update { it.copy(busy = false, error = failure.message ?: "权限保存失败") }
            }
        }
    }

    suspend fun downloadAttachment(path: String): ByteArray {
        val core = client ?: throw CoreException(0, "连接已断开")
        return core.download(path)
    }

    /** Marks the selected Agent's conversation so its next message opens a new topic. */
    suspend fun startNewTopic(): Boolean {
        val core = client ?: throw CoreException(0, "连接已断开")
        val botId = _state.value.selectedBotId ?: throw CoreException(0, "没有选中的助手")
        val marked = core.newTopic(botId)
        requestReload(forceSnapshot = true)
        return marked
    }

    /** The whole transcript as Markdown, fetched page by page from the start. */
    suspend fun exportTranscript(): String {
        val core = client ?: throw CoreException(0, "连接已断开")
        val botId = _state.value.selectedBotId ?: throw CoreException(0, "没有选中的助手")
        val botName = _state.value.selectedBot?.name ?: "助手"
        val initial = loadedSync ?: throw CoreException(0, "状态尚未加载")
        val rows = mutableListOf<MessageRow>()
        var after = 0L
        var at = 0L
        while (true) {
            val feed = core.messages(botId, after = after, at = at)
            if (feed.sync.coreId != initial.coreId || feed.sync.privacyEpoch != initial.privacyEpoch) {
                throw CoreException(0, "对话已变化，请重新导出")
            }
            rows += feed.messages
            if (!feed.hasMore || feed.messages.isEmpty()) break
            after = feed.messages.last().seq
            at = feed.messages.last().createdAt
        }
        val formatter = DateTimeFormatter.ofPattern("M月d日 HH:mm")
        return rows.joinToString("\n\n---\n\n") { message ->
            "### ${Copy.senderLabel(message, botName, null)} · " +
                formatter.format(Instant.ofEpochMilli(message.createdAt).atZone(ZoneId.systemDefault())) +
                "\n\n" + message.content
        }
    }

    fun stopTasks() {
        val botId = _state.value.selectedBotId ?: return
        val running = _state.value.tasks.filter {
            it.botId == botId && !Copy.isTerminal(it.status) && it.status != "needs_reconciliation"
        }
        if (running.isEmpty()) return
        scope.launch {
            for (task in running) runCatching { client?.cancel(task.id) }
            requestReload(forceSnapshot = true)
        }
    }

    fun decide(approval: ApprovalRow, allow: Boolean) {
        scope.launch {
            try {
                client?.decide(approval.id, approval.argumentHash, allow)
            } catch (failure: Exception) {
                _state.update { it.copy(error = failure.message ?: "审批失败") }
            }
            requestReload(forceSnapshot = true)
        }
    }

    fun loadOlder() {
        val botId = _state.value.selectedBotId ?: return
        val oldest = _state.value.messages.firstOrNull()?.takeIf { it.seq > 1 } ?: return
        val firstSeq = oldest.seq
        scope.launch {
            try {
                val core = client ?: return@launch
                val expected = loadedSync
                val feed = core.messages(botId, before = firstSeq, at = oldest.createdAt)
                val current = _state.value
                if (client !== core || current.selectedBotId != botId || loadedSync != expected) return@launch
                if (!matchesHistory(feed)) { requestReload(forceSnapshot = true); return@launch }
                val merged = (feed.messages + current.messages).distinctBy { it.id }.sortedBy { it.seq }
                _state.update {
                    it.copy(
                        messages = merged,
                        hasMore = feed.messages.isNotEmpty() && (feed.messages.firstOrNull()?.seq ?: 1L) > 1L,
                    )
                }
                rememberHistory(botId)
            } catch (failure: Exception) {
                _state.update { it.copy(error = failure.message ?: "加载失败") }
            }
        }
    }

    fun retry() {
        when (_state.value.phase) {
            Phase.Starting -> bootstrapWake.trySend(Unit)
            Phase.Login -> scope.launch {
                val cleaned = ensureWorkspaceCleanupComplete()
                val commitFailed = synchronized(cleanupLock) { failedCleanupSpec?.pendingStoreCommit != null }
                _state.update {
                    if (it.phase == Phase.Login) {
                        it.copy(
                            hasPendingCleanupRetry = !cleaned,
                            error = if (cleaned) null else if (commitFailed) PERSIST_CLEAR_ERROR else CLEANUP_RETRY_ERROR,
                        )
                    } else it
                }
            }
            Phase.Ready -> requestReload(forceSnapshot = true, immediate = true)
        }
    }

    private fun isLiveStreamAllowed(): Boolean = foreground || _liveStreamActive.value

    fun setForeground(value: Boolean) {
        foreground = value
        if (value) {
            backgroundJob?.cancel()
            backgroundJob = null
            when (_state.value.phase) {
                Phase.Starting -> bootstrapWake.trySend(Unit)
                Phase.Ready -> {
                    _liveStreamActive.value = true
                    if (!refreshInFlight && (streamJob?.isActive != true || lastStreamFrameAt?.let { SyncPolicy.isStale(clock(), it) } == true)) startStream()
                    val hasPendingSnapshot = synchronized(syncLock) { snapshotWanted }
                    if (hasPendingSnapshot) requestReload(forceSnapshot = true, immediate = true)
                }
                Phase.Login -> resumeLogin()
            }
            return
        }
        backgroundJob?.cancel()
        if (_state.value.phase != Phase.Ready || streamJob?.isActive != true) {
            _liveStreamActive.value = false
            val pendingToPause = synchronized(syncLock) {
                if (!reloadInFlight && !snapshotUrgent && reloadJob?.isActive == true) {
                    scheduleToken++
                    reloadScheduledAt = Long.MAX_VALUE
                    reloadScheduledUrgent = false
                    reloadJob.also { reloadJob = null }
                } else null
            }
            pendingToPause?.cancel()
            return
        }
        backgroundJob = scope.launch {
            delay(backgroundGraceMs)
            if (!foreground) {
                _liveStreamActive.value = false
                streamJob?.cancel()
                streamJob = null
                val pendingToPause = synchronized(syncLock) {
                    if (!reloadInFlight && !snapshotUrgent && reloadJob?.isActive == true) {
                        scheduleToken++
                        reloadScheduledAt = Long.MAX_VALUE
                        reloadScheduledUrgent = false
                        reloadJob.also { reloadJob = null }
                    } else null
                }
                pendingToPause?.cancel()
            }
        }
    }

    fun close() {
        bootstrapJob?.cancel()
        bootstrapJob = null
        methodsJob?.cancel()
        methodsJob = null
        browserJob?.cancel()
        browserJob = null
        dropChoice()
        stopLive()
    }

    // ---- data flow -------------------------------------------------------

    private fun hasActiveSnapshotWorkLocked(): Boolean =
        reloadInFlight || reloadJob?.isActive == true

    private fun isVersionLoadedLocked(cursor: Long?, revision: Long?): Boolean {
        val current = loadedSync ?: return false
        val currentCursor = current.cursor
        if (cursor != null && currentCursor < cursor) return false
        val currentRevision = current.revision
        if (revision != null && (currentRevision == null || currentRevision < revision)) return false
        return true
    }

    private fun recordSnapshotFailureLocked(startedDemand: Long): Boolean {
        snapshotWanted = true
        if (snapshotDemandSeq == startedDemand) {
            pendingCursor = null
            pendingRevision = null
        }
        val attempt = snapshotFailureCount++
        val delayMs = SyncPolicy.backoffMs(attempt)
        val now = clock()
        snapshotRetryAt = if (delayMs >= Long.MAX_VALUE - now) Long.MAX_VALUE else now + delayMs
        return isLiveStreamAllowed() || snapshotUrgent
    }

    private fun computeReloadDelayLocked(now: Long, urgent: Boolean, immediate: Boolean): Long {
        if (immediate) return 0L
        if (urgent) return tailDelayMs
        val backoffRemaining = if (snapshotRetryAt > 0L) (snapshotRetryAt - now).coerceAtLeast(0L) else 0L
        if (nativeChatVisible) return maxOf(tailDelayMs, backoffRemaining)
        val last = lastSnapshotAt ?: return maxOf(tailDelayMs, backoffRemaining)
        val elapsed = (now - last).coerceAtLeast(0L)
        val throttleRemaining = (snapshotMinIntervalMs - elapsed).coerceAtLeast(0L)
        return maxOf(tailDelayMs, throttleRemaining, backoffRemaining)
    }

    private fun createScheduledReloadLocked(now: Long, delayMs: Long, urgent: Boolean, immediate: Boolean): Job {
        val expectedToken = ++scheduleToken
        reloadScheduledAt = if (delayMs >= Long.MAX_VALUE - now) Long.MAX_VALUE else now + delayMs
        reloadScheduledUrgent = urgent || immediate
        val job = scope.launch(start = CoroutineStart.LAZY) {
            if (delayMs > 0L) delay(delayMs)
            reload(
                forceSnapshot = urgent,
                forceImmediate = immediate,
                fromScheduler = true,
                expectedScheduleToken = expectedToken,
            )
        }
        reloadJob = job
        return job
    }

    private fun schedulePendingReload() {
        var jobToCancel: Job? = null
        var jobToStart: Job? = null
        synchronized(syncLock) {
            if (!snapshotWanted) return
            val urgent = snapshotUrgent
            val immediate = snapshotImmediate
            if (!isLiveStreamAllowed() && !urgent) return
            if (reloadInFlight) {
                val active = reloadJob
                if (immediate && active != null && (!reloadInFlightImmediate || reloadInFlightGen != syncGeneration)) {
                    scheduleToken++
                    jobToCancel = active
                    reloadJob = null
                    reloadToken++
                    reloadInFlight = false
                    reloadInFlightImmediate = false
                    reloadInFlightGen = 0L
                    reloadScheduledAt = Long.MAX_VALUE
                    reloadScheduledUrgent = false
                } else {
                    return
                }
            }
            val now = clock()
            val delayMs = computeReloadDelayLocked(now, urgent, immediate)
            val targetAt = if (delayMs >= Long.MAX_VALUE - now) Long.MAX_VALUE else now + delayMs
            val active = reloadJob
            if (active?.isActive == true) {
                val replaces = (immediate && !reloadScheduledUrgent) || targetAt < reloadScheduledAt
                if (!replaces) return
                scheduleToken++
                jobToCancel = active
                reloadJob = null
            }
            jobToStart = createScheduledReloadLocked(now, delayMs, urgent, immediate)
        }
        jobToCancel?.cancel()
        jobToStart?.start()
    }

    private fun requestReload(
        forceSnapshot: Boolean = false,
        immediate: Boolean = false,
        changeCursor: Long? = null,
        changeRevision: Long? = null,
    ) {
        val shouldSchedule = synchronized(syncLock) {
            val isRoutineChange = !forceSnapshot && !immediate && (changeCursor != null || changeRevision != null)
            val samePending = changeCursor == pendingCursor && changeRevision == pendingRevision
            if (isRoutineChange && snapshotWanted && samePending &&
                (hasActiveSnapshotWorkLocked() || isVersionLoadedLocked(changeCursor, changeRevision))
            ) {
                false
            } else {
                if (forceSnapshot || immediate || isRoutineChange) {
                    snapshotWanted = true
                    snapshotDemandSeq++
                }
                if (forceSnapshot || immediate) {
                    snapshotUrgent = true
                    snapshotFailureCount = 0
                    snapshotRetryAt = 0L
                }
                if (immediate) snapshotImmediate = true
                if (changeCursor != null) {
                    pendingCursor = maxOf(pendingCursor ?: Long.MIN_VALUE, changeCursor)
                }
                if (changeRevision != null) {
                    pendingRevision = maxOf(pendingRevision ?: Long.MIN_VALUE, changeRevision)
                }
                true
            }
        }
        if (shouldSchedule) schedulePendingReload()
    }

    private suspend fun reload(
        forceSnapshot: Boolean = false,
        forceImmediate: Boolean = false,
        fromScheduler: Boolean = false,
        expectedScheduleToken: Long = 0L,
    ) {
        awaitRefreshIfInFlight()
        val snapshotOwner = captureOwnership() ?: return
        val core = snapshotOwner.client
        var jobToCancel: Job? = null
        var deferJobToStart: Job? = null
        var shouldFetch = false
        var startedDemand = 0L
        var startedGen = 0L
        var myToken = 0L
        var staleScheduler = false
        synchronized(syncLock) {
            if (fromScheduler && expectedScheduleToken != scheduleToken) {
                staleScheduler = true
                return@synchronized
            }
            if (fromScheduler) {
                reloadScheduledAt = Long.MAX_VALUE
                reloadScheduledUrgent = false
            }
            val now = clock()
            val claimUrgent = forceSnapshot || snapshotUrgent
            val claimImmediate = forceImmediate || snapshotImmediate
            val last = lastSnapshotAt
            val retryRemaining = if (snapshotRetryAt > 0L) (snapshotRetryAt - now).coerceAtLeast(0L) else 0L
            val throttleRemaining = if (!nativeChatVisible && last != null) {
                (snapshotMinIntervalMs - (now - last).coerceAtLeast(0L)).coerceAtLeast(0L)
            } else {
                0L
            }
            val remaining = maxOf(throttleRemaining, retryRemaining)
            val intervalElapsed = last == null || throttleRemaining == 0L
            val wanted = claimUrgent || snapshotWanted || intervalElapsed
            if (!wanted || (!claimUrgent && !nativeChatVisible && !isLiveStreamAllowed())) {
                shouldFetch = false
            } else if (!claimUrgent && remaining > 0L) {
                if (fromScheduler) reloadJob = null
                deferJobToStart = createScheduledReloadLocked(now, remaining, urgent = false, immediate = false)
                shouldFetch = false
            } else {
                if (!fromScheduler && !reloadInFlight) {
                    scheduleToken++
                    jobToCancel = reloadJob
                    reloadJob = null
                    reloadScheduledAt = Long.MAX_VALUE
                    reloadScheduledUrgent = false
                }
                myToken = ++reloadToken
                reloadInFlight = true
                reloadInFlightImmediate = claimImmediate
                reloadInFlightGen = syncGeneration
                startedDemand = snapshotDemandSeq
                startedGen = syncGeneration
                // Consume urgency for the claimed run so in-flight routine changes stay throttled.
                snapshotUrgent = false
                snapshotImmediate = false
                snapshotRetryAt = 0L
                shouldFetch = true
            }
        }
        if (staleScheduler) return
        jobToCancel?.cancel()
        deferJobToStart?.start()
        if (shouldFetch) {
            var forceRescheduleAfter = false
            try {
                val snapshot = core.workspaceStatus()
                val outcome = commitSnapshot(
                    expectedClient = core,
                    expectedOrigin = snapshotOwner.connection.origin,
                    expectedSessionId = snapshotOwner.connection.sessionId,
                    next = snapshot,
                    startedGen = startedGen,
                    startedDemand = startedDemand,
                )
                if (outcome.replaced) {
                    if (client === core) forceRescheduleAfter = true
                    return
                }
                if (outcome.applied) {
                    outcome.connectionToSave?.let { saved ->
                        restoreNotificationPreference(saved)
                        val expectedGeneration = outcome.persistenceGeneration
                        scope.launch(persistDispatcher) {
                            saveConnectionIfCurrent(saved, expectedGeneration)
                        }
                    }
                    if (outcome.invalid) {
                        requestReload(forceSnapshot = true)
                    }
                    announce(outcome.previousState, outcome.nextState, invalid = outcome.invalid)
                } else if (outcome.stale) {
                    forceRescheduleAfter = synchronized(syncLock) {
                        if (client === core) recordSnapshotFailureLocked(startedDemand) else false
                    }
                }
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: CoreException) {
                if (failure.status == 401) {
                    when (handleUnauthorized(snapshotOwner)) {
                        UnauthorizedOutcome.EXPIRED -> return
                        UnauthorizedOutcome.IGNORED_ROTATED -> {
                            forceRescheduleAfter = synchronized(syncLock) {
                                if (client === core && _state.value.phase == Phase.Ready) {
                                    snapshotWanted = true
                                    snapshotUrgent = true
                                    true
                                } else false
                            }
                            return
                        }
                        UnauthorizedOutcome.DEFERRED_TRANSIENT -> {
                            if (client === core) markLost(failure.message)
                            forceRescheduleAfter = synchronized(syncLock) {
                                if (client === core) recordSnapshotFailureLocked(startedDemand) else false
                            }
                            return
                        }
                    }
                }
                if (client === core) markLost(failure.message)
                forceRescheduleAfter = synchronized(syncLock) {
                    if (client === core) recordSnapshotFailureLocked(startedDemand) else false
                }
            } catch (failure: Exception) {
                if (client === core) markLost(failure.message)
                forceRescheduleAfter = synchronized(syncLock) {
                    if (client === core) recordSnapshotFailureLocked(startedDemand) else false
                }
            } finally {
                val shouldScheduleFollowUp = synchronized(syncLock) {
                    if (reloadToken == myToken) {
                        reloadInFlight = false
                        reloadInFlightImmediate = false
                        reloadInFlightGen = 0L
                        if (fromScheduler && expectedScheduleToken == scheduleToken) reloadJob = null
                        val hasNewDemand = snapshotDemandSeq != startedDemand && (isLiveStreamAllowed() || snapshotUrgent)
                        (forceRescheduleAfter || hasNewDemand) && client === core && snapshotWanted
                    } else {
                        false
                    }
                }
                if (shouldScheduleFollowUp) schedulePendingReload()
            }
        }
        awaitRefreshIfInFlight()
        val feedOwner = captureOwnership()?.takeIf { it.client === core } ?: return
        val botId = _state.value.selectedBotId ?: return
        if (!nativeChatVisible) return
        val after = selectedSeq
        try {
            val feed = if (after > 0) core.messages(botId, after = after, at = _state.value.messages.lastOrNull()?.createdAt ?: 0)
                else core.messages(botId, at = loadedSync?.at ?: clock())
            if (client !== core || _state.value.selectedBotId != botId) return
            if (!matchesHistory(feed)) {
                localHistory.clear()
                selectedSeq = 0
                _state.update { it.copy(messages = emptyList(), streaming = emptyList(), hasMore = false) }
                requestReload(forceSnapshot = true)
                return
            }
            if (after == 0L && selectedSeq != 0L) return
            applyFeed(feed, replace = after == 0L)
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (failure: CoreException) {
            if (failure.status == 401) {
                when (handleUnauthorized(feedOwner)) {
                    UnauthorizedOutcome.EXPIRED -> return
                    UnauthorizedOutcome.IGNORED_ROTATED -> {
                        if (client === core && _state.value.phase == Phase.Ready) requestReload(forceSnapshot = true)
                        return
                    }
                    UnauthorizedOutcome.DEFERRED_TRANSIENT -> {
                        if (client === core) markLost(failure.message)
                        return
                    }
                }
            }
            if (client === core) markLost(failure.message)
        } catch (failure: Exception) {
            if (client === core) markLost(failure.message)
        }
    }

    private class SnapshotOutcome(
        val applied: Boolean,
        val replaced: Boolean = false,
        val stale: Boolean = false,
        val invalid: Boolean = false,
        val previousState: UiState = UiState(),
        val nextState: UiState = UiState(),
        val connectionToSave: StoredConnection? = null,
        val persistenceGeneration: Long = 0L,
    )

    private fun isStaleSync(candidate: SyncState, current: SyncState): Boolean {
        val candidateCursor = candidate.cursor
        val currentCursor = current.cursor
        if (candidateCursor < currentCursor) return true
        val candidateRevision = candidate.revision
        val currentRevision = current.revision
        return candidateCursor == currentCursor &&
            candidateRevision != null &&
            currentRevision != null &&
            candidateRevision < currentRevision
    }

    private fun commitSnapshot(
        expectedClient: CoreClient,
        expectedOrigin: String,
        expectedSessionId: String,
        next: CoreState,
        startedGen: Long,
        startedDemand: Long,
    ): SnapshotOutcome {
        val invalid: Boolean
        synchronized(syncLock) {
            if (client !== expectedClient || startedGen != syncGeneration) {
                return SnapshotOutcome(applied = false, replaced = true)
            }
            val previousSync = loadedSync
            invalid = previousSync != null && (
                previousSync.coreId != next.sync.coreId ||
                    previousSync.bootId != next.sync.bootId ||
                    previousSync.privacyEpoch != next.sync.privacyEpoch
                )
            if (!invalid && previousSync != null && isStaleSync(next.sync, previousSync)) {
                return SnapshotOutcome(applied = false, stale = true)
            }
            loadedSync = next.sync
            lastSnapshotAt = clock()
            snapshotFailureCount = 0
            snapshotRetryAt = 0L
            if (invalid) {
                localHistory.clear()
                selectedSeq = 0
            }
            if (snapshotDemandSeq == startedDemand) {
                snapshotWanted = false
                pendingCursor = null
                pendingRevision = null
            }
        }
        return synchronized(persistenceLock) {
            val previous = _state.value
            val active = previous.connection
            if (client !== expectedClient ||
                startedGen != syncGeneration ||
                previous.phase != Phase.Ready ||
                active == null ||
                active.origin != expectedOrigin ||
                active.sessionId != expectedSessionId
            ) {
                return@synchronized SnapshotOutcome(applied = false, replaced = true)
            }
            val expectedPersistenceGen = persistenceGeneration
            var connectionToSave: StoredConnection? = null
            val connection = if (active.workspaceCoreId == next.sync.coreId) {
                active
            } else {
                active.copy(workspaceCoreId = next.sync.coreId).also { connectionToSave = it }
            }
            _state.update {
                it.copy(
                    connection = connection,
                    bots = next.bots,
                    tasks = next.tasks,
                    approvals = next.approvals,
                    connected = true,
                    error = null,
                    messages = if (invalid) emptyList() else it.messages,
                    streaming = if (invalid) emptyList() else it.streaming,
                    hasMore = if (invalid) false else it.hasMore,
                )
            }
            SnapshotOutcome(
                applied = true,
                invalid = invalid,
                previousState = previous,
                nextState = _state.value,
                connectionToSave = connectionToSave,
                persistenceGeneration = expectedPersistenceGen,
            )
        }
    }

    private fun matchesHistory(feed: MessageFeed): Boolean {
        val current = loadedSync ?: return true
        return feed.sync.coreId.isEmpty() || (current.coreId == feed.sync.coreId &&
            current.bootId == feed.sync.bootId && current.privacyEpoch == feed.sync.privacyEpoch)
    }

    private fun applyFeed(feed: MessageFeed, replace: Boolean) {
        val current = _state.value
        val merged = if (replace) {
            feed.messages.sortedBy { it.seq }
        } else {
            val seen = current.messages.map { it.id }.toSet()
            (current.messages + feed.messages.filter { it.id !in seen }).sortedBy { it.seq }
        }
        val lastSeq = merged.lastOrNull()?.seq ?: 0L
        selectedSeq = maxOf(selectedSeq, lastSeq)
        val hasMore = if (replace) (feed.hasOlder ?: ((feed.messages.firstOrNull()?.seq ?: 1L) > 1L)) else current.hasMore
        _state.update {
            it.copy(
                messages = merged,
                streaming = feed.streaming.filter { stream -> stream.text.isNotEmpty() },
                hasMore = hasMore,
                connected = true,
                error = null,
            )
        }
        val botId = _state.value.selectedBotId
        if (botId != null) rememberHistory(botId)
        if (botId != null && lastSeq > 0) {
            scope.launch { runCatching { client?.markRead(botId, lastSeq) } }
        }
    }

    private fun announce(previous: UiState, next: UiState, invalid: Boolean) {
        val suppressedBotId = if (foreground) {
            (activeTarget as? NotificationTarget.Bot)?.botId ?: next.selectedBotId.takeIf { nativeChatVisible }
        } else {
            null
        }
        // Retire notifications whenever a local approval resolves/expires or a bot becomes read elsewhere.
        fun UiState.hasLocalApproval(botId: String) = approvals.any { it.botId == botId && it.externalGroup == 0 }
        val connection = next.connection
        val sameWorkspaceSession = connection != null &&
            previous.connection?.workspaceCoreId == connection.workspaceCoreId &&
            isSameSession(connection.sessionId, connection.storageEpoch)
        if (sameWorkspaceSession) {
            val previousApprovalBots = previous.approvals.asSequence()
                .filter { it.externalGroup == 0 }
                .map { it.botId }
                .toSet()
            val cancelled = mutableSetOf<String>()
            for (botId in previousApprovalBots) {
                if (!next.hasLocalApproval(botId) && cancelled.add(botId)) {
                    notifier.cancelBot(botId)
                }
            }
            val previousUnreadBots = previous.bots.asSequence()
                .filter { it.unreadCount > 0L }
                .map { it.id }
                .toSet()
            for (bot in next.bots) {
                if (bot.unreadCount <= 0L && bot.id in previousUnreadBots &&
                    !next.hasLocalApproval(bot.id) && cancelled.add(bot.id)
                ) {
                    notifier.cancelBot(bot.id)
                }
            }
        }

        if (invalid) {
            botsAnnounceSeeded = false
            announcedBotSeq.clear()
            return
        }
        if (!botsAnnounceSeeded) {
            botsAnnounceSeeded = true
            announcedBotSeq.clear()
            for (bot in next.bots) {
                val seq = bot.notificationSeq
                if (seq != null && seq > 0L) announcedBotSeq[bot.id] = seq
            }
            return
        }
        val accountDigest = currentAccountDigest() ?: return
        val rules = _notificationRules.value
        val quietNow = rules.isQuietAt(clock())
        if (!rules.anyEnabled) {
            for (bot in next.bots) {
                val seq = bot.notificationSeq
                if (seq != null && seq > 0L) {
                    announcedBotSeq[bot.id] = maxOf(announcedBotSeq[bot.id] ?: 0L, seq)
                }
            }
            return
        }
        fun notificationName(bot: BotRow?): String = bot?.notificationTitle?.takeIf { it.isNotBlank() } ?: "NexBot"
        val knownApprovals = previous.approvals.map { it.id }.toSet()
        val approvedBots = mutableSetOf<String>()
        if (rules.attention) {
            for (approval in next.approvals) {
                // An open conversation suppresses replies, but approvals still need a decision.
                if (approval.externalGroup != 0 || approval.id in knownApprovals) continue
                if (!approvedBots.add(approval.botId)) continue
                val bot = next.bots.firstOrNull { it.id == approval.botId }
                val preview = approval.mobilePreview?.takeIf { it.isNotBlank() }
                    ?: approval.toolName.takeIf { Regex("[A-Za-z0-9_.-]{1,48}").matches(it) }?.let { tool ->
                        when (tool) {
                            "plan.propose" -> "方案已整理好，可以开始吗？"
                            "memory.forget" -> "需要清理相关记忆，允许吗？"
                            "connector.call" -> "需要调用连接器，允许吗？"
                            "agent.update" -> "需要修改助手资料，允许吗？"
                            "device.phone" -> "需要操作安卓手机，允许吗？"
                            "secret.delete" -> "需要删除密钥，允许吗？"
                            "user.avatar" -> "需要修改账号头像，允许吗？"
                            else -> {
                                val label = Copy.approvalLabel(tool)
                                if (label == tool) "有一项操作待你批准" else "需要${label}，允许吗？"
                            }
                        }
                    }
                val requestMeta = NotificationRequestMeta(
                    id = approval.id,
                    kind = "permission",
                    // Safety gate: never infer quick=true; keep Core's explicit boolean only.
                    quick = if (approval.quick == true) true else null,
                    command = approval.command,
                    hash = approval.argumentHash.takeIf { it.isNotBlank() },
                )
                notifier.approval(
                    botId = approval.botId,
                    botName = notificationName(bot),
                    look = CompanionLook.chosen(bot, next.bots),
                    accountDigest = accountDigest,
                    preview = preview,
                    eventId = "bot-approval:${approval.id}",
                    request = requestMeta,
                    silent = quietNow,
                )
            }
        }
        for (bot in next.bots) {
            val seq = bot.notificationSeq
            if (bot.id == suppressedBotId || bot.id in approvedBots) {
                if (seq != null && seq > 0L) {
                    announcedBotSeq[bot.id] = maxOf(announcedBotSeq[bot.id] ?: 0L, seq)
                }
                continue
            }
            val prior = previous.bots.firstOrNull { it.id == bot.id }
            if (seq != null) {
                if (seq <= 0L || bot.unreadCount <= 0L) continue
                val lastSeq = maxOf(prior?.notificationSeq ?: 0L, announcedBotSeq[bot.id] ?: 0L)
                if (seq <= lastSeq) continue
                announcedBotSeq[bot.id] = seq
            } else if (bot.unreadCount <= (prior?.unreadCount ?: 0L)) {
                continue
            }
            val isReport = bot.notificationReport == true
            val isUrgent = bot.notificationUrgent == true
            if (isUrgent) {
                if (!rules.attention) continue
            } else if (isReport) {
                if (quietNow) continue
                when (rules.completion) {
                    NotificationRules.Completion.Off -> continue
                    NotificationRules.Completion.Long -> {
                        val dur = bot.notificationDurationMs
                        if (dur != null && dur < NotificationRules.Completion.LONG_TURN_MS) continue
                    }
                    NotificationRules.Completion.Always -> Unit
                }
            } else {
                if (quietNow || !rules.replies) continue
            }
            val preview = bot.notificationPreview ?: if (isReport) "查看最新回复" else null
            val eventId = if (seq != null) {
                "bot-reply:${bot.id}:seq:$seq"
            } else {
                "bot-reply:${bot.id}:${bot.unreadCount}:${bot.lastMessageAt ?: 0L}"
            }
            notifier.reply(
                botId = bot.id,
                botName = bot.notificationReportTitle?.takeIf { isReport && it.isNotBlank() } ?: notificationName(bot),
                look = CompanionLook.chosen(bot, next.bots),
                report = isReport,
                accountDigest = accountDigest,
                preview = preview,
                urgent = isUrgent,
                eventId = eventId,
                silent = quietNow && isUrgent,
                stage = bot.notificationStage,
            )
        }
    }

    private fun markLost(message: String?) {
        _state.update { it.copy(connected = false, error = message ?: "Core 连接中断，正在重新同步…") }
    }

    // ---- live stream -----------------------------------------------------

    private class StreamStopped : Exception()

    internal fun onChangeFrame(frame: LiveFrame.Change) {
        cursor = frame.cursor.toString()
        var needsInvalidation = false
        var needsReset = false
        var shouldReload = false
        var shouldMarkConnected = false
        synchronized(syncLock) {
            val currentSync = loadedSync
            needsReset = SyncPolicy.needsSnapshot(frame, currentSync)
            needsInvalidation = frame.reset || (currentSync != null && needsReset)
            if (needsReset) {
                loadedSync = null
                localHistory.clear()
                selectedSeq = 0
                pendingCursor = null
                pendingRevision = null
                if (needsInvalidation) {
                    syncGeneration++
                    snapshotFailureCount = 0
                    snapshotRetryAt = 0L
                }
                _state.update {
                    it.copy(messages = emptyList(), streaming = emptyList(), hasMore = false)
                }
            }
            shouldReload = needsInvalidation || needsReset ||
                frame.revision == null || frame.revision != currentSync?.revision || frame.cursor != currentSync?.cursor
            shouldMarkConnected = !shouldReload && !_state.value.connected
        }
        if (needsInvalidation) {
            requestReload(forceSnapshot = true, immediate = true)
        } else if (shouldReload) {
            val shouldThrottle = !nativeChatVisible && !needsReset
            requestReload(
                forceSnapshot = !shouldThrottle,
                changeCursor = frame.cursor,
                changeRevision = frame.revision,
            )
        } else if (shouldMarkConnected) {
            _state.update { it.copy(connected = true, error = null) }
        }
    }

    internal data class StreamRevocationHandle(
        val client: CoreClient,
        val connection: StoredConnection,
        val persistenceGeneration: Long,
        val streamGeneration: Long,
    )

    internal fun captureStreamHandleForTest(): StreamRevocationHandle? = synchronized(persistenceLock) {
        val activeClient = client ?: return@synchronized null
        val activeConnection = _state.value.connection ?: return@synchronized null
        if (_state.value.phase != Phase.Ready) return@synchronized null
        StreamRevocationHandle(activeClient, activeConnection, persistenceGeneration, streamGeneration)
    }

    internal fun deliverStreamRevokedForTest(handle: StreamRevocationHandle): Boolean = expire(
        connection = handle.connection,
        message = "登录已过期，请重新登录",
        expectedClient = handle.client,
        expectedSessionId = handle.connection.sessionId,
        expectedToken = handle.connection.token,
        expectedGeneration = handle.persistenceGeneration,
        expectedStreamGeneration = handle.streamGeneration,
    )

    private fun stopStream() {
        val (jobToCancel, nextEpoch) = synchronized(persistenceLock) {
            val epoch = ++streamGeneration
            streamJob.also { streamJob = null } to epoch
        }
        _sessionStreamEpoch.update { maxOf(it, nextEpoch) }
        jobToCancel?.cancel()
    }

    private fun startStream() {
        val (core, myStreamGen, previousJob) = synchronized(persistenceLock) {
            if (refreshInFlight) return
            val activeClient = client ?: return
            if (_state.value.phase != Phase.Ready) return
            val gen = ++streamGeneration
            val prev = streamJob
            streamJob = null
            Triple(activeClient, gen, prev)
        }
        previousJob?.cancel()
        lastStreamFrameAt = null
        val job = scope.launch(start = CoroutineStart.LAZY) {
            var attempt = 0
            android.util.Log.d("NexBotRepo", "stream starting cursor=$cursor")
            while (isActive && isLiveStreamAllowed()) {
                val streamOwner = captureOwnership()?.takeIf {
                    it.client === core && !refreshInFlight && streamGeneration == myStreamGen
                } ?: break
                try {
                    core.events(cursor, "?incremental=1").collect { frame ->
                        if (client !== core || refreshInFlight || streamGeneration != myStreamGen) return@collect
                        lastStreamFrameAt = clock()
                        when (frame) {
                            is LiveFrame.Change -> {
                                attempt = 0
                                onChangeFrame(frame)
                            }

                            LiveFrame.Revoked -> throw StreamStopped()
                            is LiveFrame.Unknown -> Unit
                        }
                    }
                    if (!isLiveStreamAllowed() || client !== core || refreshInFlight || streamGeneration != myStreamGen) break
                    android.util.Log.d("NexBotRepo", "stream ended, reconnecting")
                    delay(SyncPolicy.backoffMs(attempt++))
                } catch (stopped: StreamStopped) {
                    android.util.Log.d("NexBotRepo", "stream revoked")
                    handleUnauthorized(streamOwner, expectedStreamGeneration = myStreamGen)
                    break
                } catch (cancelled: CancellationException) {
                    throw cancelled
                } catch (failure: CoreException) {
                    android.util.Log.w("NexBotRepo", "stream refused ${failure.status}", failure)
                    if (failure.status == 401) {
                        handleUnauthorized(streamOwner, expectedStreamGeneration = myStreamGen)
                        break
                    }
                    if (client !== core || refreshInFlight || streamGeneration != myStreamGen) break
                    markLost(failure.message)
                    delay(SyncPolicy.backoffMs(attempt++))
                } catch (failure: Exception) {
                    android.util.Log.w("NexBotRepo", "stream failed", failure)
                    if (!isLiveStreamAllowed() || client !== core || refreshInFlight || streamGeneration != myStreamGen) break
                    markLost(null)
                    delay(SyncPolicy.backoffMs(attempt++))
                }
            }
        }
        val shouldStart = synchronized(persistenceLock) {
            if (!refreshInFlight && client === core && streamGeneration == myStreamGen) {
                streamJob = job
                true
            } else {
                false
            }
        }
        if (shouldStart) job.start() else job.cancel()
    }

    private fun startPolling() {
        pollJob?.cancel()
        pollJob = scope.launch {
            while (isActive) {
                delay(tickMs)
                val current = _state.value
                if (!foreground || current.phase != Phase.Ready) continue
                refreshSessionIfNeeded()
                awaitRefreshIfInFlight()
                if (_state.value.phase != Phase.Ready) continue
                if (lastStreamFrameAt?.let { clock() - it >= 25_000L } != false) requestReload(forceSnapshot = true)
            }
        }
    }

    private fun refreshSessionIfNeeded() {
        val myDeferred = CompletableDeferred<Unit>()
        var myJob: Job? = null
        var beforeEpoch = 0L
        var owner: SessionOwnership? = null
        var previousStreamJob: Job? = null
        synchronized(persistenceLock) {
            if (refreshInFlight) return
            val activeClient = client ?: return
            val current = _state.value
            val activeConnection = current.connection ?: return
            if (current.phase != Phase.Ready) return
            if (isLogoutInFlightForLocked(activeConnection.sessionId)) return
            if (activeConnection.expiresAt <= refreshCeiling) return
            if (!SyncPolicy.shouldRefresh(clock(), activeConnection.expiresAt)) return
            refreshInFlight = true
            refreshDeferred = myDeferred
            beforeEpoch = ++streamGeneration
            previousStreamJob = streamJob.also { streamJob = null }
            val captured = SessionOwnership(activeClient, activeConnection, persistenceGeneration)
            owner = captured
            myJob = scope.launch(start = CoroutineStart.LAZY) {
                val connection = captured.connection
                val expectedGeneration = captured.generation
                val refreshing = captured.client
                try {
                    val session = refreshing.refresh()
                    if (client !== refreshing) {
                        if (session.token.isNotBlank() && session.token != connection.token) {
                            // Session ended while refresh was in flight; revoke the newly rotated token.
                            scope.launch { runCatching { refreshing.logout() } }
                        }
                        return@launch
                    }
                    if (SyncPolicy.shouldRefresh(clock(), session.expiresAt)) {
                        refreshCeiling = session.expiresAt
                    } else {
                        refreshCeiling = 0L
                    }
                    if (session.token == connection.token &&
                        session.sessionId == connection.sessionId &&
                        session.expiresAt == connection.expiresAt
                    ) {
                        return@launch
                    }
                    val orphanRotatedClient = withContext(persistDispatcher) {
                        synchronized(persistenceLock) {
                            val state = _state.value
                            val active = state.connection
                            if (client === refreshing &&
                                persistenceGeneration == expectedGeneration &&
                                state.phase == Phase.Ready &&
                                active != null &&
                                active.origin == connection.origin &&
                                active.sessionId == connection.sessionId &&
                                active.token == connection.token
                            ) {
                                val updated = active.copy(
                                    token = session.token,
                                    sessionId = session.sessionId,
                                    expiresAt = session.expiresAt,
                                )
                                persistenceGeneration++
                                store.save(updated)
                                _state.update { it.copy(connection = updated) }
                                null
                            } else if (session.token.isNotBlank() && session.token != connection.token) {
                                refreshing
                            } else {
                                null
                            }
                        }
                    }
                    if (orphanRotatedClient != null) {
                        scope.launch { runCatching { orphanRotatedClient.logout() } }
                    }
                } catch (failure: CoreException) {
                    if (failure.status == 401) {
                        expire(
                            connection = connection,
                            message = "登录已过期，请重新登录",
                            expectedClient = refreshing,
                            expectedSessionId = connection.sessionId,
                            expectedToken = connection.token,
                            expectedGeneration = expectedGeneration,
                            fromRefresh = true,
                        )
                    }
                } catch (cancelled: CancellationException) {
                    throw cancelled
                } catch (_: Exception) {
                    // Transient refresh failure keeps the existing session; reconnect stream below.
                } finally {
                    var shouldRestartStream = false
                    var shouldNotifyBridge = false
                    var afterEpoch: Long? = null
                    synchronized(persistenceLock) {
                        if (refreshJob === myJob) refreshJob = null
                        if (refreshDeferred === myDeferred) {
                            refreshInFlight = false
                            refreshDeferred = null
                        }
                        if (client === refreshing) {
                            val stillReady = _state.value.phase == Phase.Ready
                            val loggingOut = isLogoutInFlightForLocked(connection.sessionId)
                            if (stillReady && loggingOut) {
                                streamResumeDeferredByLogout.add(connection.sessionId)
                            }
                            shouldRestartStream = !loggingOut && foreground && stillReady && streamJob?.isActive != true
                            shouldNotifyBridge = !loggingOut && stillReady
                            if (stillReady) afterEpoch = ++streamGeneration
                        }
                    }
                    afterEpoch?.let { epoch -> _sessionStreamEpoch.update { maxOf(it, epoch) } }
                    myDeferred.complete(Unit)
                    if (shouldNotifyBridge) notifyBridgeAfterRefresh()
                    if (shouldRestartStream) startStream()
                }
            }
            refreshJob = myJob
        }
        if (owner == null) return
        _sessionStreamEpoch.update { maxOf(it, beforeEpoch) }
        previousStreamJob?.cancel()
        notifyBridgeBeforeRefresh()
        myJob?.start()
    }

    private fun stopLive() {
        val reloadToCancel = synchronized(syncLock) {
            scheduleToken++
            reloadToken++
            reloadInFlight = false
            reloadInFlightImmediate = false
            reloadInFlightGen = 0L
            snapshotWanted = false
            snapshotUrgent = false
            snapshotImmediate = false
            snapshotFailureCount = 0
            snapshotRetryAt = 0L
            pendingCursor = null
            pendingRevision = null
            lastSnapshotAt = null
            reloadScheduledAt = Long.MAX_VALUE
            reloadScheduledUrgent = false
            reloadJob.also { reloadJob = null }
        }
        stopStream()
        pollJob?.cancel()
        reloadToCancel?.cancel()
        backgroundJob?.cancel()
        nativeChatVisible = false
        botsAnnounceSeeded = false
        _liveStreamActive.value = false
        lastStreamFrameAt = null
        val (refreshToCancel, deferredToComplete) = synchronized(persistenceLock) {
            refreshInFlight = false
            streamResumeDeferredByLogout.clear()
            val job = refreshJob.also { refreshJob = null }
            val deferred = refreshDeferred.also { refreshDeferred = null }
            job to deferred
        }
        refreshToCancel?.cancel()
        deferredToComplete?.complete(Unit)
        refreshCeiling = 0L
        pollJob = null
        backgroundJob = null
    }

    private companion object {
        /** Used when Core does not say how long to wait before texting another code. */
        const val DEFAULT_RESEND_SECONDS = 60
        const val CHOICE_EXPIRED = "验证已过期，请重新登录"
        const val PERSIST_CLEAR_ERROR = "本地登录状态清除失败，请重试"
        const val CLEANUP_RETRY_ERROR = "清理上一账号本地数据失败，请重试"
        const val CLEANUP_TIMEOUT_ERROR = "清理上一账号本地数据超时，请重试"

        /** The longest a browser login is polled when Core's expiry looks wrong (clock skew, missing). */
        const val BROWSER_LOGIN_MAX_MS = 15 * 60_000L

        /** Consecutive 429 / 5xx poll failures tolerated before failing browser sign-in. */
        const val BROWSER_POLL_MAX_429 = 3
        const val BROWSER_POLL_MAX_5XX = 5

        private val CHINA_PHONE_PREFIX = Regex("^\\+86\\s*")

        internal fun maskVerifiedPhone(raw: String): String? {
            val digits = raw.trim().replaceFirst(CHINA_PHONE_PREFIX, "").filter { it in '0'..'9' }
            if (digits.isEmpty()) return null
            return if (digits.length >= 7) {
                "+86 ${digits.take(3)}****${digits.takeLast(4)}"
            } else {
                "+86 $digits"
            }
        }
    }
}

private fun hashWorkspaceNamespace(origin: String, scope: String): String =
    MessageDigest.getInstance("SHA-256")
        .digest("$origin\n$scope".toByteArray())
        .take(16)
        .joinToString("") { "%02x".format(it) }

internal fun workspaceNamespace(connection: StoredConnection): String {
    val scope = "${connection.account}\n${connection.sessionId}\n${connection.publicCoreId}\n${connection.storageEpoch}"
    return hashWorkspaceNamespace(connection.origin, scope)
}

internal fun workspaceCleanupNamespaces(connection: StoredConnection): List<String> {
    if (connection.origin.isBlank()) return emptyList()
    return linkedSetOf<String>().apply {
        add(workspaceNamespace(connection))
        // Also purge legacy pre-epoch namespace formats (account/sessionId/coreId and blank account).
        val legacyScope = connection.account.ifBlank { connection.sessionId }.ifBlank { connection.publicCoreId }
        add(hashWorkspaceNamespace(connection.origin, legacyScope))
        add(hashWorkspaceNamespace(connection.origin, ""))
        if (connection.publicCoreId.isNotBlank()) {
            add(hashWorkspaceNamespace(connection.origin, connection.publicCoreId))
        }
    }.toList()
}

internal fun workspaceWebOrigin(namespace: String): String = "https://$namespace.nexbot.invalid"
