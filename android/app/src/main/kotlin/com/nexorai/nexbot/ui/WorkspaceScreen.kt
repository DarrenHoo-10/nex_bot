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
import android.net.Uri
import android.os.Build
import android.os.PersistableBundle
import android.os.SystemClock
import android.provider.Settings
import android.util.Base64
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
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.app.ActivityCompat
import androidx.core.content.FileProvider
import androidx.core.view.WindowCompat
import androidx.compose.foundation.background
import com.nexorai.nexbot.R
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
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.nexorai.nexbot.CrashLog
import com.nexorai.nexbot.NexBotApp
import com.nexorai.nexbot.core.CliStreamRelay
import com.nexorai.nexbot.core.LiveFrame
import com.nexorai.nexbot.core.WorkspaceTransport
import com.nexorai.nexbot.phone.PhoneAppPickerDialog
import com.nexorai.nexbot.sync.Repository
import com.nexorai.nexbot.update.AppUpdater
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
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
    val namespace = remember(connection.origin, connection.account) {
        MessageDigest.getInstance("SHA-256").digest("${connection.origin}\n${connection.account}".toByteArray())
            .take(16).joinToString("") { "%02x".format(it) }
    }
    var webGeneration by remember(namespace) { mutableStateOf(0) }
    var lastRecoveryAt by remember(namespace) { mutableStateOf(-2_000L) }
    var renderFailed by remember(namespace) { mutableStateOf(false) }
    val workspace = remember(namespace, webGeneration) {
        AndroidWorkspace(
            context = context,
            repository = repository,
            origin = "https://$namespace.nexbot.invalid",
            coreOrigin = connection.origin,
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
    val picker = rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris ->
        workspace.fileCallback?.onReceiveValue(uris.takeIf { it.isNotEmpty() }?.toTypedArray())
        workspace.fileCallback = null
    }
    val saver = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument("application/octet-stream")) { uri -> workspace.finishSave(uri) }
    val microphone = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        workspace.microphonePermissionResult(granted)
    }
    workspace.requestMicrophone = { microphone.launch(Manifest.permission.RECORD_AUDIO) }
    workspace.pickFiles = { picker.launch(arrayOf("*/*")) }
    workspace.chooseSave = { saver.launch(it) }
    BackHandler {
        if (!renderFailed && !workspace.exitFullscreen()) {
            workspace.web.evaluateJavascript("window.dispatchEvent(new Event('nex-android-back'))", null)
        }
    }
    LaunchedEffect(state.selectedBotId) {
        state.selectedBotId?.let { workspace.selectBot(it) }
    }
    DisposableEffect(workspace, lifecycle) {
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
            lifecycle.removeObserver(observer)
            if (focusTree?.isAlive == true) focusTree.removeOnWindowFocusChangeListener(focus)
            phoneAccess.dismissPicker()
            workspace.close()
        }
    }
    // Use imeAnimationTarget instead of per-frame animated ime insets: resizing a Chromium WebView
    // on every frame of the keyboard slide animation causes severe layout lag and visual jitter.
    val steadyInsets = WindowInsets.safeDrawing.exclude(WindowInsets.ime).union(WindowInsets.imeAnimationTarget)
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

