package com.nexorai.nexbot.ui

import android.Manifest
import android.annotation.SuppressLint
import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ApplicationInfo
import android.content.res.Configuration
import android.graphics.Bitmap
import android.graphics.Rect
import android.net.Uri
import android.os.Build
import android.os.PersistableBundle
import android.os.SystemClock
import android.provider.Settings
import android.util.Base64
import android.util.Log
import android.view.ActionMode
import android.view.Menu
import android.view.MenuItem
import android.view.View
import android.view.ViewGroup
import android.view.ViewTreeObserver
import android.view.WindowManager
import android.webkit.PermissionRequest
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebMessage
import android.webkit.WebMessagePort
import android.webkit.ValueCallback
import android.webkit.WebChromeClient
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.FrameLayout
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.app.ActivityCompat
import androidx.core.content.FileProvider
import androidx.core.view.WindowCompat
import androidx.compose.foundation.background
import com.nexorai.nexbot.R
import com.nexorai.nexbot.notifications.NotificationRules
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.exclude
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.imeAnimationTarget
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.union
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.nexorai.nexbot.CrashLog
import com.nexorai.nexbot.NexBotApp
import com.nexorai.nexbot.core.CliStreamRelay
import com.nexorai.nexbot.core.CoreException
import com.nexorai.nexbot.core.LiveFrame
import com.nexorai.nexbot.core.WorkspaceTransport
import com.nexorai.nexbot.phone.PhoneAppPickerDialog
import com.nexorai.nexbot.sync.Repository
import com.nexorai.nexbot.sync.workspaceNamespace
import com.nexorai.nexbot.sync.workspaceWebOrigin
import com.nexorai.nexbot.update.AppUpdater
import kotlin.coroutines.resume
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.io.IOException
import java.io.OutputStream
import java.io.ByteArrayInputStream
import java.security.MessageDigest
import java.util.UUID

@OptIn(ExperimentalLayoutApi::class)
@SuppressLint("SetJavaScriptEnabled")
@Composable
fun WorkspaceScreen(state: Repository.UiState, repository: Repository) {
    val context = LocalContext.current
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    val connection = requireNotNull(state.connection)
    // Separate persistent web preferences for every account/server, with no credential in the URL.
    val namespace = remember(connection.origin, connection.account, connection.sessionId, connection.publicCoreId, connection.storageEpoch) {
        workspaceNamespace(connection)
    }
    var webGeneration by remember(namespace) { mutableStateOf(0) }
    var lastRecoveryAt by remember(namespace) { mutableStateOf(-2_000L) }
    var renderFailed by remember(namespace) { mutableStateOf(false) }
    val workspace = remember(namespace, webGeneration) {
        AndroidWorkspace(
            context = context,
            repository = repository,
            origin = workspaceWebOrigin(namespace),
            coreOrigin = connection.origin,
            sessionId = connection.sessionId,
            storageEpoch = connection.storageEpoch,
            onRenderGone = { didCrash, priority ->
                CrashLog.record(context.applicationContext, "webview-render-gone", "didCrash=$didCrash priority=$priority")
                val now = SystemClock.elapsedRealtime()
                if (now - lastRecoveryAt < 2_000L) {
                    renderFailed = true
                } else {
                    lastRecoveryAt = now
                    renderFailed = false
                    webGeneration += 1
                }
            },
        )
    }
    val phoneAccess = remember(context) { (context.applicationContext as NexBotApp).phoneAccess }
    val phonePicker by phoneAccess.picker.collectAsStateWithLifecycle()
    val stage = LocalDuoStage.current
    if (stage != null && stage.handingOff) {
        var viewport by remember(workspace) { mutableStateOf(androidx.compose.ui.unit.IntSize.Zero) }
        DisposableEffect(workspace) {
            val listener = View.OnLayoutChangeListener { _, l, t, r, b, _, _, _, _ ->
                viewport = androidx.compose.ui.unit.IntSize(r - l, b - t)
            }
            workspace.web.addOnLayoutChangeListener(listener)
            onDispose { workspace.web.removeOnLayoutChangeListener(listener) }
        }
        // The nickname field may summon the IME while the native cover is fading.
        LaunchedEffect(workspace, renderFailed, viewport) {
            if (stage.landing?.nickname != false) {
                val frame = if (renderFailed) DuoLanding() else workspace.web.firstDuoFrame(workspaceWebOrigin(namespace))
                stage.landing = frame.copy(dark = workspace.darkTheme)
            }
        }
    }
    val picker = rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris ->
        workspace.finishFileChooser(uris)
    }
    val imageChooser = rememberLauncherForActivityResult(ActivityResultContracts.PickMultipleVisualMedia(5)) { uris ->
        workspace.finishFileChooser(uris)
    }
    val galleryPicker = rememberLauncherForActivityResult(ActivityResultContracts.PickMultipleVisualMedia(5)) { uris ->
        workspace.finishGalleryPicker(uris)
    }
    val photoPermissions = rememberLauncherForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) {
        workspace.photoPermissionResult()
    }
    val cameraPermission = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        workspace.cameraPermissionResult(granted)
    }
    val takePicture = rememberLauncherForActivityResult(ActivityResultContracts.TakePicture()) { saved ->
        workspace.finishCameraCapture(saved)
    }
    val saver = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument("application/octet-stream")) { uri -> workspace.finishSave(uri) }
    val microphone = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        workspace.microphonePermissionResult(granted)
    }
    workspace.requestMicrophone = { microphone.launch(Manifest.permission.RECORD_AUDIO) }
    workspace.pickFiles = { picker.launch(arrayOf("*/*")) }
    workspace.pickImageFiles = { imageChooser.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly)) }
    workspace.launchGalleryPicker = { galleryPicker.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly)) }
    workspace.requestPhotoPermissions = { perms -> photoPermissions.launch(perms) }
    workspace.requestCameraPermission = { cameraPermission.launch(Manifest.permission.CAMERA) }
    workspace.launchCamera = { uri -> takePicture.launch(uri) }
    workspace.chooseSave = { saver.launch(it) }
    BackHandler {
        if (!renderFailed && !workspace.exitFullscreen()) {
            workspace.web.evaluateJavascript("window.dispatchEvent(new Event('nex-android-back'))", null)
        }
    }
    LaunchedEffect(state.pendingNavigation) {
        state.pendingNavigation?.let { workspace.navigate(it) }
    }
    DisposableEffect(workspace, lifecycle) {
        val unregisterWorkspace = repository.registerActiveWorkspace(workspace::teardownForCleanup)
        val unregisterBridgeHooks = repository.registerBridgeStreamHooks(
            onBeforeRefresh = workspace::pauseStreamsForRefresh,
            onAfterRefresh = workspace::resumeStreamsAfterRefresh,
        )
        val observer = LifecycleEventObserver { _, event ->
            when (event) {
                Lifecycle.Event.ON_START -> workspace.resume()
                Lifecycle.Event.ON_STOP -> workspace.pause()
                else -> Unit
            }
        }
        lifecycle.addObserver(observer)
        // Back in front: an expired sensitive copy can be checked now that the clipboard is readable.
        val focusTree = (context as? ComponentActivity)?.window?.decorView?.viewTreeObserver
        val focus = ViewTreeObserver.OnWindowFocusChangeListener { hasFocus ->
            if (hasFocus) SensitiveClipboardCleaner.check(context.applicationContext, focused = true)
        }
        focusTree?.addOnWindowFocusChangeListener(focus)
        onDispose {
            unregisterBridgeHooks()
            unregisterWorkspace()
            lifecycle.removeObserver(observer)
            if (focusTree?.isAlive == true) focusTree.removeOnWindowFocusChangeListener(focus)
            phoneAccess.dismissPicker()
            workspace.close()
        }
    }
    // Use imeAnimationTarget instead of per-frame animated ime insets: resizing a Chromium WebView
    // on every frame of the keyboard slide animation causes severe layout lag and visual jitter.
    val steadyInsets = WindowInsets.safeDrawing.exclude(WindowInsets.ime).union(WindowInsets.imeAnimationTarget)
    val imeVisible = WindowInsets.ime.getBottom(LocalDensity.current) > 0
    var wasImeVisible by remember(workspace) { mutableStateOf(false) }
    LaunchedEffect(imeVisible, renderFailed, workspace) {
        if (wasImeVisible && !imeVisible && !renderFailed) {
            workspace.blurFocusedInputOnImeHide()
        }
        wasImeVisible = imeVisible
    }
    if (renderFailed) {
        NexTheme(darkTheme = workspace.darkTheme) {
            Column(
                modifier = Modifier.fillMaxSize().background(workspace.canvasColor).windowInsetsPadding(steadyInsets).padding(24.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp, Alignment.CenterVertically),
                horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                Text("页面已停止响应", style = MaterialTheme.typography.bodyLarge, color = MaterialTheme.colorScheme.onSurface)
                NexButton("重新加载", onClick = {
                    lastRecoveryAt = SystemClock.elapsedRealtime()
                    renderFailed = false
                    webGeneration += 1
                })
            }
        }
    } else {
        key(workspace) {
            AndroidView(
                factory = { workspace.web },
                modifier = Modifier.fillMaxSize().background(workspace.canvasColor).windowInsetsPadding(steadyInsets),
            )
        }
    }
    val activePicker = phonePicker
    if (activePicker != null) {
        val activity = context as? ComponentActivity
        NexTheme(darkTheme = workspace.darkTheme) {
            PhoneAppPickerDialog(
                request = activePicker,
                onDismiss = phoneAccess::dismissPicker,
                onRevoke = { phoneAccess.revokeFromPicker(activePicker.owner) },
                onConfirm = { selected ->
                    if (activity != null) phoneAccess.submitPicker(activity, activePicker.owner, selected)
                    else phoneAccess.dismissPicker()
                },
            )
        }
    }
}

/** Keep the workspace at its layout scale. Content viewers handle their own zoom. */
internal fun WebSettings.lockWorkspaceZoom() {
    setSupportZoom(false)
    builtInZoomControls = false
    displayZoomControls = false
}

/** Keep Chromium's selection and drag handles while the message supplies its own menu. */
internal class WorkspaceWebView(context: Context) : WebView(context) {
    private var floatingMode: ActionMode? = null
    var messageMenuVisible = false
        set(value) {
            if (field == value) return
            field = value
            floatingMode?.invalidateContentRect()
        }

    override fun startActionMode(callback: ActionMode.Callback, type: Int): ActionMode? {
        if (type != ActionMode.TYPE_FLOATING) return super.startActionMode(callback, type)
        val wrapped = object : ActionMode.Callback2() {
            override fun onCreateActionMode(mode: ActionMode, menu: Menu) = callback.onCreateActionMode(mode, menu)
            override fun onPrepareActionMode(mode: ActionMode, menu: Menu) = callback.onPrepareActionMode(mode, menu)
            override fun onActionItemClicked(mode: ActionMode, item: MenuItem) = callback.onActionItemClicked(mode, item)
            override fun onDestroyActionMode(mode: ActionMode) {
                if (floatingMode === mode) floatingMode = null
                callback.onDestroyActionMode(mode)
            }

            override fun onGetContentRect(mode: ActionMode, view: View, outRect: Rect) {
                if (messageMenuVisible) {
                    // Android hides a floating toolbar whose anchor is outside the window.
                    // Finishing the mode here would also clear the WebView selection.
                    val y = -view.rootView.height - 2
                    outRect.set(0, y, 1, y + 1)
                } else if (callback is ActionMode.Callback2) {
                    callback.onGetContentRect(mode, view, outRect)
                } else {
                    super.onGetContentRect(mode, view, outRect)
                }
            }
        }
        return super.startActionMode(wrapped, type)?.also { mode ->
            floatingMode = mode
            // The WebView may start selection just before the page renders its menu.
            if (!messageMenuVisible && !onCheckIsTextEditor()) mode.hide(100L)
        }
    }
}