/** Only bundled assets are loaded in this WebView. Remote pages open in the browser. */
@SuppressLint("SetJavaScriptEnabled")
internal class AndroidWorkspace(
    private val context: Context,
    private val repository: Repository,
    private val origin: String,
    coreOrigin: String,
    private val onRenderGone: (didCrash: Boolean, priority: Int) -> Unit = { _, _ -> },
) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate + CrashLog.handler(context, "workspace"))
    private val transport = repository.workspaceTransport()
    private val imageDir = File(context.cacheDir, "cli-images/${Uri.parse(origin).host}")
    private val subscriptions = mutableMapOf<String, String>()
    private val streams = mutableMapOf<String, Job>()
    // Agent mode socket. The page owns reconnecting (see CliStreamRelay); this only
    // relays frames and ends every socket when the screen stops, so none outlives it.
    private val cliStream = repository.workspaceCliStream(object : CliStreamRelay.Sink {
        override fun opened(id: String) = streamEvent(id, "open")
        override fun text(id: String, text: String) = streamEvent(id, "text", text)
        override fun binary(id: String, base64: String) = streamEvent(id, "binary", base64)
        override fun closed(id: String, code: Int) = streamEvent(id, "close", code.toString())
    })
    private var active = true
    private var closed = false
    private var pendingBot: String? = null
    private var loaded = false
    private var bridgePort: WebMessagePort? = null
    private data class OutboundFrame(val kind: String, val id: String, val type: String, val data: String)
    private val frameLock = Any()
    private val pendingFrames = ArrayList<OutboundFrame>()
    private var flushScheduled = false
    private var flushImmediateScheduled = false
    @Volatile private var frameFlushJob: Job? = null
    private data class Save(val id: String, val write: (OutputStream) -> Unit, val discard: () -> Unit = {})
    private var preparingDownload = false
    private var save: Save? = null
    private var fullscreenView: View? = null
    private var fullscreenCallback: WebChromeClient.CustomViewCallback? = null
    var fileCallback: ValueCallback<Array<Uri>>? = null
    var requestMicrophone: () -> Unit = {}
    private var microphoneRequest: PermissionRequest? = null
    private var pendingGrantedMicrophone = false
    private var microphonePromptInFlight = false
    private var microphoneRationaleBefore = false
    private val microphoneActionIds = mutableListOf<String>()
    var pickFiles: () -> Unit = {}
    var chooseSave: (String) -> Unit = {}
    private val updater = AppUpdater(context, coreOrigin) { state ->
        if (!closed) web.evaluateJavascript("window.dispatchEvent(new CustomEvent('nex-android-update',{detail:$state}))", null)
    }

    private fun systemDark(): Boolean =
        (context.resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) == Configuration.UI_MODE_NIGHT_YES

    var darkTheme by mutableStateOf(systemDark())
        private set

    var canvasColor by mutableStateOf(if (systemDark()) Color(0xFF161616) else Color(0xFFFFFFFF))
        private set

    val web = WebView(context).apply {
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
                fileCallback?.onReceiveValue(null)
                fileCallback = callback
                try { pickFiles() } catch (_: Exception) {
                    fileCallback?.onReceiveValue(null); fileCallback = null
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
                val rangeHeader = request.requestHeaders?.entries?.firstOrNull { it.key.equals("Range", ignoreCase = true) }?.value
                // Compact image previews stay on the fast local disk cache path.
                if (request.method == "GET" && uri.scheme == "https" && "https://${uri.encodedAuthority}" == origin &&
                    WorkspaceTransport.isCompactAttachment(path, uri.query)) {
                    return try {
                        val reply = cachedImage(path)
                        response(reply.status, reply.contentType, ByteArrayInputStream(reply.body))
                    } catch (_: Exception) { response(404, "text/plain", ByteArrayInputStream(ByteArray(0))) }
                }
                // NexAgent media: images hit the disk cache, videos stream with Range/206 support.
                if (request.method == "GET" && uri.scheme == "https" && "https://${uri.encodedAuthority}" == origin &&
                    WorkspaceTransport.isCliImagePreview(path, uri.query)) {
                    return try {
                        if (rangeHeader.isNullOrBlank()) {
                            transport.cachedImageOnly(path, imageDir)?.let { cached ->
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
                            transport.saveCachedImage(path, imageDir, mime, bytes)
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
                        val reply = transport.botAvatar(path, imageDir)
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
            override fun onPageFinished(view: WebView?, url: String?) {
                if (url != "$origin/index.html" || view == null) return
                clearPendingFrames()
                bridgePort?.close()
                cliStream.closeAll(CliStreamRelay.CLOSE_GOING_AWAY, report = false) // the new page knows none of the old ids
                val channel = view.createWebMessageChannel()
                bridgePort = channel[0]
                channel[0].setWebMessageCallback(object : WebMessagePort.WebMessageCallback() {
                    override fun onMessage(port: WebMessagePort, message: WebMessage) {
                        if (closed || port !== bridgePort) return
                        try {
                            val data = JSONObject(message.data ?: return)
                            val args = data.getJSONArray("args")
                            when (data.getString("method")) {
                                "request" -> request(args.getString(0), args.getString(1), args.getString(2), args.getString(3))
                                "action" -> action(args.getString(0), args.getString(1), args.getString(2))
                                "subscribe" -> subscribe(args.getString(0), args.optString(1))
                                "unsubscribe" -> unsubscribe(args.getString(0))
                                else -> cliStream.dispatch(data.getString("method"), List(args.length()) { args.getString(it) })
                            }
                        } catch (_: Exception) { /* Ignore malformed bridge messages. */ }
                    }
                })
                view.postWebMessage(WebMessage("nex-workspace-port", arrayOf(channel[1])), Uri.parse(origin))
                loaded = true
                pendingBot?.let { selectBot(it) }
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

    private fun clearPendingFrames() {
        val job = synchronized(frameLock) {
            pendingFrames.clear()
            flushScheduled = false
            flushImmediateScheduled = false
            frameFlushJob.also { frameFlushJob = null }
        }
        job?.cancel()
    }
    private fun postToPage(payload: String) {
        if (closed) return
        val port = bridgePort ?: return
        runCatching { port.postMessage(WebMessage(payload)) }
    }
    private fun flushFrames() {
        val batch = synchronized(frameLock) {
            flushScheduled = false
            flushImmediateScheduled = false
            frameFlushJob = null
            if (pendingFrames.isEmpty()) return
            ArrayList(pendingFrames).also { pendingFrames.clear() }
        }
        if (closed || bridgePort == null) return
        val items = JSONArray()
        for (frame in batch) {
            items.put(JSONArray().put(frame.kind).put(frame.id).put(frame.type).put(frame.data))
        }
        postToPage(JSONObject().put("k", "b").put("m", items).toString())
    }
    private fun enqueueFrame(kind: String, id: String, type: String, data: String, immediate: Boolean) {
        if (closed) return
        var launchImmediate = false
        var launchDelayed = false
        synchronized(frameLock) {
            pendingFrames.add(OutboundFrame(kind, id, type, data))
            if (immediate || pendingFrames.size >= 64) {
                if (!flushImmediateScheduled) {
                    flushImmediateScheduled = true
                    flushScheduled = true
                    launchImmediate = true
                }
            } else if (!flushScheduled) {
                flushScheduled = true
                launchDelayed = true
            }
        }
        if (launchImmediate) {
            frameFlushJob?.cancel()
            frameFlushJob = scope.launch { flushFrames() }
        } else if (launchDelayed) {
            frameFlushJob = scope.launch {
                delay(16)
                flushFrames()
            }
        }
    }
    private fun reply(id: String, result: JSONObject) {
        postToPage(JSONObject().put("k", "r").put("i", id).put("v", result).toString())
    }
    private fun event(id: String, type: String, data: String = "") {
        enqueueFrame("e", id, type, data, immediate = type != "delta")
    }
    /** Frames arrive on OkHttp threads; coalesce bursts and post over the WebMessagePort on the main thread. */
    private fun streamEvent(id: String, type: String, data: String = "") {
        enqueueFrame("s", id, type, data, immediate = type == "open" || type == "close")
    }
    private fun cachedImage(path: String): WorkspaceTransport.Reply {
        val directory = if (WorkspaceTransport.isCliImage(path)) imageDir else File(imageDir, "chat-${repository.imagePrivacyEpoch}")
        return transport.imagePreview(path, directory)
    }

    private fun request(id: String, path: String, method: String, body: String) {
        scope.launch {
            try {
                val payload = withContext(Dispatchers.IO) {
                    val route = path.substringBefore('?')
                    val query = path.substringAfter('?', "")
                    val compact = method == "GET" && (WorkspaceTransport.isCliImagePreview(route, query) || WorkspaceTransport.isCompactAttachment(route, query))
                    val response = if (compact) cachedImage(route) else transport.request(path, method, body)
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
                }
                postToPage(payload)
            } catch (failure: Exception) {
                if (failure is CancellationException) throw failure
                reply(id, JSONObject().put("error", failure.message ?: "连接失败"))
            }
        }
    }
    private fun action(id: String, name: String, value: String) {
        scope.launch {
            try {
                when (name) {
                    "forget" -> repository.forgetWorkspace()
                    "copy" -> (context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager).setPrimaryClip(ClipData.newPlainText("NexBot", value))
                    "copySensitive" -> copySensitive(value)
                    "contentProtection" -> setContentProtection(value == "1")
                    "theme" -> {
                        require(value == "dark" || value == "light") { "无效的外观模式" }
                        setTheme(value == "dark")
                    }
                    "external" -> external(value)
                    "background" -> (context as? ComponentActivity)?.moveTaskToBack(true)
                    "phoneState" -> {
                        val access = (context.applicationContext as com.nexorai.nexbot.NexBotApp).phoneAccess
                        reply(id, JSONObject().put("value", access.state()))
                        return@launch
                    }
                    "phoneSettings" -> {
                        val activity = context as? ComponentActivity ?: error("请在手机上设置")
                        (activity.application as com.nexorai.nexbot.NexBotApp).phoneAccess.configure(activity)
                    }
                    "ready" -> repository.state.value.selectedBotId?.let { selectBot(it) }
                    "ensureMicrophone" -> { ensureMicrophone(id); return@launch }
                    "updateState" -> { reply(id, JSONObject().put("value", updater.state)); return@launch }
                    "checkUpdate" -> { updater.check(); reply(id, JSONObject().put("value", updater.state)); return@launch }
                    "installUpdate" -> updater.install()
                    "saveTranscriptPdf" -> {
                        check(save == null && !preparingDownload) { "请先完成当前保存" }
                        beginSave(Save(id, { writeTranscriptPdf(value, it) }), "聊天记录.pdf"); return@launch
                    }
                    "save" -> {
                        check(save == null && !preparingDownload) { "请先完成当前保存" }
                        val data = JSONObject(value)
                        val bytes = data.getString("content").toByteArray()
                        beginSave(Save(id, { it.write(bytes) }), data.getString("name")); return@launch
                    }
                    "download" -> {
                        check(save == null && !preparingDownload) { "请先完成当前保存" }
                        val data = JSONObject(value)
                        val url = data.getString("url")
                        val route = url.substringBefore('?')
                        require(route.startsWith("/api/attachments/") || WorkspaceTransport.isCliImage(route) || WorkspaceTransport.isFileRaw(route)) { "附件地址无效" }
                        preparingDownload = true
                        try { prepareAttachmentSave(id, url, data.optString("name").ifBlank { "附件" }) }
                        finally { preparingDownload = false }
                        return@launch
                    }
                    "copyImage" -> {
                        val data = JSONObject(value)
                        copyImageToClipboard(
                            url = data.optString("url"),
                            base64 = data.optString("base64"),
                            mime = data.optString("mime"),
                            name = data.optString("name").ifBlank { "图片" },
                        )
                    }
                    else -> error("不支持的操作")
                }
                reply(id, JSONObject().put("value", true))
            } catch (failure: Exception) { reply(id, JSONObject().put("error", failure.message ?: "操作失败")) }
        }
    }
    private suspend fun prepareAttachmentSave(id: String, url: String, name: String) {
        val staged = File.createTempFile("nexbot-attachment-", ".part", context.cacheDir)
        try {
            withContext(Dispatchers.IO) {
                val response = transport.streamMedia(url)
                response.stream.use { input ->
                    check(response.status == 200) { "附件下载失败" }
                    staged.outputStream().use { output ->
                        val buffer = ByteArray(64 * 1024)
                        var written = 0L
                        while (true) {
                            val count = input.read(buffer)
                            if (count < 0) break
                            written += count
                            check(written <= 100L * 1024 * 1024) { "附件超过 100 MB" }
                            output.write(buffer, 0, count)
                        }
                    }
                }
            }
            beginSave(Save(id, { output -> staged.inputStream().use { it.copyTo(output) } }, { staged.delete() }), name)
        } catch (failure: Exception) {
            staged.delete()
            throw failure
        }
    }
    private fun beginSave(pending: Save, name: String) {
        save = pending
        try { chooseSave(name.replace(Regex("[\\\\/:*?\"<>|]"), "_").take(180)) }
        catch (failure: Exception) { save = null; throw IllegalStateException("无法打开文件保存窗口", failure) }
    }
    fun finishSave(uri: Uri?) {
        val current = save ?: return
        save = null
        scope.launch {
            try {
                if (uri != null) withContext(Dispatchers.IO) {
                    checkNotNull(context.contentResolver.openOutputStream(uri, "wt")).use(current.write)
                }
                reply(current.id, JSONObject().put("value", uri != null))
            } catch (_: Exception) { reply(current.id, JSONObject().put("error", "文件保存失败")) }
        }.invokeOnCompletion { current.discard() }
    }
    private suspend fun copyImageToClipboard(url: String, base64: String, mime: String, name: String) {
        val (bytes, resolvedMime) = withContext(Dispatchers.IO) {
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
        }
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
        val target = withContext(Dispatchers.IO) {
            val dir = File(context.cacheDir, "clipboard")
            dir.mkdirs()
            dir.listFiles()?.forEach { runCatching { it.delete() } }
            val file = File(dir, "nexbot-${UUID.randomUUID()}.$ext")
            file.writeBytes(bytes)
            file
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
        canvasColor = if (dark) Color(0xFF161616) else Color(0xFFFFFFFF)
        web.setBackgroundColor(color)
        (context as? ComponentActivity)?.let {
            it.setTheme(if (dark) R.style.Theme_NexBot_Dark else R.style.Theme_NexBot_Light)
            applyWorkspaceSystemBars(it, dark)
        }
    }
    private fun external(url: String) {
        openWorkspaceExternal(context, url)
    }
    private fun subscribe(id: String, query: String) { scope.launch { subscriptions[id] = query; startStream(id) } }
    private fun unsubscribe(id: String) { scope.launch { subscriptions.remove(id); streams.remove(id)?.cancel() } }
    private fun startStream(id: String) {
        if (!active || streams[id]?.isActive == true) return
        val query = subscriptions[id] ?: return
        streams[id] = scope.launch {
            var cursor: String? = null
            var assetGeneration: Triple<String, String, Long>? = null
            while (isActive) {
                try {
                    var opened = false
                    repository.workspaceEvents(cursor, query).collect { frame ->
                        if (!opened) { opened = true; event(id, "open") }
                        when (frame) {
                            is LiveFrame.Change -> {
                                cursor = frame.cursor.toString()
                                val generation = Triple(frame.coreId, frame.bootId, frame.privacyEpoch)
                                if (frame.reset || (assetGeneration != null && assetGeneration != generation)) transport.clearAssets()
                                assetGeneration = generation
                                event(id, "change", JSONObject().put("cursor", frame.cursor).put("privacyEpoch", frame.privacyEpoch)
                                    .put("coreId", frame.coreId).put("bootId", frame.bootId).put("reset", frame.reset)
                                    .put("revision", frame.revision ?: JSONObject.NULL).toString())
                            }
                            LiveFrame.Revoked -> event(id, "revoked", "{}")
                            is LiveFrame.Unknown -> if (frame.event == "delta") event(id, "delta", frame.data) else Unit
                        }
                    }
                } catch (failure: Exception) { if (failure is CancellationException) throw failure }
                event(id, "error")
                delay(3_000)
            }
        }
    }
    fun selectBot(id: String) {
        pendingBot = id
        if (loaded) web.evaluateJavascript("window.dispatchEvent(new CustomEvent('nex-android-agent',{detail:${JSONObject.quote(id)}}))", null)
    }
    // The page hears about each ended socket before it is paused, then reconnects on resume ('online' skips its backoff).
    private fun eligibleMicrophoneRequest(request: PermissionRequest): Boolean =
        active && !closed && loaded && isEligibleWorkspaceUrl(web.url, origin) && request.origin.toString().trimEnd('/') == origin &&
            request.resources.contentEquals(arrayOf(PermissionRequest.RESOURCE_AUDIO_CAPTURE))

    private fun shouldShowMicrophoneRationale(): Boolean =
        (context as? ComponentActivity)?.let { ActivityCompat.shouldShowRequestPermissionRationale(it, Manifest.permission.RECORD_AUDIO) } ?: false

    private fun openAppPermissionSettings(): Boolean = runCatching {
        val intent = Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", context.packageName, null))
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        context.startActivity(intent)
        true
    }.getOrDefault(false)

    private fun ensureMicrophone(id: String) {
        if (context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) {
            reply(id, JSONObject().put("value", "granted"))
            return
        }
        microphoneActionIds += id
        if (microphonePromptInFlight) return
        launchMicrophonePrompt()
    }

    private fun launchMicrophonePrompt() {
        microphonePromptInFlight = true
        microphoneRationaleBefore = shouldShowMicrophoneRationale()
        try { requestMicrophone() } catch (_: Exception) { microphonePermissionResult(false) }
    }

    fun microphonePermissionResult(granted: Boolean) {
        microphonePromptInFlight = false
        val allowed = granted || context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED
        val actionIds = microphoneActionIds.toList()
        microphoneActionIds.clear()
        val outcome = when {
            allowed -> "granted"
            actionIds.isNotEmpty() && !microphoneRationaleBefore && !shouldShowMicrophoneRationale() && openAppPermissionSettings() -> "settings"
            else -> "denied"
        }
        for (actionId in actionIds) reply(actionId, JSONObject().put("value", outcome))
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

    fun pause() {
        active = false
        if (!microphonePromptInFlight) discardMicrophoneRequest()
        streams.values.forEach { it.cancel() }; streams.clear()
        cliStream.closeAll(CliStreamRelay.CLOSE_GOING_AWAY, report = true)
        flushFrames()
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
        } else if (microphonePromptInFlight && context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) {
            microphonePermissionResult(true)
        }
        subscriptions.keys.toList().forEach(::startStream)
        web.evaluateJavascript("window.dispatchEvent(new Event('focus'));window.dispatchEvent(new Event('online'))", null)
    }
    fun close() { closed = true; clearPendingFrames(); microphonePromptInFlight = false; microphoneActionIds.clear(); discardMicrophoneRequest(); setContentProtection(false); (context as? ComponentActivity)?.let { applyWorkspaceSystemBars(it, systemDark()) }; exitFullscreen(); transport.clearAssets(); cliStream.closeAll(CliStreamRelay.CLOSE_GOING_AWAY, report = false); bridgePort?.close(); updater.stop(); scope.cancel(); fileCallback?.onReceiveValue(null); save?.discard(); save = null; runCatching { (web.parent as? ViewGroup)?.removeView(web) }; runCatching { web.resumeTimers() }; runCatching { web.stopLoading() }; runCatching { web.destroy() } }
}

private val WORKSPACE_LIGHT_BG: Int = 0xFFFFFFFF.toInt()
private val WORKSPACE_DARK_BG: Int = 0xFF161616.toInt()
private const val THEME_BOOT_CSP_HASH = "'sha256-sqmx+b1AW17cx2Gmam7NxvAI0F9Aj8v1ZQQXHuQXtPY='"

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
    try { context.startActivity(Intent(Intent.ACTION_VIEW, uri)) }
    catch (_: Exception) { throw IllegalStateException("无法打开浏览器，请重试") }
}