/** Only bundled assets are loaded in this WebView. Remote pages open in the browser. */
@SuppressLint("SetJavaScriptEnabled")
internal class AndroidWorkspace(
    private val context: Context,
    private val repository: Repository,
    private val origin: String,
    private val coreOrigin: String,
    private val sessionId: String,
    private val storageEpoch: Long,
    private val onRenderGone: (didCrash: Boolean, priority: Int) -> Unit = { _, _ -> },
) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate + CrashLog.handler(context, "workspace"))
    private val storageGeneration = repository.currentWorkspaceStorageGeneration()
    private val transport = repository.workspaceTransport()
    private val imageDir = File(context.cacheDir, "cli-images/${Uri.parse(origin).host}")
    private val diskWriteLock = Any()
    private var activeDiskWrites = 0
    private var diskWritesDrained: CompletableDeferred<Unit>? = null
    @Volatile private var webDestroyed = false
    private val streamLock = Any()
    private val subscriptions = mutableMapOf<String, String>()
    private val streams = mutableMapOf<String, Job>()
    private class BridgeStreamRevoked : Exception()
    @Volatile private var explicitExitRequested = false
    @Volatile private var confirmedInvalidatedGeneration: Long? = null
    // Agent mode socket. The page owns reconnecting (see CliStreamRelay); this only
    // relays frames and ends every socket when the screen stops, so none outlives it.
    private val cliStream = repository.workspaceCliStream(object : CliStreamRelay.Sink {
        override fun opened(id: String) = relayStreamEvent(id, "open")
        override fun text(id: String, text: String) = relayStreamEvent(id, "text", text)
        override fun binary(id: String, base64: String) = relayStreamEvent(id, "binary", base64)
        override fun closed(id: String, code: Int) = relayStreamEvent(id, "close", code.toString())
    })
    private var active = true
    @Volatile private var closed = false
    private var loaded = false
    private var pageReady = false
    @Volatile private var pageNeedsPort = true
    @Volatile private var pageGeneration = 0L
    @Volatile private var bridgePort: WebMessagePort? = null
    private var recoveryPort: WebMessagePort? = null
    private var reattachJob: Job? = null
    private var reattachAttempts = 0
    private data class OutboundFrame(val kind: String, val id: String, val type: String, val data: String, val estimatedBytes: Int)
    private data class AssetGeneration(val coreId: String, val workspaceId: String, val bootId: String, val privacyEpoch: Long)
    private data class PendingAction(val generation: Long, val port: WebMessagePort, val id: String)
    private data class PendingFileChooser(val generation: Long, val port: WebMessagePort, val callback: ValueCallback<Array<Uri>>)
    private data class PendingGalleryPick(val generation: Long, val port: WebMessagePort, val id: String, val maxCount: Int, val original: Boolean)
    private data class PendingCameraCapture(val generation: Long, val port: WebMessagePort, val id: String, val original: Boolean, var file: File? = null)
    private data class PauseFlush(val generation: Long, val port: WebMessagePort?, val batches: List<List<OutboundFrame>>, val jobToCancel: Job?)
    private val frameLock = Any()
    private val pendingFrames = ArrayDeque<OutboundFrame>()
    private var pendingBytes = 0L
    private var inFlightBatch: List<OutboundFrame>? = null
    private var deferFrameFlush = false
    private var flushToken = 0L
    private var flushScheduled = false
    private var flushImmediate = false
    private var flushDraining = false
    private var frameFlushJob: Job? = null
    private data class Save(val generation: Long, val port: WebMessagePort, val id: String, val write: (OutputStream) -> Unit, val discard: () -> Unit = {})
    private var preparingDownload = false
    private var save: Save? = null
    private var fullscreenView: View? = null
    private var fullscreenCallback: WebChromeClient.CustomViewCallback? = null
    private var pendingFileChooser: PendingFileChooser? = null
    var requestMicrophone: () -> Unit = {}
    private var microphoneRequest: PermissionRequest? = null
    private var pendingGrantedMicrophone = false
    private var microphonePromptInFlight = false
    private var microphonePromptRecoveryJob: Job? = null
    private var microphoneRationaleBefore = false
    private val microphoneActions = mutableListOf<PendingAction>()
    var pickFiles: () -> Unit = {}
    var pickImageFiles: () -> Unit = {}
    var launchGalleryPicker: () -> Unit = {}
    var requestPhotoPermissions: (Array<String>) -> Unit = {}
    var requestCameraPermission: () -> Unit = {}
    var launchCamera: (Uri) -> Unit = {}
    var chooseSave: (String) -> Unit = {}
    private var photoPermissionPromptInFlight = false
    private var photoPermissionRecoveryJob: Job? = null
    private val photoPermissionActions = mutableListOf<PendingAction>()
    private var pendingGalleryPick: PendingGalleryPick? = null
    private var pendingCameraCapture: PendingCameraCapture? = null
    private var cameraPermissionPromptInFlight = false
    private var cameraRationaleBefore = false
    private val updater = AppUpdater(context, coreOrigin) { state ->
        if (!closed) web.evaluateJavascript("window.dispatchEvent(new CustomEvent('nex-android-update',{detail:$state}))", null)
    }

    private fun systemDark(): Boolean =
        (context.resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) == Configuration.UI_MODE_NIGHT_YES

    var darkTheme by mutableStateOf(systemDark())
        private set

    var canvasColor by mutableStateOf(if (systemDark()) Color(0xFF161618) else Color(0xFFFFFFFF))
        private set

    val web: WorkspaceWebView = WorkspaceWebView(context).apply {
        setBackgroundColor(workspaceCanvasColor(systemDark()))
        settings.lockWorkspaceZoom()
        settings.javaScriptEnabled = true
        settings.domStorageEnabled = true
        settings.allowFileAccess = false
        settings.allowContentAccess = true // Android's user-selected document handles.
        settings.mixedContentMode = WebSettings.MIXED_CONTENT_NEVER_ALLOW
        settings.mediaPlaybackRequiresUserGesture = false
        settings.setSupportMultipleWindows(false)
        if ((context.applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE) != 0) WebView.setWebContentsDebuggingEnabled(true)
        webChromeClient = object : WebChromeClient() {
            override fun onPermissionRequest(request: PermissionRequest) {
                if (!eligibleMicrophoneRequest(request)) { request.deny(); return }
                if (context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) {
                    request.grant(arrayOf(PermissionRequest.RESOURCE_AUDIO_CAPTURE))
                    return
                }
                microphoneRequest?.deny()
                microphoneRequest = request
                pendingGrantedMicrophone = false
                if (!microphonePromptInFlight) launchMicrophonePrompt()
            }
            override fun onPermissionRequestCanceled(request: PermissionRequest) {
                if (microphoneRequest === request) {
                    microphoneRequest = null
                    pendingGrantedMicrophone = false
                }
            }

            override fun onShowCustomView(view: View?, callback: CustomViewCallback?) {
                if (view == null) { callback?.onCustomViewHidden(); return }
                exitFullscreen()
                val decor = (context as? ComponentActivity)?.window?.decorView as? FrameLayout
                if (decor == null) { callback?.onCustomViewHidden(); return }
                fullscreenView = view
                fullscreenCallback = callback
                decor.addView(view, FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
            }
            override fun onHideCustomView() {
                exitFullscreen()
            }
            override fun onShowFileChooser(view: WebView?, callback: ValueCallback<Array<Uri>>, params: FileChooserParams?): Boolean {
                discardFileChooser()
                val (generation, port) = synchronized(frameLock) { pageGeneration to bridgePort }
                if (closed || !isCurrentGeneration(generation) || port == null) {
                    callback.onReceiveValue(null)
                    return true
                }
                pendingFileChooser = PendingFileChooser(generation, port, callback)
                val acceptTypes = params?.acceptTypes?.filter { it.isNotBlank() }.orEmpty()
                val imageOnly = acceptTypes.isNotEmpty() && acceptTypes.all { it.startsWith("image/", ignoreCase = true) }
                try {
                    if (imageOnly) pickImageFiles() else pickFiles()
                } catch (_: Exception) {
                    discardFileChooser()
                    Toast.makeText(context, "无法打开文件选择器", Toast.LENGTH_SHORT).show()
                }
                return true
            }
        }
        webViewClient = object : WebViewClient() {
            override fun shouldOverrideUrlLoading(view: WebView?, request: WebResourceRequest): Boolean {
                if (!request.isForMainFrame && (request.url.toString() == "$origin/html-preview.html" || request.url.toString().startsWith("data:text/html;base64,"))) return false
                // NexAgent page previews navigate inside their own sandboxed frame
                if (!request.isForMainFrame && request.url.scheme == "https" && "https://${request.url.encodedAuthority}" == origin &&
                    WorkspaceTransport.isCliSite(request.url.encodedPath.orEmpty())) return false
                if (request.isForMainFrame && request.hasGesture()) runCatching { external(request.url.toString()) }
                    .onFailure { Toast.makeText(context, "无法打开链接", Toast.LENGTH_SHORT).show() }
                return true
            }
            override fun shouldInterceptRequest(view: WebView?, request: WebResourceRequest): WebResourceResponse? {
                val uri = request.url
                // data: and blob: contain only local inline bytes (e.g. composer image/video drafts).
                if (uri.scheme == "data" || uri.scheme == "blob") return null
                val path = uri.path.orEmpty()
                if (request.method == "GET" && uri.scheme == "https" && "https://${uri.encodedAuthority}" == origin &&
                    path == PhotoTrayBridge.THUMB_ROUTE) {
                    val mediaId = uri.getQueryParameter("id")?.toLongOrNull()
                        ?: return response(400, "text/plain", ByteArrayInputStream(ByteArray(0)))
                    val bytes = PhotoTrayBridge.loadThumbnailBytes(context, mediaId)
                        ?: return response(404, "text/plain", ByteArrayInputStream(ByteArray(0)))
                    return response(200, "image/jpeg", ByteArrayInputStream(bytes), cacheControl = "private, max-age=600", encoding = null)
                }
                val rangeHeader = request.requestHeaders?.entries?.firstOrNull { it.key.equals("Range", ignoreCase = true) }?.value
                // Compact image previews stay on the fast local disk cache path.
                if (request.method == "GET" && uri.scheme == "https" && "https://${uri.encodedAuthority}" == origin &&
                    WorkspaceTransport.isCompactAttachment(path, uri.query)) {
                    return try {
                        val reply = withTrackedDiskWrite { cachedImage(path) }
                            ?: return response(404, "text/plain", ByteArrayInputStream(ByteArray(0)))
                        response(reply.status, reply.contentType, ByteArrayInputStream(reply.body))
                    } catch (_: Exception) { response(404, "text/plain", ByteArrayInputStream(ByteArray(0))) }
                }
                // NexAgent media: images hit the disk cache, videos stream with Range/206 support.
                if (request.method == "GET" && uri.scheme == "https" && "https://${uri.encodedAuthority}" == origin &&
                    WorkspaceTransport.isCliImagePreview(path, uri.query)) {
                    return try {
                        if (rangeHeader.isNullOrBlank()) {
                            withTrackedDiskWrite { transport.cachedImageOnly(path, imageDir) }?.let { cached ->
                                return response(cached.status, cached.contentType, ByteArrayInputStream(cached.body))
                            }
                        }
                        val fullPath = path + uri.encodedQuery?.let { "?$it" }.orEmpty()
                        val media = transport.streamMedia(fullPath, rangeHeader)
                        val mime = media.contentType.substringBefore(';').trim()
                        if (media.status == 416) {
                            media.stream.close()
                            mediaResponse(416, "text/plain", media.headers, ByteArrayInputStream(ByteArray(0)))
                        } else if ((media.status == 200 || media.status == 206) && mime.startsWith("video/")) {
                            mediaResponse(media.status, mime, media.headers, media.stream)
                        } else if (media.status == 200 && mime.startsWith("image/")) {
                            val bytes = media.stream.use { it.readBytes() }
                            withTrackedDiskWrite {
                                transport.saveCachedImage(path, imageDir, mime, bytes, storageGeneration)
                            }
                            response(200, mime, ByteArrayInputStream(bytes))
                        } else {
                            media.stream.close()
                            response(404, "text/plain", ByteArrayInputStream(ByteArray(0)))
                        }
                    } catch (_: Exception) { response(404, "text/plain", ByteArrayInputStream(ByteArray(0))) }
                }
                if (request.method == "GET" && uri.scheme == "https" && "https://${uri.host}" == origin &&
                    WorkspaceTransport.isAttachmentPreview(path, uri.query)) {
                    return try {
                        val fullPath = path + uri.encodedQuery?.let { "?$it" }.orEmpty()
                        val media = transport.streamMedia(fullPath, rangeHeader)
                        val mime = media.contentType.substringBefore(';').trim()
                        if (media.status == 416) {
                            media.stream.close()
                            mediaResponse(416, "text/plain", media.headers, ByteArrayInputStream(ByteArray(0)))
                        } else if ((media.status == 200 || media.status == 206) && (mime.startsWith("image/") || mime.startsWith("video/"))) {
                            mediaResponse(media.status, mime, media.headers, media.stream)
                        } else {
                            media.stream.close()
                            response(404, "text/plain", ByteArrayInputStream(ByteArray(0)))
                        }
                    } catch (_: Exception) { response(404, "text/plain", ByteArrayInputStream(ByteArray(0))) }
                }
                if (request.method == "GET" && uri.scheme == "https" && "https://${uri.host}" == origin &&
                    WorkspaceTransport.isGroupAvatar(path, uri.query)) {
                    return try {
                        val reply = transport.request(path + uri.encodedQuery?.let { "?$it" }.orEmpty(), "GET", "")
                        val mime = reply.contentType.substringBefore(';').trim()
                        if (reply.status == 200 && mime.startsWith("image/")) response(200, mime, ByteArrayInputStream(reply.body))
                        else response(404, "text/plain", ByteArrayInputStream(ByteArray(0)))
                    } catch (_: Exception) { response(404, "text/plain", ByteArrayInputStream(ByteArray(0))) }
                }
                if (request.method == "GET" && uri.scheme == "https" && "https://${uri.host}" == origin &&
                    WorkspaceTransport.isBotAvatar(path)) {
                    return try {
                        val reply = withTrackedDiskWrite { transport.botAvatar(path, imageDir) }
                            ?: return response(404, "text/plain", ByteArrayInputStream(ByteArray(0)))
                        val mime = reply.contentType.substringBefore(';').trim()
                        if (reply.status == 200 && mime.startsWith("image/")) response(200, mime, ByteArrayInputStream(reply.body))
                        else response(404, "text/plain", ByteArrayInputStream(ByteArray(0)))
                    } catch (_: Exception) { response(404, "text/plain", ByteArrayInputStream(ByteArray(0))) }
                }
                // NexAgent file viewer bytes and sandboxed page previews keep Core's headers (CSP sandbox, CORS).
                if (request.method == "GET" && uri.scheme == "https" && "https://${uri.encodedAuthority}" == origin &&
                    (WorkspaceTransport.isCliSite(uri.encodedPath.orEmpty()) || WorkspaceTransport.isFileRaw(path))) {
                    return try {
                        val file = transport.streamFile(uri.encodedPath.orEmpty() + uri.encodedQuery?.let { "?$it" }.orEmpty())
                        val mime = file.contentType.substringBefore(';').trim().ifEmpty { "application/octet-stream" }
                        val charset = file.contentType.substringAfter("charset=", "").trim().ifEmpty { null }
                        WebResourceResponse(mime, charset, file.status, if (file.status == 200) "OK" else "Error", file.headers, file.stream)
                    } catch (_: Exception) { response(404, "text/plain", ByteArrayInputStream(ByteArray(0))) }
                }
                // A page preview's CDN scripts, styles, fonts and images. The app's own pages forbid
                // other hosts in their CSP, so only a page preview (which allows https) loads these.
                if (request.method == "GET" && uri.scheme == "https" && "https://${uri.encodedAuthority}" != origin && !request.isForMainFrame) return null
                if (uri.scheme != "https" || "https://${uri.host}" != origin || request.method != "GET" ||
                    path.contains("..") || path.contains('\\') || !(path == "/" || path == "/index.html" || path == "/html-preview.html" || path == "/feishu-logo.png" || path.startsWith("/assets/") || (path.startsWith("/brand/") && path.endsWith(".webp")) || (path.startsWith("/companions/plush/") && path.endsWith(".webp")))) {
                    return response(403, "text/plain", ByteArrayInputStream(ByteArray(0)))
                }
                return try {
                    val asset = if (path == "/") "index.html" else path.removePrefix("/")
                    if (request.isForMainFrame && asset == "index.html") pageNeedsPort = true
                    val mime = when (asset.substringAfterLast('.')) {
                        "html" -> "text/html"; "js", "mjs" -> "application/javascript"; "css" -> "text/css"
                        "svg" -> "image/svg+xml"; "png" -> "image/png"; "webp" -> "image/webp"; else -> "application/octet-stream"
                    }
                    val cacheControl = when {
                        path.startsWith("/assets/") -> "private, max-age=31536000, immutable"
                        path.startsWith("/companions/") || path.startsWith("/brand/") || path == "/feishu-logo.png" -> "private, max-age=86400"
                        else -> "no-store"
                    }
                    val encoding = if (mime.startsWith("text/") || mime == "application/javascript" || mime == "image/svg+xml") "UTF-8" else null
                    response(200, mime, context.assets.open("workspace/$asset"), path == "/html-preview.html", cacheControl, encoding)
                } catch (_: Exception) { response(404, "text/plain", ByteArrayInputStream(ByteArray(0))) }
            }
            override fun onPageStarted(view: WebView?, url: String?, favicon: Bitmap?) {
                if (isEligibleWorkspaceUrl(url, origin)) {
                    loaded = false
                    pageReady = false
                    pageNeedsPort = true
                    cancelBridgeReattach(resetAttempts = true)
                    val (_, previousPort, flushJob) = resetBridgeFrames(advanceGeneration = true)
                    flushJob?.cancel()
                    clearPageSessionState()
                    runCatching { previousPort?.close() }
                }
            }
            override fun onPageFinished(view: WebView?, url: String?) {
                if (closed || url != "$origin/index.html" || view == null) return
                // Ignore duplicate onPageFinished callbacks for the same loaded document.
                if (!pageNeedsPort && bridgePort != null) return
                loaded = true
                if (!attachBridgePort(view, resetAttempts = true) && active) {
                    scheduleBridgeReattach()
                }
            }
            override fun onRenderProcessGone(view: WebView?, detail: RenderProcessGoneDetail?): Boolean {
                if (closed) return true
                onRenderGone(detail?.didCrash() ?: false, detail?.rendererPriorityAtExit() ?: -1)
                return true
            }
        }
        loadUrl("$origin/index.html")
    }
    init { updater.start(scope) }

    private fun response(
        code: Int,
        mime: String,
        stream: java.io.InputStream,
        preview: Boolean = false,
        cacheControl: String = "no-store",
        encoding: String? = "UTF-8",
    ) = WebResourceResponse(mime, encoding, code, if (code == 200) "OK" else "Blocked", mapOf(
        "Cache-Control" to cacheControl, "X-Content-Type-Options" to "nosniff",
        "Content-Security-Policy" to if (preview) "sandbox allow-scripts" else "default-src 'self'; script-src 'self' $THEME_BOOT_CSP_HASH; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; media-src 'self' data: blob:; connect-src 'none'; frame-src 'self'; object-src 'none'; base-uri 'none'; form-action 'none'",
    ), stream)

    private fun mediaResponse(code: Int, mime: String, headers: Map<String, String>, stream: java.io.InputStream): WebResourceResponse {
        val reason = when (code) {
            200 -> "OK"
            206 -> "Partial Content"
            416 -> "Range Not Satisfiable"
            else -> "Error"
        }
        return WebResourceResponse(mime, null, code, reason, headers, stream)
    }

    fun exitFullscreen(): Boolean {
        val view = fullscreenView ?: return false
        val callback = fullscreenCallback
        fullscreenView = null
        fullscreenCallback = null
        ((context as? ComponentActivity)?.window?.decorView as? FrameLayout)?.removeView(view)
        callback?.onCustomViewHidden()
        return true
    }

    private fun isCurrentGeneration(generation: Long): Boolean = generation != 0L && generation == pageGeneration

    private fun isActivePort(generation: Long, port: WebMessagePort): Boolean = synchronized(frameLock) {
        !closed && isCurrentGeneration(generation) && bridgePort === port
    }

    private fun discardFileChooser() {
        pendingFileChooser?.callback?.onReceiveValue(null)
        pendingFileChooser = null
    }

    fun finishFileChooser(uris: List<Uri>) {
        val current = pendingFileChooser ?: return
        pendingFileChooser = null
        val valid = isActivePort(current.generation, current.port)
        current.callback.onReceiveValue(if (valid) uris.takeIf { it.isNotEmpty() }?.toTypedArray() else null)
    }

    private fun discardSave() {
        save?.discard()
        save = null
    }

    private fun clearPageSessionState() {
        web.messageMenuVisible = false
        runCatching { recoveryPort?.close() }
        recoveryPort = null
        val jobsToCancel = synchronized(streamLock) {
            subscriptions.clear()
            streams.values.toList().also { streams.clear() }
        }
        jobsToCancel.forEach { it.cancel() }
        explicitExitRequested = false
        confirmedInvalidatedGeneration = null
        pageReady = false
        microphoneActions.clear()
        photoPermissionActions.clear()
        pendingGalleryPick = null
        pendingCameraCapture?.file?.let { runCatching { it.delete() } }
        pendingCameraCapture = null
        discardFileChooser()
        discardSave()
        cliStream.closeAll(CliStreamRelay.CLOSE_GOING_AWAY, report = false) // the new page/port knows none of the old ids
    }

    private fun cancelBridgeReattach(resetAttempts: Boolean = false) {
        reattachJob?.cancel()
        reattachJob = null
        if (resetAttempts) reattachAttempts = 0
    }

    private fun attachBridgePort(view: WebView, resetAttempts: Boolean = false): Boolean {
        if (closed) return false
        if (resetAttempts) cancelBridgeReattach(resetAttempts = true)
        pageNeedsPort = false
        val channel = try {
            view.createWebMessageChannel()
        } catch (failure: Exception) {
            Log.w(WORKSPACE_LOG_TAG, "Failed to create workspace message channel", failure)
            val (_, previousPort, previousFlushJob) = resetBridgeFrames(advanceGeneration = true, newPort = null)
            previousFlushJob?.cancel()
            pageNeedsPort = true
            clearPageSessionState()
            previousPort?.let { runCatching { it.close() } }
            return false
        }
        val hostPort = channel[0]
        val (generation, previousPort, previousFlushJob) = resetBridgeFrames(advanceGeneration = true, newPort = hostPort)
        previousFlushJob?.cancel()
        previousPort?.let { runCatching { it.close() } }
        clearPageSessionState()
        hostPort.setWebMessageCallback(object : WebMessagePort.WebMessageCallback() {
            override fun onMessage(port: WebMessagePort, message: WebMessage) {
                if (!isActivePort(generation, port)) return
                reattachAttempts = 0
                try {
                    val data = JSONObject(message.data ?: return)
                    val args = data.getJSONArray("args")
                    val method = data.getString("method")
                    when (method) {
                        "messageMenu" -> web.messageMenuVisible = args.optString(0) == "1"
                        "request" -> request(generation, port, args.getString(0), args.getString(1), args.getString(2), args.getString(3))
                        "action" -> action(generation, port, args.getString(0), args.getString(1), args.getString(2))
                        "subscribe" -> subscribe(generation, args.getString(0), args.optString(1))
                        "unsubscribe" -> unsubscribe(generation, args.getString(0))
                        else -> dispatchCliStream(generation, method, List(args.length()) { args.getString(it) })
                    }
                } catch (_: Exception) { /* Ignore malformed bridge messages. */ }
            }
        })
        var recoveryPeer: WebMessagePort? = null
        try {
            // The page may observe a broken data port before the native side does.
            val recovery = view.createWebMessageChannel()
            recoveryPort = recovery[0]
            recoveryPeer = recovery[1]
            recovery[0].setWebMessageCallback(object : WebMessagePort.WebMessageCallback() {
                override fun onMessage(port: WebMessagePort, message: WebMessage) {
                    if (port === recoveryPort && message.data == "reattach") handleBrokenPort(generation, hostPort)
                }
            })
            view.postWebMessage(WebMessage("nex-workspace-port", arrayOf(channel[1], recovery[1])), Uri.parse(origin))
        } catch (failure: Exception) {
            Log.w(WORKSPACE_LOG_TAG, "Failed to transfer workspace message port (gen=$generation)", failure)
            runCatching { channel[1].close() }
            runCatching { recoveryPeer?.close() }
            handleBrokenPort(generation, hostPort, scheduleRecovery = false)
            return false
        }
        return true
    }

    private fun scheduleBridgeReattach() {
        if (closed || !active || !loaded || bridgePort != null) return
        if (reattachJob?.isActive == true) return
        val expectedGeneration = pageGeneration
        val attempt = (reattachAttempts + 1).coerceAtMost(BRIDGE_REATTACH_BACKOFF_STEPS)
        reattachAttempts = attempt
        val backoffMs = BRIDGE_REATTACH_BASE_DELAY_MS shl (attempt - 1)
        reattachJob = scope.launch {
            delay(backoffMs)
            reattachJob = null
            if (closed || !active || !loaded || bridgePort != null || pageGeneration != expectedGeneration) return@launch
            if (!attachBridgePort(web)) {
                scheduleBridgeReattach()
            }
        }
    }

    private fun resetBridgeFrames(
        advanceGeneration: Boolean = false,
        markClosed: Boolean = false,
        newPort: WebMessagePort? = null,
    ): Triple<Long, WebMessagePort?, Job?> = synchronized(frameLock) {
        if (markClosed) closed = true
        if (advanceGeneration) pageGeneration++
        val previousPort = bridgePort
        bridgePort = newPort
        pendingFrames.clear()
        pendingBytes = 0L
        inFlightBatch = null
        deferFrameFlush = false
        flushToken++
        flushScheduled = false
        flushImmediate = false
        flushDraining = false
        val job = frameFlushJob.also { frameFlushJob = null }
        Triple(pageGeneration, previousPort, job)
    }

    private fun handleBrokenPort(generation: Long, port: WebMessagePort, scheduleRecovery: Boolean = true) {
        val (job, brokenGeneration) = synchronized<Pair<Job?, Long?>>(frameLock) {
            if (closed || !isCurrentGeneration(generation) || bridgePort !== port) return@synchronized null to null
            pageGeneration++
            val nextGeneration = pageGeneration
            bridgePort = null
            pendingFrames.clear()
            pendingBytes = 0L
            inFlightBatch = null
            deferFrameFlush = false
            flushToken++
            flushScheduled = false
            flushImmediate = false
            flushDraining = false
            frameFlushJob.also { frameFlushJob = null } to nextGeneration
        }
        job?.cancel()
        if (brokenGeneration == null) return
        pageNeedsPort = true
        clearPageSessionState()
        runCatching { port.close() }
        if (scheduleRecovery && !closed && active && loaded && isCurrentGeneration(brokenGeneration)) {
            scheduleBridgeReattach()
        }
    }

    private fun postToPage(generation: Long, payload: String, expectedPort: WebMessagePort? = null): Boolean {
        if (closed) return false
        val port = synchronized(frameLock) {
            if (!isCurrentGeneration(generation)) return false
            val current = bridgePort ?: return false
            if (expectedPort != null && current !== expectedPort) return false
            current
        }
        return try {
            port.postMessage(WebMessage(payload))
            true
        } catch (failure: Exception) {
            Log.w(WORKSPACE_LOG_TAG, "Failed to post message to workspace port (gen=$generation)", failure)
            handleBrokenPort(generation, port)
            false
        }
    }

    private fun encodeFrameBatch(batch: List<OutboundFrame>): String {
        val items = JSONArray()
        for (frame in batch) {
            items.put(JSONArray().put(frame.kind).put(frame.id).put(frame.type).put(frame.data))
        }
        return JSONObject().put("k", "b").put("m", items).toString()
    }

    private fun takeBatchLocked(): ArrayList<OutboundFrame> {
        val batch = ArrayList<OutboundFrame>(minOf(pendingFrames.size, FRAME_BATCH_MAX_COUNT))
        var batchBytes = 0
        while (pendingFrames.isNotEmpty() && batch.size < FRAME_BATCH_MAX_COUNT) {
            val next = pendingFrames.first()
            // Always allow a single oversized frame through as its own batch.
            if (batch.isNotEmpty() && batchBytes + next.estimatedBytes > FRAME_BATCH_MAX_BYTES) break
            pendingFrames.removeFirst()
            pendingBytes = (pendingBytes - next.estimatedBytes).coerceAtLeast(0L)
            batchBytes += next.estimatedBytes
            batch.add(next)
        }
        return batch
    }

    /** Single-consumer drain loop: encodes one batch at a time off the main thread to preserve strict FIFO order. */
    private suspend fun drainFrames(generation: Long, token: Long) {
        while (true) {
            val (batch, port) = synchronized(frameLock) {
                if (closed || !isCurrentGeneration(generation) || token != flushToken) return
                val currentPort = bridgePort
                if (currentPort == null || pendingFrames.isEmpty()) {
                    flushDraining = false
                    flushScheduled = false
                    flushImmediate = false
                    frameFlushJob = null
                    return
                }
                flushDraining = true
                val next = takeBatchLocked()
                inFlightBatch = next
                next to currentPort
            }
            val payload = try {
                withContext(Dispatchers.Default) { encodeFrameBatch(batch) }
            } catch (failure: Throwable) {
                synchronized(frameLock) {
                    if (token == flushToken) {
                        inFlightBatch = null
                        flushDraining = false
                        flushScheduled = false
                        flushImmediate = false
                        frameFlushJob = null
                    }
                }
                throw failure
            }
            val stillValid = synchronized(frameLock) {
                if (closed || !isCurrentGeneration(generation) || token != flushToken || bridgePort !== port) {
                    false
                } else {
                    inFlightBatch = null
                    true
                }
            }
            if (!stillValid) return
            if (!postToPage(generation, payload, port)) return
        }
    }

    /** Synchronously flushes before web.onPause() so close frames arrive without encoding huge backlogs on the main thread. */
    private fun flushFramesOnPause() {
        val plan = synchronized(frameLock) {
            deferFrameFlush = false
            flushToken++
            flushScheduled = false
            flushImmediate = false
            flushDraining = false
            val job = frameFlushJob.also { frameFlushJob = null }
            val inFlight = inFlightBatch.also { inFlightBatch = null }
            val currentPort = bridgePort
            if (closed || currentPort == null) {
                pendingFrames.clear()
                pendingBytes = 0L
                return@synchronized PauseFlush(pageGeneration, null, emptyList(), job)
            }
            if (inFlight != null) {
                for (index in inFlight.lastIndex downTo 0) {
                    val frame = inFlight[index]
                    pendingFrames.addFirst(frame)
                    pendingBytes += frame.estimatedBytes
                }
            }
            if (pendingFrames.isEmpty()) {
                return@synchronized PauseFlush(pageGeneration, currentPort, emptyList(), job)
            }
            val batches = ArrayList<List<OutboundFrame>>()
            if (pendingBytes <= FRAME_BATCH_MAX_BYTES) {
                while (pendingFrames.isNotEmpty()) batches.add(takeBatchLocked())
            } else {
                val urgent = ArrayList<OutboundFrame>()
                var urgentBytes = 0
                while (pendingFrames.isNotEmpty()) {
                    val frame = pendingFrames.removeFirst()
                    val isClose = frame.kind == "s" && frame.type == "close"
                    val isSmallControl = frame.kind == "e" && frame.type != "delta" &&
                        frame.estimatedBytes <= 4096 && urgentBytes + frame.estimatedBytes <= FRAME_BATCH_MAX_BYTES
                    if (isClose || isSmallControl) {
                        if (urgent.size >= FRAME_BATCH_MAX_COUNT) {
                            batches.add(ArrayList(urgent))
                            urgent.clear()
                        }
                        urgent.add(frame)
                        urgentBytes += frame.estimatedBytes
                    }
                }
                pendingBytes = 0L
                if (urgent.isNotEmpty()) batches.add(urgent)
            }
            PauseFlush(pageGeneration, currentPort, batches, job)
        }
        plan.jobToCancel?.cancel()
        val port = plan.port ?: return
        for (batch in plan.batches) {
            if (!postToPage(plan.generation, encodeFrameBatch(batch), port)) break
        }
    }

    private fun enqueueFrame(generation: Long, kind: String, id: String, type: String, data: String, immediate: Boolean) {
        var jobToCancel: Job? = null
        var jobToStart: Job? = null
        synchronized(frameLock) {
            if (closed || !isCurrentGeneration(generation) || bridgePort == null) return
            val estimatedBytes = (kind.length + id.length + type.length + data.length) * 2 + 16
            pendingFrames.addLast(OutboundFrame(kind, id, type, data, estimatedBytes))
            pendingBytes += estimatedBytes
            if (deferFrameFlush || flushDraining) return
            val shouldFlushNow = immediate || pendingFrames.size >= FRAME_BATCH_MAX_COUNT || pendingBytes >= FRAME_BATCH_MAX_BYTES
            if (shouldFlushNow) {
                if (flushImmediate) return
                flushToken++
                val token = flushToken
                flushScheduled = true
                flushImmediate = true
                flushDraining = true
                jobToCancel = frameFlushJob
                val job = scope.launch(start = CoroutineStart.LAZY) { drainFrames(generation, token) }
                frameFlushJob = job
                jobToStart = job
            } else if (!flushScheduled) {
                flushToken++
                val token = flushToken
                flushScheduled = true
                flushImmediate = false
                val job = scope.launch(start = CoroutineStart.LAZY) {
                    delay(FRAME_BATCH_WINDOW_MS)
                    drainFrames(generation, token)
                }
                frameFlushJob = job
                jobToStart = job
            }
        }
        jobToCancel?.cancel()
        jobToStart?.start()
    }

    private fun reply(generation: Long, id: String, result: JSONObject, expectedPort: WebMessagePort) {
        if (closed || !isCurrentGeneration(generation)) return
        postToPage(generation, JSONObject().put("k", "r").put("i", id).put("v", result).toString(), expectedPort)
    }
    private fun event(generation: Long, id: String, type: String, data: String = "") {
        enqueueFrame(generation, "e", id, type, data, immediate = type != "delta")
    }
    /** Frames arrive on OkHttp threads; coalesce bursts and post over the WebMessagePort on the main thread. */
    private fun streamEvent(generation: Long, id: String, type: String, data: String = "") {
        enqueueFrame(generation, "s", id, type, data, immediate = type == "open" || type == "close")
    }
    private fun relayStreamEvent(relayId: String, type: String, data: String = "") {
        val parsed = parseCliRelayId(relayId) ?: return
        streamEvent(parsed.first, parsed.second, type, data)
    }
    private fun dispatchCliStream(generation: Long, method: String, args: List<String>) {
        if (method !in CLI_STREAM_METHODS || args.isEmpty()) return
        val pageId = args[0]
        val relayId = "g${generation}_$pageId"
        if (relayId.length > CLI_RELAY_MAX_ID) {
            if (method == "streamOpen" || method == "dictationOpen") {
                streamEvent(generation, pageId.take(CLI_RELAY_MAX_ID), "close", CliStreamRelay.CLOSE_POLICY.toString())
            }
            return
        }
        val scopedArgs = ArrayList<String>(args.size).apply {
            add(relayId)
            for (index in 1 until args.size) add(args[index])
        }
        cliStream.dispatch(method, scopedArgs)
    }
    private fun parseCliRelayId(relayId: String): Pair<Long, String>? {
        if (!relayId.startsWith('g')) return null
        val sep = relayId.indexOf('_', startIndex = 1)
        if (sep <= 1 || sep >= relayId.lastIndex) return null
        val generation = relayId.substring(1, sep).toLongOrNull() ?: return null
        return generation to relayId.substring(sep + 1)
    }
    private fun <T> withTrackedDiskWrite(block: () -> T): T? {
        synchronized(diskWriteLock) {
            if (closed || repository.currentWorkspaceStorageGeneration() != storageGeneration) return null
            activeDiskWrites++
        }
        try {
            return block()
        } finally {
            val waiter = synchronized(diskWriteLock) {
                activeDiskWrites--
                if (activeDiskWrites == 0) diskWritesDrained.also { diskWritesDrained = null } else null
            }
            waiter?.complete(Unit)
        }
    }

    private suspend fun clearPageWebStorage(): Boolean {
        if (webDestroyed) return true
        val stopped = runCatching { web.stopLoading() }.isSuccess
        val currentUrl = runCatching { web.url }.getOrNull()
        val jsCleared = if (!isEligibleWorkspaceUrl(currentUrl, origin)) {
            true
        } else {
            withTimeoutOrNull(1_000L) {
                suspendCancellableCoroutine<Boolean> { continuation ->
                    try {
                        web.evaluateJavascript(
                            "(function(){try{localStorage.clear();sessionStorage.clear();return 'ok'}catch(e){return 'err'}})()",
                        ) { result ->
                            if (continuation.isActive) continuation.resume(result == "\"ok\"")
                        }
                    } catch (_: Throwable) {
                        if (continuation.isActive) continuation.resume(false)
                    }
                }
            } ?: false
        }
        val cacheCleared = runCatching {
            web.clearCache(true)
            web.clearHistory()
        }.isSuccess
        return stopped && jsCleared && cacheCleared
    }

    suspend fun teardownForCleanup(): Boolean {
        val webCleared = withContext(Dispatchers.Main.immediate) {
            closed = true
            pauseStreamsForRefresh()
            val cleared = clearPageWebStorage()
            scope.cancel()
            cleared
        }
        val waiter = synchronized(diskWriteLock) {
            if (activeDiskWrites == 0) null
            else diskWritesDrained ?: CompletableDeferred<Unit>().also { diskWritesDrained = it }
        }
        val diskDrained = if (waiter != null) {
            withTimeoutOrNull(3_000L) { waiter.await() } != null
        } else {
            true
        }
        return webCleared && diskDrained
    }

    private fun cachedImage(path: String): WorkspaceTransport.Reply {
        val directory = if (WorkspaceTransport.isCliImage(path)) imageDir else File(imageDir, "chat-${repository.imagePrivacyEpoch}")
        return transport.imagePreview(path, directory)
    }

    private fun executeBridgeRequest(
        compact: Boolean,
        route: String,
        path: String,
        method: String,
        body: String,
    ): WorkspaceTransport.Reply = if (compact) {
        withTrackedDiskWrite { cachedImage(route) } ?: throw IOException("登录已失效")
    } else {
        transport.request(path, method, body)
    }

    private fun isUnauthenticatedStatusReply(route: String, response: WorkspaceTransport.Reply): Boolean {
        if (route != "/api/auth/status" || response.status != 200) return false
        return runCatching {
            val json = JSONObject(response.body.toString(Charsets.UTF_8))
            json.has("authenticated") && !json.optBoolean("authenticated", true)
        }.getOrDefault(false)
    }

    private fun isSafeReadOnlyMethod(method: String): Boolean =
        method.equals("GET", ignoreCase = true) ||
            method.equals("HEAD", ignoreCase = true) ||
            method.equals("OPTIONS", ignoreCase = true)

    private fun isExplicitLogoutRoute(method: String, route: String): Boolean =
        method.equals("POST", ignoreCase = true) &&
            (route == "/api/auth/logout" || route == "/api/client/logout" || route == "/api/account/delete")

    private fun shouldRetryBridgeAfterRefresh(method: String, route: String, response: WorkspaceTransport.Reply): Boolean =
        isSafeReadOnlyMethod(method) && (response.status == 401 || isUnauthenticatedStatusReply(route, response))

    private fun recordBridgeAuthEvidence(
        route: String,
        method: String,
        response: WorkspaceTransport.Reply,
        snap: Repository.SessionSnapshot?,
    ) {
        if (explicitExitRequested) return
        if (isExplicitLogoutRoute(method, route) && response.status in 200..299) {
            explicitExitRequested = true
            return
        }
        if (route == "/api/auth/status" && response.status == 200 && !isUnauthenticatedStatusReply(route, response)) {
            confirmedInvalidatedGeneration = null
            return
        }
        if (snap != null && (response.status == 401 || isUnauthenticatedStatusReply(route, response))) {
            confirmedInvalidatedGeneration = snap.persistenceGeneration
        }
    }

    private fun request(generation: Long, port: WebMessagePort, id: String, path: String, method: String, body: String) {
        scope.launch {
            if (!isActivePort(generation, port)) return@launch
            try {
                val payload = withContext(Dispatchers.IO) {
                    val route = path.substringBefore('?')
                    val query = path.substringAfter('?', "")
                    val compact = method == "GET" && (WorkspaceTransport.isCliImagePreview(route, query) || WorkspaceTransport.isCompactAttachment(route, query))
                    val (snap, response) = if (isExplicitLogoutRoute(method, route)) {
                        repository.withExplicitLogoutBarrier(sessionId) { barrierSnap ->
                            barrierSnap to executeBridgeRequest(compact, route, path, method, body)
                        }
                    } else {
                        repository.executeBridgeRequestWithRefreshRetry(
                            method = method,
                            shouldRetry = { shouldRetryBridgeAfterRefresh(method, route, it) },
                        ) {
                            executeBridgeRequest(compact, route, path, method, body)
                        }
                    }
                    if (!isActivePort(generation, port)) return@withContext null
                    recordBridgeAuthEvidence(route, method, response, snap)
                    val preview = compact || (method == "GET" && WorkspaceTransport.isAttachmentPreview(route, query))
                    val mime = response.contentType.substringBefore(';').trim()
                    val result = if (method == "GET" && WorkspaceTransport.isFileRaw(route) && response.status == 200) {
                        if (response.body.size <= 8 * 1024 * 1024) JSONObject().put("status", 200).put("mime", "application/octet-stream")
                            .put("binary", Base64.encodeToString(response.body, Base64.NO_WRAP))
                        else JSONObject().put("status", 413)
                    } else if (preview && response.status == 200 && mime in setOf("image/png", "image/jpeg", "image/webp")) {
                        if (response.body.size <= 2 * 1024 * 1024) JSONObject().put("status", 200).put("mime", mime)
                            .put("binary", Base64.encodeToString(response.body, Base64.NO_WRAP))
                        else JSONObject().put("status", 413)
                    } else JSONObject().put("status", response.status).put("body", response.body.toString(Charsets.UTF_8))
                    JSONObject().put("k", "r").put("i", id).put("v", result).toString()
                } ?: return@launch
                postToPage(generation, payload, port)
            } catch (failure: Exception) {
                if (failure is CancellationException) throw failure
                reply(generation, id, JSONObject().put("error", failure.message ?: "连接失败"), port)
            }
        }
    }
    private fun action(generation: Long, port: WebMessagePort, id: String, name: String, value: String) {
        scope.launch {
            if (!isActivePort(generation, port)) return@launch
            try {
                when (name) {
                    "forget" -> {
                        val expectedGen = if (explicitExitRequested) null else confirmedInvalidatedGeneration
                        val forgot = repository.forgetWorkspace(
                            expectedSessionId = sessionId,
                            expectedStorageEpoch = storageEpoch,
                            expectedGeneration = expectedGen,
                        )
                        if (forgot) {
                            closed = true
                        } else if (!explicitExitRequested && repository.isSameSession(sessionId, storageEpoch)) {
                            confirmedInvalidatedGeneration = null
                            if (!webDestroyed) {
                                web.evaluateJavascript("window.dispatchEvent(new Event('online'))", null)
                            }
                            reply(generation, id, JSONObject().put("error", "会话已刷新"), port)
                            return@launch
                        } else {
                            val err = repository.state.value.error ?: "本地登录状态清除失败，请重试"
                            reply(generation, id, JSONObject().put("error", err), port)
                            return@launch
                        }
                    }
                    "copy" -> {
                        if (!isActivePort(generation, port)) return@launch
                        (context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager).setPrimaryClip(ClipData.newPlainText("NexBot", value))
                    }
                    "copySensitive" -> {
                        if (!isActivePort(generation, port)) return@launch
                        copySensitive(value)
                    }
                    "contentProtection" -> setContentProtection(value == "1")
                    "theme" -> {
                        require(value == "dark" || value == "light") { "无效的外观模式" }
                        setTheme(value == "dark")
                    }
                    "external" -> external(value)
                    "background" -> (context as? ComponentActivity)?.moveTaskToBack(true)
                    "phoneState" -> {
                        val access = (context.applicationContext as com.nexorai.nexbot.NexBotApp).phoneAccess
                        reply(generation, id, JSONObject().put("value", access.state()), port)
                        return@launch
                    }
                    "phoneSettings" -> {
                        val activity = context as? ComponentActivity ?: error("请在手机上设置")
                        (activity.application as com.nexorai.nexbot.NexBotApp).phoneAccess.configure(activity)
                    }
                    "ready" -> {
                        pageReady = true
                        repository.state.value.pendingNavigation?.let { navigate(it) }
                    }
                    "activeView" -> {
                        val data = JSONObject(value)
                        val target = when (data.optString("kind")) {
                            "bot" -> data.optString("id").takeIf { it.isNotBlank() }?.let { Repository.NotificationTarget.Bot(it) }
                            "cli" -> data.optString("key").takeIf { CLI_SESSION_KEY_PATTERN.matches(it) }
                                ?.let { Repository.NotificationTarget.CliSession(it) }
                            else -> null
                        }
                        repository.setActiveNotificationTarget(target)
                    }
                    "cliNotifyPreference" -> {
                        require(value == "0" || value == "1") { "无效的通知设置" }
                        repository.setCliNotificationsEnabled(value == "1")
                    }
                    "notificationState" -> {
                        val result = JSONObject()
                            .put("enabled", repository.cliNotificationsEnabled.value)
                            .put("permission", repository.areSystemNotificationsEnabled())
                            .put("explicit", repository.isNotificationPreferenceExplicit())
                            .put("rules", repository.notificationRules.value.toJson())
                        reply(generation, id, JSONObject().put("value", result), port)
                        return@launch
                    }
                    "setNotificationRules" -> {
                        val parsed = NotificationRules.fromJson(JSONObject(value))
                            ?: error("无效的通知规则")
                        repository.setNotificationRules(parsed)
                        val result = JSONObject()
                            .put("enabled", repository.cliNotificationsEnabled.value)
                            .put("permission", repository.areSystemNotificationsEnabled())
                            .put("explicit", repository.isNotificationPreferenceExplicit())
                            .put("rules", repository.notificationRules.value.toJson())
                        reply(generation, id, JSONObject().put("value", result), port)
                        return@launch
                    }
                    "openNotificationSettings" -> {
                        val intent = Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS).apply {
                            putExtra(Settings.EXTRA_APP_PACKAGE, context.packageName)
                            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                        }
                        val opened = runCatching { context.startActivity(intent); true }.getOrDefault(false)
                            || openAppPermissionSettings()
                        check(opened) { "无法打开系统通知设置" }
                    }
                    "coreOrigin" -> { reply(generation, id, JSONObject().put("value", coreOrigin), port); return@launch }
                    "ensureMicrophone" -> { ensureMicrophone(generation, port, id); return@launch }
                    "recentPhotos" -> {
                        val requestPerm = if (value.isBlank()) true else runCatching { JSONObject(value).optBoolean("requestPermission", true) }.getOrDefault(true)
                        loadRecentPhotos(generation, port, id, requestPerm)
                        return@launch
                    }
                    "openPhotoSettings" -> {
                        check(openAppPermissionSettings()) { "无法打开系统权限设置" }
                    }
                    "readPhotos" -> {
                        val data = JSONObject(value)
                        val arr = data.optJSONArray("ids") ?: JSONArray()
                        val ids = buildList {
                            for (i in 0 until arr.length()) {
                                val parsed = arr.optString(i).toLongOrNull()
                                if (parsed != null && parsed > 0L) add(parsed)
                            }
                        }
                        val original = data.optBoolean("original", false)
                        val result = withContext(Dispatchers.IO) {
                            PhotoTrayBridge.readMediaIds(context, ids, original)
                        }
                        reply(generation, id, JSONObject().put("value", result), port)
                        return@launch
                    }
                    "pickGalleryPhotos" -> {
                        val data = if (value.isBlank()) JSONObject() else JSONObject(value)
                        startGalleryPicker(
                            generation = generation,
                            port = port,
                            id = id,
                            maxCount = data.optInt("maxCount", 5).coerceIn(1, 5),
                            original = data.optBoolean("original", false),
                        )
                        return@launch
                    }
                    "takePhoto" -> {
                        val data = if (value.isBlank()) JSONObject() else JSONObject(value)
                        startCameraCapture(
                            generation = generation,
                            port = port,
                            id = id,
                            original = data.optBoolean("original", false),
                        )
                        return@launch
                    }
                    "updateState" -> { reply(generation, id, JSONObject().put("value", updater.state), port); return@launch }
                    "checkUpdate" -> { updater.check(); reply(generation, id, JSONObject().put("value", updater.state), port); return@launch }
                    "installUpdate" -> updater.install()
                    "saveTranscriptPdf" -> {
                        check(save == null && !preparingDownload) { "请先完成当前保存" }
                        beginSave(Save(generation, port, id, { writeTranscriptPdf(value, it) }), "聊天记录.pdf"); return@launch
                    }
                    "save" -> {
                        check(save == null && !preparingDownload) { "请先完成当前保存" }
                        val data = JSONObject(value)
                        val bytes = data.getString("content").toByteArray()
                        beginSave(Save(generation, port, id, { it.write(bytes) }), data.getString("name")); return@launch
                    }
                    "download" -> {
                        check(save == null && !preparingDownload) { "请先完成当前保存" }
                        val data = JSONObject(value)
                        val url = data.getString("url")
                        val route = url.substringBefore('?')
                        require(route.startsWith("/api/attachments/") || WorkspaceTransport.isCliImage(route) || WorkspaceTransport.isFileRaw(route)) { "附件地址无效" }
                        preparingDownload = true
                        try { prepareAttachmentSave(generation, port, id, url, data.optString("name").ifBlank { "附件" }) }
                        finally { preparingDownload = false }
                        return@launch
                    }
                    "copyImage" -> {
                        val data = JSONObject(value)
                        copyImageToClipboard(
                            generation = generation,
                            port = port,
                            url = data.optString("url"),
                            base64 = data.optString("base64"),
                            mime = data.optString("mime"),
                            name = data.optString("name").ifBlank { "图片" },
                        )
                    }
                    else -> error("不支持的操作")
                }
                reply(generation, id, JSONObject().put("value", true), port)
            } catch (failure: Exception) {
                if (failure is CancellationException) throw failure
                reply(generation, id, JSONObject().put("error", failure.message ?: "操作失败"), port)
            }
        }
    }
    private suspend fun prepareAttachmentSave(generation: Long, port: WebMessagePort, id: String, url: String, name: String) {
        val staged = File.createTempFile("nexbot-attachment-", ".part", context.cacheDir)
        try {
            val downloaded = withContext(Dispatchers.IO) {
                if (!isActivePort(generation, port)) return@withContext false
                val response = transport.streamMedia(url)
                response.stream.use { input ->
                    check(response.status == 200) { "附件下载失败" }
                    staged.outputStream().use { output ->
                        val buffer = ByteArray(64 * 1024)
                        var written = 0L
                        while (true) {
                            if (!isActivePort(generation, port)) return@withContext false
                            val count = input.read(buffer)
                            if (count < 0) break
                            written += count
                            check(written <= 100L * 1024 * 1024) { "附件超过 100 MB" }
                            output.write(buffer, 0, count)
                        }
                    }
                }
                true
            }
            if (!downloaded || !isActivePort(generation, port)) {
                staged.delete()
                return
            }
            beginSave(Save(generation, port, id, { output -> staged.inputStream().use { it.copyTo(output) } }, { staged.delete() }), name)
        } catch (failure: Exception) {
            staged.delete()
            throw failure
        }
    }
    private fun beginSave(pending: Save, name: String) {
        if (!isActivePort(pending.generation, pending.port)) {
            pending.discard()
            return
        }
        save = pending
        try { chooseSave(name.replace(Regex("[\\\\/:*?\"<>|]"), "_").take(180)) }
        catch (failure: Exception) { save = null; pending.discard(); throw IllegalStateException("无法打开文件保存窗口", failure) }
    }
    fun finishSave(uri: Uri?) {
        val current = save ?: return
        save = null
        if (!isActivePort(current.generation, current.port)) {
            current.discard()
            return
        }
        scope.launch {
            try {
                if (uri != null) {
                    val stillValid = withContext(Dispatchers.IO) {
                        if (!isActivePort(current.generation, current.port)) return@withContext false
                        checkNotNull(context.contentResolver.openOutputStream(uri, "wt")).use(current.write)
                        isActivePort(current.generation, current.port)
                    }
                    if (!stillValid) return@launch
                } else if (!isActivePort(current.generation, current.port)) {
                    return@launch
                }
                reply(current.generation, current.id, JSONObject().put("value", uri != null), current.port)
            } catch (failure: Exception) {
                if (failure is CancellationException) throw failure
                if (isActivePort(current.generation, current.port)) {
                    reply(current.generation, current.id, JSONObject().put("error", "文件保存失败"), current.port)
                }
            }
        }.invokeOnCompletion { current.discard() }
    }
    private suspend fun copyImageToClipboard(generation: Long, port: WebMessagePort, url: String, base64: String, mime: String, name: String) {
        val (bytes, resolvedMime) = withContext<Pair<ByteArray, String>?>(Dispatchers.IO) {
            if (!isActivePort(generation, port)) return@withContext null
            if (url.isNotBlank()) {
                val route = url.substringBefore('?')
                require(route.startsWith("/api/attachments/") || WorkspaceTransport.isCliImage(route) || WorkspaceTransport.isFileRaw(route)) { "图片地址无效" }
                val response = transport.streamMedia(url)
                response.stream.use { input ->
                    check(response.status == 200) { "读取图片失败" }
                    val buffer = java.io.ByteArrayOutputStream()
                    val chunk = ByteArray(64 * 1024)
                    var total = 0
                    while (true) {
                        if (!isActivePort(generation, port)) return@withContext null
                        val count = input.read(chunk)
                        if (count < 0) break
                        total += count
                        check(total <= 25 * 1024 * 1024) { "图片超过 25 MB" }
                        buffer.write(chunk, 0, count)
                    }
                    val raw = buffer.toByteArray()
                    check(raw.isNotEmpty()) { "图片内容为空" }
                    raw to response.contentType.substringBefore(';').trim()
                }
            } else {
                require(base64.isNotBlank() && base64.length <= 36 * 1024 * 1024) { "图片内容无效" }
                val raw = Base64.decode(base64, Base64.DEFAULT)
                check(raw.isNotEmpty() && raw.size <= 25 * 1024 * 1024) { "图片超过 25 MB" }
                raw to mime.substringBefore(';').trim()
            }
        } ?: return
        if (!isActivePort(generation, port)) return
        val ext = when (resolvedMime.lowercase()) {
            "image/jpeg", "image/jpg" -> "jpg"
            "image/webp" -> "webp"
            "image/gif" -> "gif"
            "image/png" -> "png"
            else -> when (name.substringAfterLast('.', "").lowercase()) {
                "jpg", "jpeg" -> "jpg"
                "webp" -> "webp"
                "gif" -> "gif"
                else -> "png"
            }
        }
        val target = withContext<File?>(Dispatchers.IO) {
            if (!isActivePort(generation, port)) return@withContext null
            val dir = File(context.cacheDir, "clipboard")
            dir.mkdirs()
            dir.listFiles()?.forEach { runCatching { it.delete() } }
            val file = File(dir, "nexbot-${UUID.randomUUID()}.$ext")
            file.writeBytes(bytes)
            file
        } ?: return
        if (!isActivePort(generation, port)) {
            runCatching { target.delete() }
            return
        }
        val uri = FileProvider.getUriForFile(context, "${context.packageName}.updates", target)
        val manager = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
        manager.setPrimaryClip(ClipData.newUri(context.contentResolver, "NexBot", uri))
    }

    private fun copySensitive(value: String) {
        SensitiveClipboardCleaner.copyAndScheduleClear(context.applicationContext, value)
    }
    private fun setContentProtection(on: Boolean) {
        val window = (context as? ComponentActivity)?.window ?: return
        if (on) window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        else window.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)
    }
    private fun setTheme(dark: Boolean) {
        val color = workspaceCanvasColor(dark)
        darkTheme = dark
        canvasColor = if (dark) Color(0xFF161618) else Color(0xFFFFFFFF)
        web.setBackgroundColor(color)
        (context as? ComponentActivity)?.let {
            it.setTheme(if (dark) R.style.Theme_NexBot_Dark else R.style.Theme_NexBot_Light)
            applyWorkspaceSystemBars(it, dark)
        }
    }
    private fun external(url: String) {
        openWorkspaceExternal(context, url)
    }
    private fun subscribe(generation: Long, id: String, query: String) {
        scope.launch {
            if (closed || !isCurrentGeneration(generation)) return@launch
            val oldJob = synchronized(streamLock) {
                subscriptions[id] = query
                streams.remove(id)
            }
            oldJob?.cancel()
            startStream(generation, id)
        }
    }
    private fun unsubscribe(generation: Long, id: String) {
        scope.launch {
            if (!isCurrentGeneration(generation)) return@launch
            val oldJob = synchronized(streamLock) {
                subscriptions.remove(id)
                streams.remove(id)
            }
            oldJob?.cancel()
        }
    }
    fun pauseStreamsForRefresh() {
        val jobsToCancel = synchronized(streamLock) {
            streams.values.toList().also { streams.clear() }
        }
        jobsToCancel.forEach { it.cancel() }
    }
    fun resumeStreamsAfterRefresh() {
        scope.launch {
            if (closed || !active || bridgePort == null) return@launch
            val generation = pageGeneration
            val ids = synchronized(streamLock) { subscriptions.keys.toList() }
            ids.forEach { startStream(generation, it) }
        }
    }
    private fun startStream(generation: Long, id: String) {
        val query = synchronized(streamLock) {
            if (closed || !active || bridgePort == null || !isCurrentGeneration(generation) || streams[id]?.isActive == true) {
                return
            }
            subscriptions[id] ?: return
        }
        val job = scope.launch(start = CoroutineStart.LAZY) {
            var cursor: String? = null
            var assetGeneration: AssetGeneration? = null
            while (isActive && isCurrentGeneration(generation)) {
                repository.awaitRefreshIfInFlight()
                if (!isCurrentGeneration(generation)) break
                val openedStream = repository.openBridgeEvents(
                    cursor = cursor,
                    query = query,
                    expectedSessionId = sessionId,
                    expectedStorageEpoch = storageEpoch,
                )
                if (openedStream == null) {
                    if (repository.isRefreshInFlight()) continue
                    if (!repository.isSameSession(sessionId, storageEpoch)) break
                    event(generation, id, "error")
                    delay(3_000)
                    continue
                }
                val (snap, flow) = openedStream
                var revoked = false
                var unauthorized = false
                try {
                    var opened = false
                    flow.collect { frame ->
                        if (!isCurrentGeneration(generation)) throw CancellationException()
                        if (!opened) { opened = true; event(generation, id, "open") }
                        when (frame) {
                            is LiveFrame.Change -> {
                                cursor = frame.cursor.toString()
                                val nextAssetGeneration = AssetGeneration(
                                    frame.coreId, frame.workspaceCoreId ?: frame.coreId, frame.bootId, frame.privacyEpoch,
                                )
                                if (frame.reset || (assetGeneration != null && assetGeneration != nextAssetGeneration)) transport.clearAssets()
                                assetGeneration = nextAssetGeneration
                                event(generation, id, "change", frame.toWorkspaceChangeJson())
                            }
                            LiveFrame.Revoked -> {
                                revoked = true
                                throw BridgeStreamRevoked()
                            }
                            is LiveFrame.Unknown -> if (frame.event == "delta") event(generation, id, "delta", frame.data) else Unit
                        }
                    }
                } catch (_: BridgeStreamRevoked) {
                    revoked = true
                } catch (failure: CoreException) {
                    if (failure.status == 401) unauthorized = true
                } catch (failure: Exception) {
                    if (failure is CancellationException) throw failure
                }
                if (!isCurrentGeneration(generation)) break
                if (revoked || unauthorized) {
                    when (repository.resolveBridgeStreamInterruption(snap, revoked = revoked)) {
                        Repository.BridgeInterruptionAction.RECONNECT_IMMEDIATELY -> continue
                        Repository.BridgeInterruptionAction.STOP -> break
                        Repository.BridgeInterruptionAction.FORWARD_REVOKED -> {
                            confirmedInvalidatedGeneration = snap.persistenceGeneration
                            event(generation, id, "revoked", "{}")
                            break
                        }
                        Repository.BridgeInterruptionAction.ERROR_BACKOFF -> {
                            event(generation, id, "error")
                            delay(3_000)
                            continue
                        }
                    }
                }
                if (repository.isRefreshInFlight()) continue
                if (!repository.isSameSession(sessionId, storageEpoch)) break
                event(generation, id, "error")
                delay(3_000)
            }
        }
        val started = synchronized(streamLock) {
            if (closed || !active || bridgePort == null || !isCurrentGeneration(generation) ||
                subscriptions[id] == null || streams[id]?.isActive == true
            ) {
                false
            } else {
                streams[id] = job
                true
            }
        }
        if (started) job.start() else job.cancel()
    }
    fun navigate(request: Repository.NavigationRequest) {
        if (!active || !pageReady || !loaded || closed) return
        if (!repository.isSameSession(sessionId, storageEpoch) ||
            repository.state.value.pendingNavigation?.nonce != request.nonce) return
        val eventName = when (request.target) {
            is Repository.NotificationTarget.Bot -> "nex-android-agent"
            is Repository.NotificationTarget.CliSession -> "nex-android-cli-session"
        }
        val detail = when (request.target) {
            is Repository.NotificationTarget.Bot -> request.target.botId
            is Repository.NotificationTarget.CliSession -> request.target.sessionKey
        }
        repository.consumeNavigation(request.nonce)
        web.evaluateJavascript(
            "window.dispatchEvent(new CustomEvent('$eventName',{detail:${JSONObject.quote(detail)}}))",
            null,
        )
    }
    // The page hears about each ended socket before it is paused, then reconnects on resume ('online' skips its backoff).
    private fun eligibleMicrophoneRequest(request: PermissionRequest): Boolean =
        active && !closed && loaded && isEligibleWorkspaceUrl(web.url, origin) && request.origin.toString().trimEnd('/') == origin &&
            request.resources.contentEquals(arrayOf(PermissionRequest.RESOURCE_AUDIO_CAPTURE))

    private fun shouldShowMicrophoneRationale(): Boolean =
        (context as? ComponentActivity)?.let { ActivityCompat.shouldShowRequestPermissionRationale(it, Manifest.permission.RECORD_AUDIO) } ?: false

    private fun shouldShowCameraRationale(): Boolean =
        (context as? ComponentActivity)?.let { ActivityCompat.shouldShowRequestPermissionRationale(it, Manifest.permission.CAMERA) } ?: false

    private fun loadRecentPhotos(generation: Long, port: WebMessagePort, id: String, requestPermission: Boolean) {
        if (PhotoTrayBridge.hasReadablePhotoPermission(context) || !requestPermission) {
            scope.launch {
                val result = withContext(Dispatchers.IO) { PhotoTrayBridge.queryRecentPhotos(context) }
                reply(generation, id, JSONObject().put("value", result), port)
            }
            return
        }
        photoPermissionActions += PendingAction(generation, port, id)
        if (photoPermissionPromptInFlight) return
        photoPermissionPromptInFlight = true
        try {
            requestPhotoPermissions(PhotoTrayBridge.photoPermissionsToRequest())
        } catch (_: Exception) {
            photoPermissionResult()
        }
    }

    fun photoPermissionResult() {
        photoPermissionRecoveryJob?.cancel()
        photoPermissionRecoveryJob = null
        photoPermissionPromptInFlight = false
        val actions = photoPermissionActions.toList()
        photoPermissionActions.clear()
        val activeActions = actions.filter { isActivePort(it.generation, it.port) }
        if (activeActions.isEmpty()) return
        scope.launch {
            val result = withContext(Dispatchers.IO) { PhotoTrayBridge.queryRecentPhotos(context) }
            for (pendingAction in activeActions) {
                reply(pendingAction.generation, pendingAction.id, JSONObject().put("value", result), pendingAction.port)
            }
        }
    }

    private fun startGalleryPicker(generation: Long, port: WebMessagePort, id: String, maxCount: Int, original: Boolean) {
        if (pendingGalleryPick != null) {
            reply(generation, id, JSONObject().put("error", "请先完成当前图片选择"), port)
            return
        }
        pendingGalleryPick = PendingGalleryPick(generation, port, id, maxCount, original)
        try {
            launchGalleryPicker()
        } catch (_: Exception) {
            pendingGalleryPick = null
            reply(generation, id, JSONObject().put("error", "无法打开系统相册"), port)
        }
    }

    fun finishGalleryPicker(uris: List<Uri>) {
        val pending = pendingGalleryPick ?: return
        pendingGalleryPick = null
        if (!isActivePort(pending.generation, pending.port)) return
        if (uris.isEmpty()) {
            reply(pending.generation, pending.id, JSONObject().put("value", JSONArray()), pending.port)
            return
        }
        scope.launch {
            try {
                val result = withContext(Dispatchers.IO) {
                    PhotoTrayBridge.readUris(context, uris.take(pending.maxCount), pending.original)
                }
                reply(pending.generation, pending.id, JSONObject().put("value", result), pending.port)
            } catch (failure: Exception) {
                if (failure is CancellationException) throw failure
                reply(pending.generation, pending.id, JSONObject().put("error", failure.message ?: "读取图片失败"), pending.port)
            }
        }
    }

    private fun startCameraCapture(generation: Long, port: WebMessagePort, id: String, original: Boolean) {
        if (pendingCameraCapture != null) {
            reply(generation, id, JSONObject().put("error", "请先完成当前拍照"), port)
            return
        }
        val capture = PendingCameraCapture(generation, port, id, original)
        pendingCameraCapture = capture
        if (context.checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED) {
            launchCameraFor(capture)
        } else {
            cameraPermissionPromptInFlight = true
            cameraRationaleBefore = shouldShowCameraRationale()
            try {
                requestCameraPermission()
            } catch (_: Exception) {
                cameraPermissionResult(false)
            }
        }
    }

    private fun launchCameraFor(capture: PendingCameraCapture) {
        try {
            val (file, uri) = PhotoTrayBridge.createCameraFile(context)
            capture.file = file
            launchCamera(uri)
        } catch (_: Exception) {
            pendingCameraCapture = null
            capture.file?.let { runCatching { it.delete() } }
            reply(capture.generation, capture.id, JSONObject().put("error", "无法打开相机"), capture.port)
        }
    }

    fun cameraPermissionResult(granted: Boolean) {
        cameraPermissionPromptInFlight = false
        val capture = pendingCameraCapture ?: return
        if (!isActivePort(capture.generation, capture.port)) {
            pendingCameraCapture = null
            return
        }
        val allowed = granted || context.checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED
        if (allowed) {
            launchCameraFor(capture)
        } else {
            pendingCameraCapture = null
            val openedSettings = !cameraRationaleBefore && !shouldShowCameraRationale() && openAppPermissionSettings()
            val message = if (openedSettings) "请在系统设置中开启相机权限" else "未获得相机权限"
            reply(capture.generation, capture.id, JSONObject().put("error", message), capture.port)
        }
    }

    fun finishCameraCapture(saved: Boolean) {
        val capture = pendingCameraCapture ?: return
        pendingCameraCapture = null
        val file = capture.file
        if (!isActivePort(capture.generation, capture.port)) {
            file?.let { runCatching { it.delete() } }
            return
        }
        if (!saved || file == null || !file.exists() || file.length() <= 0L) {
            file?.let { runCatching { it.delete() } }
            reply(capture.generation, capture.id, JSONObject().put("value", JSONArray()), capture.port)
            return
        }
        scope.launch {
            try {
                val result = withContext(Dispatchers.IO) {
                    PhotoTrayBridge.readCameraFile(context, file, capture.original)
                }
                reply(capture.generation, capture.id, JSONObject().put("value", result), capture.port)
            } catch (failure: Exception) {
                if (failure is CancellationException) throw failure
                reply(capture.generation, capture.id, JSONObject().put("error", failure.message ?: "读取照片失败"), capture.port)
            } finally {
                runCatching { file.delete() }
            }
        }
    }

    private fun openAppPermissionSettings(): Boolean = runCatching {
        val intent = Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", context.packageName, null))
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        context.startActivity(intent)
        true
    }.getOrDefault(false)

    private fun ensureMicrophone(generation: Long, port: WebMessagePort, id: String) {
        if (context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) {
            reply(generation, id, JSONObject().put("value", "granted"), port)
            return
        }
        microphoneActions += PendingAction(generation, port, id)
        if (microphonePromptInFlight) return
        launchMicrophonePrompt()
    }

    private fun launchMicrophonePrompt() {
        microphonePromptInFlight = true
        microphoneRationaleBefore = shouldShowMicrophoneRationale()
        try { requestMicrophone() } catch (_: Exception) { microphonePermissionResult(false) }
    }

    fun microphonePermissionResult(granted: Boolean) {
        microphonePromptRecoveryJob?.cancel()
        microphonePromptRecoveryJob = null
        microphonePromptInFlight = false
        val allowed = granted || context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED
        val actions = microphoneActions.toList()
        microphoneActions.clear()
        val activeActions = actions.filter { isCurrentGeneration(it.generation) && it.port === bridgePort }
        val outcome = when {
            allowed -> "granted"
            activeActions.isNotEmpty() && !microphoneRationaleBefore && !shouldShowMicrophoneRationale() && openAppPermissionSettings() -> "settings"
            else -> "denied"
        }
        for (pendingAction in activeActions) reply(pendingAction.generation, pendingAction.id, JSONObject().put("value", outcome), pendingAction.port)
        val request = microphoneRequest ?: return
        if (allowed) {
            if (active) {
                microphoneRequest = null
                pendingGrantedMicrophone = false
                if (eligibleMicrophoneRequest(request)) request.grant(arrayOf(PermissionRequest.RESOURCE_AUDIO_CAPTURE))
                else request.deny()
            } else if (!closed) {
                pendingGrantedMicrophone = true
            } else {
                microphoneRequest = null
                pendingGrantedMicrophone = false
                request.deny()
            }
        } else {
            microphoneRequest = null
            pendingGrantedMicrophone = false
            request.deny()
        }
    }

    private fun discardMicrophoneRequest() {
        microphoneRequest?.deny()
        microphoneRequest = null
        pendingGrantedMicrophone = false
    }

    /** Android WebView keeps document.activeElement focused after the soft keyboard closes;
     * blur regular inputs on IME hide so idle touch-to-dictate on the empty field arms again. */
    fun blurFocusedInputOnImeHide() {
        if (closed || !active || !loaded || webDestroyed) return
        web.evaluateJavascript(
            "(function(){var el=document.activeElement;if(el&&(el.tagName==='TEXTAREA'||el.tagName==='INPUT')&&!el.closest('.dictation-backdrop')&&typeof el.blur==='function'){el.blur();}})()",
            null,
        )
    }

    fun pause() {
        active = false
        repository.setActiveNotificationTarget(null)
        cancelBridgeReattach(resetAttempts = false)
        microphonePromptRecoveryJob?.cancel()
        microphonePromptRecoveryJob = null
        photoPermissionRecoveryJob?.cancel()
        photoPermissionRecoveryJob = null
        if (!microphonePromptInFlight) discardMicrophoneRequest()
        pauseStreamsForRefresh()
        synchronized(frameLock) { deferFrameFlush = true }
        try {
            cliStream.closeAll(CliStreamRelay.CLOSE_GOING_AWAY, report = true)
        } finally {
            flushFramesOnPause()
        }
        if (!closed && loaded && !webDestroyed) {
            runCatching { web.evaluateJavascript("window.dispatchEvent(new Event('nex-android-pause'))", null) }
        }
        web.onPause(); web.pauseTimers()
    }
    fun resume() {
        active = true
        web.resumeTimers(); web.onResume()
        if (pendingGrantedMicrophone) {
            val request = microphoneRequest
            microphoneRequest = null
            pendingGrantedMicrophone = false
            if (request != null) {
                if (eligibleMicrophoneRequest(request)) request.grant(arrayOf(PermissionRequest.RESOURCE_AUDIO_CAPTURE))
                else request.deny()
            }
        } else if (microphonePromptInFlight) {
            if (context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) {
                microphonePermissionResult(true)
            } else if (microphonePromptRecoveryJob?.isActive != true) {
                // If the system permission sheet was dismissed without invoking ActivityResult,
                // unblock pending ensureMicrophone() calls shortly after returning to foreground.
                microphonePromptRecoveryJob = scope.launch {
                    delay(600L)
                    if (!closed && active && microphonePromptInFlight) {
                        microphonePermissionResult(false)
                    }
                }
            }
        }
        if (photoPermissionPromptInFlight && photoPermissionRecoveryJob?.isActive != true) {
            photoPermissionRecoveryJob = scope.launch {
                delay(600L)
                if (!closed && active && photoPermissionPromptInFlight) {
                    photoPermissionResult()
                }
            }
        }
        if (!closed && loaded && bridgePort == null) {
            scheduleBridgeReattach()
        } else {
            val generation = pageGeneration
            val ids = synchronized(streamLock) { subscriptions.keys.toList() }
            ids.forEach { startStream(generation, it) }
        }
        web.evaluateJavascript("window.dispatchEvent(new Event('focus'));window.dispatchEvent(new Event('online'))", null)
        if (pageReady) {
            repository.state.value.pendingNavigation?.let { navigate(it) }
        }
    }
    fun close() {
        repository.setActiveNotificationTarget(null)
        cancelBridgeReattach(resetAttempts = true)
        val (_, previousPort, previousFlushJob) = resetBridgeFrames(advanceGeneration = true, markClosed = true, newPort = null)
        previousFlushJob?.cancel()
        clearPageSessionState()
        microphonePromptRecoveryJob?.cancel()
        microphonePromptRecoveryJob = null
        microphonePromptInFlight = false
        photoPermissionRecoveryJob?.cancel()
        photoPermissionRecoveryJob = null
        photoPermissionPromptInFlight = false
        cameraPermissionPromptInFlight = false
        discardMicrophoneRequest()
        setContentProtection(false)
        (context as? ComponentActivity)?.let { applyWorkspaceSystemBars(it, systemDark()) }
        exitFullscreen()
        transport.clearAssets()
        previousPort?.let { runCatching { it.close() } }
        updater.stop()
        scope.cancel()
        if (!webDestroyed && repository.currentWorkspaceStorageGeneration() != storageGeneration) {
            runCatching {
                web.clearCache(true)
                web.clearHistory()
            }
        }
        webDestroyed = true
        runCatching { (web.parent as? ViewGroup)?.removeView(web) }
        runCatching { web.resumeTimers() }
        runCatching { web.stopLoading() }
        runCatching { web.destroy() }
    }
}

private const val WORKSPACE_LOG_TAG = "NexBotWorkspace"
private const val BRIDGE_REATTACH_BACKOFF_STEPS = 6
private const val BRIDGE_REATTACH_BASE_DELAY_MS = 100L
private const val FRAME_BATCH_MAX_COUNT = 64
private const val FRAME_BATCH_MAX_BYTES = 128 * 1024
private const val FRAME_BATCH_WINDOW_MS = 8L
private const val CLI_RELAY_MAX_ID = 40
private val CLI_STREAM_METHODS = setOf("streamOpen", "dictationOpen", "streamText", "streamBinary", "streamClose")
internal val CLI_SESSION_KEY_PATTERN = Regex("^[A-Za-z0-9][A-Za-z0-9._-]{0,127}:(claude|codex|zcode|agy|pi):[A-Za-z0-9][A-Za-z0-9._=-]{0,199}$")
private val WORKSPACE_LIGHT_BG: Int = 0xFFFFFFFF.toInt()
private val WORKSPACE_DARK_BG: Int = 0xFF161618.toInt()
private const val THEME_BOOT_CSP_HASH = "'sha256-xR8ZFiBJokwZUNze+EEpvGaw0xPKMwAt+xYcsANWEpY='"

/** Keep the same public and workspace identities as /api/state, including on idle heartbeats. */
internal fun LiveFrame.Change.toWorkspaceChangeJson(): String {
    val change = JSONObject().put("cursor", cursor).put("privacyEpoch", privacyEpoch)
        .put("coreId", coreId).put("bootId", bootId).put("reset", reset)
        .put("revision", revision ?: JSONObject.NULL)
    workspaceCoreId?.let { change.put("workspaceCoreId", it) }
    callRetention?.let { batch ->
        change.put("callRetention", JSONObject().put("since", batch.since).put("tasks", JSONArray(batch.tasks)))
    }
    removed?.let { entries ->
        change.put("removed", JSONArray(entries.map { JSONObject().put("epoch", it.epoch).put("ids", JSONArray(it.ids)) }))
    }
    return change.toString()
}

internal fun workspaceCanvasColor(dark: Boolean): Int =
    if (dark) WORKSPACE_DARK_BG else WORKSPACE_LIGHT_BG

internal fun applyWorkspaceSystemBars(activity: ComponentActivity, dark: Boolean) {
    val window = activity.window ?: return
    val color = workspaceCanvasColor(dark)
    window.addFlags(WindowManager.LayoutParams.FLAG_DRAWS_SYSTEM_BAR_BACKGROUNDS)
    @Suppress("DEPRECATION")
    window.statusBarColor = color
    @Suppress("DEPRECATION")
    window.navigationBarColor = color
    window.decorView.setBackgroundColor(color)
    val controller = WindowCompat.getInsetsController(window, window.decorView)
    controller.isAppearanceLightStatusBars = !dark
    controller.isAppearanceLightNavigationBars = !dark
}

internal fun isEligibleWorkspaceUrl(url: String?, origin: String): Boolean {
    if (url.isNullOrBlank()) return false
    val parsed = Uri.parse(url)
    val authority = parsed.encodedAuthority ?: return false
    val path = parsed.path.orEmpty()
    return parsed.scheme == "https" && "https://$authority" == origin && (path.isEmpty() || path == "/" || path == "/index.html")
}

internal enum class ClipboardCleanup { WAIT, CLEAR, FORGET }

/**
 * Decides a pending sensitive copy. [current] reads the clipboard and returns null when Android
 * hides it (Android 10+ does so while the app has no window focus); it is only called once the
 * deadline has passed. Hidden keeps the copy pending, except with focus, where it means empty.
 * Only an exact match of [copied] is cleared; anything else is the user's and is left alone.
 */
internal fun sensitiveClipboardCleanup(copied: String, now: Long, deadline: Long, focused: Boolean, current: () -> String?): ClipboardCleanup {
    if (now < deadline) return ClipboardCleanup.WAIT
    val text = current() ?: return if (focused) ClipboardCleanup.FORGET else ClipboardCleanup.WAIT
    return if (text == copied) ClipboardCleanup.CLEAR else ClipboardCleanup.FORGET
}

/**
 * Process-scoped sensitive clipboard cleaner: survives AndroidWorkspace close so closing
 * the WebView screen never cancels the 30-second auto-clear of copied secrets. The copy stays
 * pending (digest and deadline) until the clipboard is readable again: the timer checks it, and
 * so does every window focus gain, because a backgrounded app cannot read the clipboard.
 */
private object SensitiveClipboardCleaner {
    private const val LABEL = "NexBot"
    private const val CLEAR_AFTER_MS = 30_000L
    private const val OTHER_CLIP = "other"
    private class Pending(val digest: String, val deadline: Long)
    private val appScope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private var pending: Pending? = null
    private var clearJob: Job? = null

    fun copyAndScheduleClear(appContext: Context, value: String) {
        val manager = appContext.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
        val clip = ClipData.newPlainText(LABEL, value)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            clip.description.extras = PersistableBundle().apply {
                putBoolean(ClipDescription.EXTRA_IS_SENSITIVE, true)
            }
        }
        manager.setPrimaryClip(clip)
        pending = Pending(digest(value), SystemClock.elapsedRealtime() + CLEAR_AFTER_MS)
        clearJob?.cancel()
        clearJob = appScope.launch {
            delay(CLEAR_AFTER_MS)
            check(appContext, focused = false)
        }
    }

    /** [focused] is true only on a window focus gain. */
    fun check(appContext: Context, focused: Boolean) {
        val marker = pending ?: return
        val manager = appContext.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
        val action = sensitiveClipboardCleanup(marker.digest, SystemClock.elapsedRealtime(), marker.deadline, focused) {
            runCatching { currentClip(manager, appContext) }.getOrNull()
        }
        when (action) {
            ClipboardCleanup.WAIT -> Unit
            ClipboardCleanup.FORGET -> pending = null
            ClipboardCleanup.CLEAR -> runCatching {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) manager.clearPrimaryClip()
                else manager.setPrimaryClip(ClipData.newPlainText(LABEL, ""))
                pending = null
            }
        }
    }

    /** Another app's clip is judged by its label only: reading it would show Android 12+'s paste notice. */
    private fun currentClip(manager: ClipboardManager, appContext: Context): String? {
        val description = manager.primaryClipDescription ?: return null
        if (description.label?.toString() != LABEL) return OTHER_CLIP
        return manager.primaryClip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.coerceToText(appContext)?.toString()?.let(::digest)
    }

    private fun digest(text: String) =
        MessageDigest.getInstance("SHA-256").digest(text.toByteArray()).joinToString("") { "%02x".format(it) }
}

internal fun openWorkspaceExternal(context: Context, url: String) {
    val uri = Uri.parse(url)
    require(uri.scheme in listOf("https", "http") && !uri.host.isNullOrBlank() && uri.userInfo.isNullOrEmpty()) { "链接无效" }
    try { context.startActivity(Intent(Intent.ACTION_VIEW, uri).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)) }
    catch (_: Exception) { throw IllegalStateException("无法打开浏览器，请重试") }
}
